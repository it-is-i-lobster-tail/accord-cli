//! The job phase: which jobs the board needs, and reconciling the job table
//! with them.
//!
//! Dedupe keys (one job per key, ever; `job_<hash16("job/"+key)>`):
//!
//! | kind | key |
//! |---|---|
//! | research | `research:<obj>:<round>` |
//! | challenge | `challenge:<baseline>` |
//! | design | `design:<obj>:<round>` |
//! | plan_check | `plan_check:<plan>` |
//! | plan | `plan:<obj>:<round>:<baseline>` |
//! | implement | `implement:<task>:<review_cycles>[:a<answers>]` |
//! | review | `review:<task>:<commit>[:a<answers>]` |
//! | integrate | `integrate:<obj>:<hash16(task@commit,…)>:<candidates>` |
//! | verify | `verify:<candidate>:<hash16(criterion@rev,…)>` |
//!
//! A queued or running verify job for the current candidate keeps being the
//! wanted one (its key is reused) while its attempts' partial evidence
//! changes the lacking set; a queued retry's input lists only the criteria
//! still lacking current evidence.

use accord_board::{Board, Task};
use accord_core::record::{
    BaselineState, CandidateState, Escalation, FindingState, PlanState, Question, QuestionState,
    Ref, Route, TaskCommit, TaskState, Verdict,
};
use accord_core::{AssignmentState, EventType, Job, JobKind, JobState, Persona, Result, ids};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use super::{OPT_CONTINUE, bound_options, has_approved_baseline, has_approved_plan, retry_options};
use crate::persona::AsgStatus;
use crate::report::attempt_log;
use crate::wtx::{COORDINATOR, Wtx, to_value};

/// A job advance wants to exist.
struct Want {
    kind: JobKind,
    subject: String,
    subject_rev: i64,
    round: i64,
    key: String,
    asg_subject: String,
    /// Tester: a new assignment for every new verify job.
    fresh: bool,
    input: Value,
}

/// The number of `continue` answers given to escalation `esc` for `subject`.
pub(crate) fn grants(b: &Board, esc: Escalation, subject: &str) -> i64 {
    let n = b
        .questions()
        .iter()
        .filter(|q| {
            q.state == QuestionState::Answered
                && q.data.escalation == Some(esc)
                && q.data.subject_id == subject
                && q.data
                    .answer
                    .as_ref()
                    .is_some_and(|a| a.option_key == OPT_CONTINUE)
        })
        .count();
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn is_job_escalation(q: &Question) -> bool {
    matches!(
        q.escalation,
        Some(Escalation::JobFailed | Escalation::NoProgress)
    )
}

/// Answered questions naming `id` (blocks or subject), excluding job-retry
/// escalations.
fn answers_for(b: &Board, id: &str) -> Vec<Value> {
    b.questions()
        .iter()
        .filter(|q| q.state == QuestionState::Answered && !is_job_escalation(&q.data))
        .filter(|q| q.data.subject_id == id || q.data.blocks.iter().any(|x| x == id))
        .map(|q| json!({"question_id": q.rec.id, "title": q.data.title, "answer": q.data.answer}))
        .collect()
}

/// Answered objective-wide agent / product questions.
fn objective_answers(b: &Board) -> Vec<Value> {
    b.questions()
        .iter()
        .filter(|q| {
            q.state == QuestionState::Answered
                && q.data.blocks.is_empty()
                && matches!(q.data.escalation, None | Some(Escalation::ProductFinding))
        })
        .map(|q| json!({"question_id": q.rec.id, "title": q.data.title, "answer": q.data.answer}))
        .collect()
}

fn task_suffix(b: &Board, task_id: &str) -> String {
    match answers_for(b, task_id).len() {
        0 => String::new(),
        n => format!(":a{n}"),
    }
}

fn challenges_of(b: &Board, target_id: &str) -> Vec<Value> {
    b.approvals_for(target_id)
        .into_iter()
        .filter(|a| a.data.verdict == Verdict::Challenge)
        .map(|a| {
            json!({
                "approval_id": a.rec.id,
                "persona": a.data.persona,
                "rationale": a.data.rationale,
                "conditions": a.data.conditions,
                "commit": a.data.candidate_commit,
            })
        })
        .collect()
}

fn findings_of(b: &Board, route: Route) -> Vec<Value> {
    b.findings()
        .iter()
        .filter(|f| {
            f.data.route == route && matches!(f.state, FindingState::Open | FindingState::Routed)
        })
        .map(|f| {
            json!({
                "finding_id": f.rec.id,
                "title": f.data.title,
                "detail": f.data.detail,
                "source": f.data.source,
            })
        })
        .collect()
}

/// The highest baseline round the challenger (or the user) ever approved;
/// design rounds are counted from there.
fn last_approved_round(b: &Board) -> i64 {
    let mut n = 0;
    for bl in b.baselines() {
        for a in b.approvals_for(&bl.rec.id) {
            if a.data.verdict == Verdict::Approve
                && matches!(a.data.persona, Persona::Challenger | Persona::User)
            {
                n = n.max(bl.data.round);
            }
        }
    }
    n
}

fn ref_of(r: &accord_core::Record) -> Ref {
    r.to_ref()
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_owned(), v);
    }
    Value::Object(m)
}

/// Whether a non-superseded candidate (built or build_failed) integrates
/// exactly the live tasks at their current commits.
fn candidate_matches(b: &Board, live: &[&Task]) -> bool {
    b.candidates().iter().any(|c| {
        c.state != CandidateState::Superseded
            && c.data.tasks.len() == live.len()
            && live.iter().all(|t| {
                c.data
                    .tasks
                    .iter()
                    .rev()
                    .find(|tc| tc.task_id == t.rec.id)
                    .is_some_and(|tc| tc.commit == t.data.candidate_commit)
            })
    })
}

fn answered_since(b: &Board, t: OffsetDateTime) -> bool {
    b.questions().iter().any(|q| {
        q.state == QuestionState::Answered && !is_job_escalation(&q.data) && q.rec.updated_at > t
    })
}

impl Wtx<'_, '_> {
    /// 1 + the number of times the brief was invalidated.
    fn research_round(&self, b: &Board) -> Result<i64> {
        let Some(br) = b.brief() else {
            return Ok(1);
        };
        let revs = self.tx.revisions(&br.rec.id)?;
        let n = revs
            .iter()
            .filter(|r| r.state == accord_core::record::BriefState::Invalidated.as_str())
            .count();
        Ok(1 + i64::try_from(n).unwrap_or(0))
    }

    /// Computes the jobs the board needs and reconciles the job table with
    /// them. Steps that change records return early so the caller
    /// re-derives first.
    pub(crate) fn job_phase(&mut self, b: &Board) -> Result<bool> {
        let cfg = self.config()?;
        let lim = cfg.limits;
        let o = self.obj_id.clone();
        let obj_rev = b.objective().rev;
        let mut wants: Vec<Want> = Vec::new();
        if !b.has_current_brief() {
            let round = self.research_round(b)?;
            wants.push(Want {
                kind: JobKind::Research,
                subject: o.clone(),
                subject_rev: obj_rev,
                round,
                key: format!("research:{o}:{round}"),
                asg_subject: o.clone(),
                fresh: false,
                input: obj(vec![
                    ("round", json!(round)),
                    (
                        "assumption_findings",
                        json!(findings_of(b, Route::Assumption)),
                    ),
                    ("answers", json!(objective_answers(b))),
                ]),
            });
        } else if !has_approved_baseline(b) {
            let lb = b.latest_baseline();
            if let Some(lb) = lb.filter(|lb| lb.state == BaselineState::Proposed) {
                wants.push(Want {
                    kind: JobKind::Challenge,
                    subject: lb.rec.id.clone(),
                    subject_rev: lb.rec.rev,
                    round: lb.data.round,
                    key: format!("challenge:{}", lb.rec.id),
                    asg_subject: o.clone(),
                    fresh: false,
                    input: obj(vec![
                        ("baseline", to_value(&ref_of(&lb.rec))?),
                        ("round", json!(lb.data.round)),
                    ]),
                });
            } else {
                let mut input = vec![
                    ("answers", json!(objective_answers(b))),
                    (
                        "interface_findings",
                        json!(findings_of(b, Route::Interface)),
                    ),
                ];
                let mut round = 1;
                if let Some(lb) = lb {
                    round = lb.data.round + 1;
                    input.push(("previous_baseline", to_value(&ref_of(&lb.rec))?));
                    input.push(("previous_rationale", json!(lb.data.rationale)));
                    input.push(("challenges", json!(challenges_of(b, &lb.rec.id))));
                }
                input.push(("round", json!(round)));
                let done = round - 1 - last_approved_round(b);
                if done >= lim.max_design_rounds * (1 + grants(b, Escalation::DesignRounds, &o)) {
                    return self.escalate(
                        b,
                        Question {
                            title: "Design rounds exhausted".into(),
                            context: format!(
                                "The architect and challenger have not converged after {done} design rounds. Both positions are in the design and decisions views."
                            ),
                            options: bound_options("design rounds", lim.max_design_rounds),
                            recommendation: "Read the latest challenge; continue if the disagreement looks resolvable, otherwise stop.".into(),
                            escalation: Some(Escalation::DesignRounds),
                            subject_id: o.clone(),
                            ..Default::default()
                        },
                    );
                }
                wants.push(Want {
                    kind: JobKind::Design,
                    subject: o.clone(),
                    subject_rev: obj_rev,
                    round,
                    key: format!("design:{o}:{round}"),
                    asg_subject: o.clone(),
                    fresh: false,
                    input: obj(input),
                });
            }
        } else if !has_approved_plan(b) {
            let Some(ab) = b.approved_baseline() else {
                return Ok(false);
            };
            let lp = b.latest_plan();
            if let Some(lp) =
                lp.filter(|lp| lp.state == PlanState::Proposed && lp.data.baseline.id == ab.rec.id)
            {
                wants.push(Want {
                    kind: JobKind::PlanCheck,
                    subject: lp.rec.id.clone(),
                    subject_rev: lp.rec.rev,
                    round: lp.data.round,
                    key: format!("plan_check:{}", lp.rec.id),
                    asg_subject: o.clone(),
                    fresh: false,
                    input: obj(vec![
                        ("plan", to_value(&ref_of(&lp.rec))?),
                        ("baseline", to_value(&ref_of(&ab.rec))?),
                    ]),
                });
            } else {
                let done = b
                    .plans()
                    .iter()
                    .filter(|p| p.data.baseline.id == ab.rec.id)
                    .count();
                let done = i64::try_from(done).unwrap_or(i64::MAX);
                if done >= lim.max_plan_rounds * (1 + grants(b, Escalation::PlanRounds, &o)) {
                    return self.escalate(
                        b,
                        Question {
                            title: "Plan rounds exhausted".into(),
                            context: format!(
                                "The planner and architect have not agreed on a plan after {done} rounds."
                            ),
                            options: bound_options("plan rounds", lim.max_plan_rounds),
                            recommendation: "Read the architect's latest challenge; continue if it looks resolvable.".into(),
                            escalation: Some(Escalation::PlanRounds),
                            subject_id: o.clone(),
                            ..Default::default()
                        },
                    );
                }
                let mut input = vec![
                    ("baseline", to_value(&ref_of(&ab.rec))?),
                    ("answers", json!(objective_answers(b))),
                ];
                let mut round = 1;
                if let Some(lp) = lp {
                    round = lp.data.round + 1;
                    if lp.data.baseline.id == ab.rec.id {
                        input.push(("previous_plan", to_value(&ref_of(&lp.rec))?));
                        input.push(("challenges", json!(challenges_of(b, &lp.rec.id))));
                    }
                }
                input.push(("round", json!(round)));
                wants.push(Want {
                    kind: JobKind::Plan,
                    subject: o.clone(),
                    subject_rev: obj_rev,
                    round,
                    key: format!("plan:{o}:{round}:{}", ab.rec.id),
                    asg_subject: o.clone(),
                    fresh: false,
                    input: obj(input),
                });
            }
        } else {
            let live = b.live_tasks();
            let mut all_approved = !live.is_empty();
            for t in &live {
                if !b.task_approved(t) {
                    all_approved = false;
                }
                if b.task_blocked_by_question(&t.rec.id) {
                    continue;
                }
                let tref = to_value(&ref_of(&t.rec))?;
                match t.state {
                    TaskState::Pending => {
                        let ready = t
                            .data
                            .deps
                            .iter()
                            .all(|d| b.task_by_id(d).is_some_and(|dt| b.task_approved(dt)));
                        if !ready {
                            continue;
                        }
                        if self.start_task(b, t)? {
                            return Ok(true);
                        }
                    }
                    TaskState::Implementing => {
                        let mut input = vec![
                            ("task", tref),
                            ("round", json!(t.data.review_cycles)),
                            ("answers", json!(answers_for(b, &t.rec.id))),
                            ("review_challenges", json!(challenges_of(b, &t.rec.id))),
                        ];
                        if !t.data.corrects_finding.is_empty()
                            && let Some(f) = b.finding_by_id(&t.data.corrects_finding)
                        {
                            input.push((
                                "corrects_finding",
                                json!({
                                    "finding_id": f.rec.id,
                                    "title": f.data.title,
                                    "detail": f.data.detail,
                                    "candidate_id": f.data.candidate_id,
                                }),
                            ));
                        }
                        wants.push(Want {
                            kind: JobKind::Implement,
                            subject: t.rec.id.clone(),
                            subject_rev: t.rec.rev,
                            round: t.data.review_cycles,
                            key: format!(
                                "implement:{}:{}{}",
                                t.rec.id,
                                t.data.review_cycles,
                                task_suffix(b, &t.rec.id)
                            ),
                            asg_subject: t.rec.id.clone(),
                            fresh: false,
                            input: obj(input),
                        });
                    }
                    TaskState::InReview => {
                        wants.push(Want {
                            kind: JobKind::Review,
                            subject: t.rec.id.clone(),
                            subject_rev: t.rec.rev,
                            round: t.data.review_cycles,
                            key: format!(
                                "review:{}:{}{}",
                                t.rec.id,
                                t.data.candidate_commit,
                                task_suffix(b, &t.rec.id)
                            ),
                            asg_subject: t.rec.id.clone(),
                            fresh: false,
                            input: obj(vec![
                                ("task", tref),
                                ("commit", json!(t.data.candidate_commit)),
                                ("round", json!(t.data.review_cycles)),
                                ("answers", json!(answers_for(b, &t.rec.id))),
                            ]),
                        });
                    }
                    _ => {}
                }
            }
            if all_approved {
                let tcs: Vec<TaskCommit> = live
                    .iter()
                    .map(|t| TaskCommit {
                        task_id: t.rec.id.clone(),
                        rev: t.rec.rev,
                        commit: t.data.candidate_commit.clone(),
                    })
                    .collect();
                let mut sig: Vec<String> = live
                    .iter()
                    .map(|t| format!("{}@{}", t.rec.id, t.data.candidate_commit))
                    .collect();
                sig.sort();
                let ncand = i64::try_from(b.candidates().len()).unwrap_or(i64::MAX);
                if !candidate_matches(b, &live) {
                    wants.push(Want {
                        kind: JobKind::Integrate,
                        subject: o.clone(),
                        subject_rev: obj_rev,
                        round: ncand + 1,
                        key: format!("integrate:{o}:{}:{ncand}", ids::hash16(sig.join(","))),
                        asg_subject: o.clone(),
                        fresh: false,
                        input: obj(vec![("tasks", to_value(&tcs)?)]),
                    });
                } else if let Some(cc) = b.current_candidate() {
                    let mut lacking = Vec::new();
                    let mut sigs = Vec::new();
                    let mut needed = false;
                    for c in b.active_criteria() {
                        if b.evidence_for(&c.rec.id)
                            .iter()
                            .any(|e| b.evidence_current(e))
                        {
                            continue;
                        }
                        lacking.push(c.rec.id.clone());
                        sigs.push(format!("{}@{}", c.rec.id, c.rec.rev));
                        needed |= c.data.required;
                    }
                    if needed {
                        let (_, od) = self.objective()?;
                        let env = accord_core::config::verification_env_name(od.overrides.as_ref())
                            .to_owned();
                        // A live verify job for this candidate stays the
                        // wanted one while partial evidence of its attempts
                        // changes what is lacking: a retry covers the rest.
                        let key = b
                            .jobs()
                            .iter()
                            .find(|j| {
                                j.kind == JobKind::Verify
                                    && j.subject_id == cc.rec.id
                                    && matches!(j.state, JobState::Queued | JobState::Running)
                            })
                            .map_or_else(
                                || format!("verify:{}:{}", cc.rec.id, ids::hash16(sigs.join(","))),
                                |j| j.dedupe_key.clone(),
                            );
                        wants.push(Want {
                            kind: JobKind::Verify,
                            subject: cc.rec.id.clone(),
                            subject_rev: cc.rec.rev,
                            round: 1,
                            key,
                            asg_subject: cc.rec.id.clone(),
                            fresh: true,
                            input: obj(vec![
                                ("candidate", to_value(&ref_of(&cc.rec))?),
                                ("commit", json!(cc.data.commit)),
                                ("criteria", json!(lacking)),
                                ("environment", json!(env)),
                            ]),
                        });
                    }
                }
            }
        }
        self.reconcile(b, wants)
    }

    /// Assigns implementer and reviewer (independent providers) and moves a
    /// pending task to implementing.
    fn start_task(&mut self, b: &Board, t: &Task) -> Result<bool> {
        let imp = match self.ensure_assignment(b, Persona::Implementer, &t.rec.id, "")? {
            AsgStatus::Ready(a) => a,
            st => return Ok(st == AsgStatus::Asked),
        };
        match self.ensure_assignment(b, Persona::Reviewer, &t.rec.id, &imp.provider)? {
            AsgStatus::Ready(_) => {}
            st => return Ok(st == AsgStatus::Asked),
        }
        self.set_state(&t.rec.id, TaskState::Implementing.as_str(), COORDINATOR)?;
        Ok(true)
    }

    /// Makes the job table match `wants`: missing jobs are inserted (by
    /// dedupe key), cancelled ones re-queued, succeeded ones re-queued only
    /// if the user answered a question since (or the last report changed
    /// the board and attempts remain), else a no-progress escalation; queued
    /// jobs nobody wants any more are cancelled.
    fn reconcile(&mut self, b: &Board, wants: Vec<Want>) -> Result<bool> {
        let cfg = self.config()?;
        // Cancel unwanted queued jobs first so a replacement can take their place.
        let jobs = self.tx.list_jobs(&self.obj_id)?;
        for j in &jobs {
            if j.state == JobState::Queued && !wants.iter().any(|w| w.key == j.dedupe_key) {
                self.set_job_state(j.clone(), JobState::Cancelled, "no longer needed")?;
            }
        }
        let mut changed = false;
        for wt in wants {
            if let Ok(j) = self.tx.get_job_by_dedupe_key(&wt.key) {
                match j.state {
                    // A queued verify retry carries what is still lacking.
                    JobState::Queued
                        if j.kind == JobKind::Verify && j.input.as_ref() != Some(&wt.input) =>
                    {
                        let mut j = j;
                        j.input = Some(wt.input);
                        self.tx.update_job(&j)?;
                    }
                    JobState::Cancelled => self.requeue_job(j, true)?,
                    JobState::Succeeded => {
                        let since = self.last_attempt_start(&j)?;
                        let progressed = self.last_report_changed(&j)?;
                        // Re-run when the user answered since the last
                        // attempt, or when the last report did change the
                        // board and attempts remain.
                        if answered_since(b, since)
                            || (progressed && j.attempts_used() < j.max_attempts)
                        {
                            self.requeue_job(j, false)?;
                            continue;
                        }
                        let q = Question {
                            title: format!(
                                "Job {} ({}) finished without making progress",
                                j.id, j.kind
                            ),
                            context: format!(
                                "The {} job for {} succeeded, but the board still needs the same work. The worker may have misunderstood the task.",
                                j.kind, j.subject_id
                            ),
                            options: retry_options(),
                            recommendation:
                                "Retry once; if it happens again, look at the attempt log.".into(),
                            escalation: Some(Escalation::NoProgress),
                            subject_id: j.id.clone(),
                            ..Default::default()
                        };
                        changed |= self.escalate(b, q)?;
                    }
                    _ => {}
                }
                continue;
            }
            let busy = jobs.iter().any(|o| {
                o.state == JobState::Running && o.kind == wt.kind && o.subject_id == wt.subject
            });
            if busy {
                continue;
            }
            let per = wt.kind.persona();
            let st = if wt.fresh {
                self.fresh_assignment(b, per, &wt.asg_subject)?
            } else {
                let ex = self.exclusion(b, per, &wt.asg_subject);
                self.ensure_assignment(b, per, &wt.asg_subject, &ex)?
            };
            let asg = match st {
                AsgStatus::Ready(a) => a,
                AsgStatus::Asked => {
                    changed = true;
                    continue;
                }
                _ => continue,
            };
            let now = self.now();
            let job = Job {
                id: ids::job_id(&wt.key),
                objective_id: self.obj_id.clone(),
                kind: wt.kind,
                subject_id: wt.subject.clone(),
                subject_rev: wt.subject_rev,
                round: wt.round,
                dedupe_key: wt.key.clone(),
                assignment_id: asg.id.clone(),
                state: JobState::Queued,
                attempts: 0,
                attempt_base: 0,
                abandoned: 0,
                max_attempts: cfg.limits.max_attempts_per_job,
                not_before: now,
                input: Some(wt.input),
                error: String::new(),
                created_at: now,
                updated_at: now,
            };
            if self.tx.insert_job(&job)? {
                let p = crate::payload! {
                    "job_id": job.id,
                    "kind": job.kind,
                    "dedupe_key": job.dedupe_key,
                    "assignment_id": asg.id,
                    "round": job.round,
                };
                self.event(
                    EventType::JobQueued,
                    &wt.subject,
                    wt.subject_rev,
                    COORDINATOR,
                    Some(p),
                )?;
                self.note_job(&job.id);
            }
        }
        Ok(changed)
    }

    /// Whether the job's last attempt has an accepted report that changed at
    /// least one record (its terminal report, else its last report).
    fn last_report_changed(&self, j: &Job) -> Result<bool> {
        let attempts = self.tx.list_attempts_by_job(&j.id)?;
        let Some(last) = attempts.last() else {
            return Ok(false);
        };
        let log = attempt_log(self.rtx(), &last.id)?;
        let Some(req) = log.terminal.or_else(|| log.requests.last().cloned()) else {
            return Ok(false);
        };
        let Some(stored) = self.tx.get_receipt(&req)? else {
            return Ok(false);
        };
        let r: accord_core::Receipt = serde_json::from_str(&stored.receipt)
            .map_err(|e| accord_core::Error::internal(format!("decode receipt: {e}")))?;
        Ok(!r.records.is_empty())
    }

    fn last_attempt_start(&self, j: &Job) -> Result<OffsetDateTime> {
        let attempts = self.tx.list_attempts_by_job(&j.id)?;
        Ok(attempts.last().map_or(j.updated_at, |a| a.started_at))
    }

    /// Moves a job to `state` and emits the matching event.
    pub(crate) fn set_job_state(&mut self, mut j: Job, state: JobState, why: &str) -> Result<()> {
        j.state = state;
        if !why.is_empty() && state != JobState::Succeeded {
            why.clone_into(&mut j.error);
        }
        self.tx.update_job(&j)?;
        let typ = match state {
            JobState::Cancelled => EventType::JobCancelled,
            JobState::Failed => EventType::JobFailed,
            JobState::Succeeded => EventType::JobSucceeded,
            JobState::Queued => EventType::JobQueued,
            JobState::Running => return Ok(()),
        };
        self.job_event(&j, typ, why)
    }

    pub(crate) fn job_event(&mut self, j: &Job, typ: EventType, why: &str) -> Result<()> {
        let mut p = crate::payload! {
            "job_id": j.id,
            "kind": j.kind,
            "state": j.state,
            "attempts": j.attempts,
        };
        if !why.is_empty()
            && let Value::Object(m) = &mut p
        {
            m.insert("reason".into(), Value::String(why.to_owned()));
        }
        self.tx.append_event(&accord_core::Event {
            seq: 0,
            objective_id: j.objective_id.clone(),
            event_type: typ.as_str().to_owned(),
            record_id: j.subject_id.clone(),
            record_rev: 0,
            actor: COORDINATOR.to_owned(),
            request_id: self.req_id.clone(),
            payload: Some(p),
            at: accord_core::timefmt::GO_ZERO,
        })?;
        Ok(())
    }

    /// Moves a job back to queued (now), optionally resetting its attempt
    /// budget (`attempt_base` = attempts consumed so far, no abandoned
    /// attempts), and reactivates a
    /// released assignment.
    pub(crate) fn requeue_job(&mut self, mut j: Job, reset_attempts: bool) -> Result<()> {
        j.state = JobState::Queued;
        j.error.clear();
        j.not_before = self.now();
        if reset_attempts {
            // The scheduler numbers attempts N = max(job.attempts, prior N)+1
            // and stores N in job.attempts, so a reset is recorded as a base.
            let mut base = j.attempts;
            for a in self.tx.list_attempts_by_job(&j.id)? {
                base = base.max(a.n);
            }
            j.attempts = base;
            j.attempt_base = base;
            j.abandoned = 0;
        }
        self.tx.update_job(&j)?;
        if let Ok(mut a) = self.tx.get_assignment(&j.assignment_id)
            && a.state != AssignmentState::Active
        {
            a.state = AssignmentState::Active;
            self.tx.update_assignment(&a)?;
        }
        self.note_job(&j.id);
        self.job_event(&j, EventType::JobQueued, "re-queued")
    }

    /// Cancels every queued job of the objective.
    pub(crate) fn cancel_queued_jobs(&mut self, why: &str) -> Result<()> {
        for j in self.tx.list_jobs(&self.obj_id)? {
            if j.state == JobState::Queued {
                self.set_job_state(j, JobState::Cancelled, why)?;
            }
        }
        Ok(())
    }
}
