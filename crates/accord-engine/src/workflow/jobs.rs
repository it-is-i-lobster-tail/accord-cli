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
use accord_plan::{PhaseKind, ResolvedPhase, ResolvedPlan};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use super::steps::{NO_CHECK, NoAccord, Step};
use super::{OPT_CONTINUE, retry_options};
use crate::persona::AsgStatus;
use crate::report::attempt_log;
use crate::wtx::{COORDINATOR, Wtx, to_value};

/// A job advance wants to exist.
pub(crate) struct Want {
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
    // `continue` grants more rounds; so does free-text guidance (no option),
    // which is handed to the author.
    let n = b
        .questions()
        .iter()
        .filter(|q| {
            q.state == QuestionState::Answered
                && q.data.escalation == Some(esc)
                && q.data.subject_id == subject
                && q.data.answer.as_ref().is_some_and(|a| {
                    a.option_key == OPT_CONTINUE || (a.option_key.is_empty() && !a.text.is_empty())
                })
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
    // The user's answers and guidance: plain and product questions, plus
    // round, approval and acceptance escalations answered with text.
    b.questions()
        .iter()
        .filter(|q| {
            q.state == QuestionState::Answered
                && q.data.blocks.is_empty()
                && match q.data.escalation {
                    None | Some(Escalation::ProductFinding) => true,
                    Some(
                        Escalation::DesignRounds
                        | Escalation::PlanRounds
                        | Escalation::CorrectionRounds
                        | Escalation::PhaseApproval
                        | Escalation::Acceptance,
                    ) => q.data.answer.as_ref().is_some_and(|a| !a.text.is_empty()),
                    _ => false,
                }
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
                && matches!(
                    a.data.persona,
                    Persona::Challenger | Persona::User | Persona::Coordinator
                )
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

/// The live tasks' `<id>@<commit>` pairs, sorted and joined.
pub(crate) fn task_signature(live: &[&Task]) -> String {
    let mut sig: Vec<String> = live
        .iter()
        .map(|t| format!("{}@{}", t.rec.id, t.data.candidate_commit))
        .collect();
    sig.sort();
    sig.join(",")
}

/// `:m<n>` after `n` mechanical merge conflicts sent the task back, so its
/// implement job is a new one.
fn merge_suffix(b: &Board, task_id: &str) -> String {
    let n = b
        .findings()
        .iter()
        .filter(|f| {
            f.data.task_id == task_id && f.data.title.starts_with(super::steps::MERGE_CONFLICT)
        })
        .count();
    if n == 0 {
        String::new()
    } else {
        format!(":m{n}")
    }
}

pub(crate) fn candidate_matches_live(b: &Board) -> bool {
    candidate_matches(b, &b.live_tasks())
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

    /// Computes the jobs the board needs under the objective's resolved
    /// plan and reconciles the job table with them: the first phase that is
    /// not done decides what runs. Steps that change records return early
    /// so the caller re-derives first.
    pub(crate) fn job_phase(&mut self, b: &Board) -> Result<bool> {
        let Some(plan) = b.plan().cloned() else {
            return self.selection_step(b);
        };
        let mut wants: Vec<Want> = Vec::new();
        for phase in &plan.phases {
            if b.phase_done(phase) {
                if phase.kind == PhaseKind::Implement && !plan.has(PhaseKind::Integrate) {
                    match self.mechanical_integration(b)? {
                        Step::Next => {}
                        step => return self.finish_step(b, step, wants),
                    }
                }
                continue;
            }
            let step = match phase.kind {
                PhaseKind::Research => self.research_step(b, phase, &mut wants)?,
                PhaseKind::Design => self.design_step(b, phase, &mut wants)?,
                PhaseKind::Breakdown => self.breakdown_step(b, phase, &mut wants)?,
                PhaseKind::Implement => self.implement_step(b, &plan, phase, &mut wants)?,
                PhaseKind::Integrate => self.integrate_step(b, phase, &mut wants)?,
                PhaseKind::Verify => self.verify_step(b, phase, &mut wants)?,
            };
            return self.finish_step(b, step, wants);
        }
        let asked = self.acceptance_step(b)?;
        Ok(self.reconcile(b, wants)? || asked)
    }

    fn finish_step(&mut self, b: &Board, step: Step, wants: Vec<Want>) -> Result<bool> {
        match step {
            Step::Changed => Ok(true),
            Step::Stop => Ok(false),
            Step::Wait | Step::Next => self.reconcile(b, wants),
        }
    }

    fn research_step(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let o = self.obj_id.clone();
        let round = self.research_round(b)?;
        wants.push(Want {
            kind: JobKind::Research,
            subject: o.clone(),
            subject_rev: b.objective().rev,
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
        Ok(Step::Wait)
    }

    fn design_step(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let o = self.obj_id.clone();
        let lb = b.latest_baseline();
        if let Some(lb) = lb.filter(|lb| lb.state == BaselineState::Proposed) {
            if phase.check.is_none() {
                self.approve_as(&lb.rec, "", Persona::Coordinator, NO_CHECK)?;
                self.set_state(&lb.rec.id, BaselineState::Approved.as_str(), COORDINATOR)?;
                return Ok(Step::Changed);
            }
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
            return Ok(Step::Wait);
        }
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
        let limit = b.round_limit(PhaseKind::Design);
        if phase.check.is_some() && done >= limit * (1 + grants(b, Escalation::DesignRounds, &o)) {
            return self.no_accord(b, phase, NoAccord::Design { done, limit });
        }
        wants.push(Want {
            kind: JobKind::Design,
            subject: o.clone(),
            subject_rev: b.objective().rev,
            round,
            key: format!("design:{o}:{round}"),
            asg_subject: o.clone(),
            fresh: false,
            input: obj(input),
        });
        Ok(Step::Wait)
    }

    fn breakdown_step(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let o = self.obj_id.clone();
        let bound = b.binds_baseline();
        let ab = b.approved_baseline().map(|x| x.rec.clone());
        if bound && ab.is_none() {
            return Ok(Step::Stop);
        }
        let pins = |p: &accord_board::Plan| {
            !bound || ab.as_ref().is_some_and(|a| p.data.baseline.id == a.id)
        };
        let lp = b.latest_plan();
        if let Some(lp) = lp.filter(|lp| lp.state == PlanState::Proposed && pins(lp)) {
            if phase.check.is_none() {
                self.approve_plan(b, &lp.rec, Persona::Coordinator, NO_CHECK)?;
                return Ok(Step::Changed);
            }
            let mut input = vec![("plan", to_value(&ref_of(&lp.rec))?)];
            if let Some(ab) = &ab {
                input.push(("baseline", to_value(&ref_of(ab))?));
            }
            wants.push(Want {
                kind: JobKind::PlanCheck,
                subject: lp.rec.id.clone(),
                subject_rev: lp.rec.rev,
                round: lp.data.round,
                key: format!("plan_check:{}", lp.rec.id),
                asg_subject: o.clone(),
                fresh: false,
                input: obj(input),
            });
            return Ok(Step::Wait);
        }
        let done = b.plans().iter().filter(|p| pins(p)).count();
        let done = i64::try_from(done).unwrap_or(i64::MAX);
        let limit = b.round_limit(PhaseKind::Breakdown);
        if phase.check.is_some() && done >= limit * (1 + grants(b, Escalation::PlanRounds, &o)) {
            return self.no_accord(b, phase, NoAccord::Breakdown { done, limit });
        }
        let mut input = vec![("answers", json!(objective_answers(b)))];
        if let Some(ab) = &ab {
            input.insert(0, ("baseline", to_value(&ref_of(ab))?));
        }
        let mut round = 1;
        if let Some(lp) = lp {
            round = lp.data.round + 1;
            if pins(lp) {
                input.push(("previous_plan", to_value(&ref_of(&lp.rec))?));
                input.push(("challenges", json!(challenges_of(b, &lp.rec.id))));
            }
        }
        input.push(("round", json!(round)));
        let pin = ab.as_ref().map_or("unbound", |a| a.id.as_str());
        wants.push(Want {
            kind: JobKind::Plan,
            subject: o.clone(),
            subject_rev: b.objective().rev,
            round,
            key: format!("plan:{o}:{round}:{pin}"),
            asg_subject: o.clone(),
            fresh: false,
            input: obj(input),
        });
        Ok(Step::Wait)
    }

    fn implement_step(
        &mut self,
        b: &Board,
        plan: &ResolvedPlan,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if !plan.has(PhaseKind::Breakdown) && self.auto_plan(b)? {
            return Ok(Step::Changed);
        }
        if b.approved_plan().is_none() {
            return Ok(Step::Stop);
        }
        for t in &b.live_tasks() {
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
                        return Ok(Step::Changed);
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
                            "implement:{}:{}{}{}",
                            t.rec.id,
                            t.data.review_cycles,
                            task_suffix(b, &t.rec.id),
                            merge_suffix(b, &t.rec.id)
                        ),
                        asg_subject: t.rec.id.clone(),
                        fresh: false,
                        input: obj(input),
                    });
                }
                TaskState::InReview => {
                    if phase.check.is_none() {
                        let commit = t.data.candidate_commit.clone();
                        self.approve_as(&t.rec, &commit, Persona::Coordinator, NO_CHECK)?;
                        self.set_state(&t.rec.id, TaskState::Approved.as_str(), COORDINATOR)?;
                        return Ok(Step::Changed);
                    }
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
                TaskState::Approved if phase.human_approve && b.task_approved(t) => {
                    let subject = format!("{}:{}@{}", phase.id, t.rec.id, t.data.candidate_commit);
                    if self.ask_phase_approval(b, phase, &subject, vec![t.rec.id.clone()])? {
                        return Ok(Step::Changed);
                    }
                }
                _ => {}
            }
        }
        Ok(Step::Wait)
    }

    fn integrate_step(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let o = self.obj_id.clone();
        let live = b.live_tasks();
        if candidate_matches(b, &live) {
            return Ok(Step::Wait);
        }
        let tcs: Vec<TaskCommit> = live
            .iter()
            .map(|t| TaskCommit {
                task_id: t.rec.id.clone(),
                rev: t.rec.rev,
                commit: t.data.candidate_commit.clone(),
            })
            .collect();
        let ncand = i64::try_from(b.candidates().len()).unwrap_or(i64::MAX);
        wants.push(Want {
            kind: JobKind::Integrate,
            subject: o.clone(),
            subject_rev: b.objective().rev,
            round: ncand + 1,
            key: format!(
                "integrate:{o}:{}:{ncand}",
                ids::hash16(task_signature(&live))
            ),
            asg_subject: o.clone(),
            fresh: false,
            input: obj(vec![("tasks", to_value(&tcs)?)]),
        });
        Ok(Step::Wait)
    }

    fn verify_step(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let Some(cc) = b.current_candidate() else {
            return Ok(Step::Wait);
        };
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
        if !needed {
            return Ok(Step::Wait);
        }
        let (_, od) = self.objective()?;
        let env = accord_core::config::verification_env_name(od.overrides.as_ref()).to_owned();
        // A live verify job for this candidate stays the wanted one while
        // partial evidence of its attempts changes what is lacking: a retry
        // covers the rest.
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
        Ok(Step::Wait)
    }

    /// Starts a pending task: its implementer (and reviewer, when the
    /// implement phase has a check) must be assignable.
    fn start_task(&mut self, b: &Board, t: &Task) -> Result<bool> {
        let Some(imp_role) = self.role_for(b, JobKind::Implement) else {
            return Ok(false);
        };
        let imp = match self.ensure_assignment(b, &imp_role, &t.rec.id, "")? {
            AsgStatus::Ready(a) => a,
            st => return Ok(st == AsgStatus::Asked),
        };
        if let Some(rev_role) = self.role_for(b, JobKind::Review) {
            let independent = b
                .plan_phase(PhaseKind::Implement)
                .and_then(|p| p.check.as_ref())
                .is_some_and(|c| c.independent_provider);
            let ex = if independent {
                imp.provider.clone()
            } else {
                String::new()
            };
            match self.ensure_assignment(b, &rev_role, &t.rec.id, &ex)? {
                AsgStatus::Ready(_) => {}
                st => return Ok(st == AsgStatus::Asked),
            }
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
                    JobState::Cancelled => {
                        // A re-plan may have changed who runs it.
                        let mut j = j;
                        if let Some(role) = self.role_for(b, j.kind) {
                            let fits = self.tx.get_assignment(&j.assignment_id).is_ok_and(|a| {
                                crate::workflow::planning::assignment_fits(&a, &role)
                            });
                            if !fits {
                                let ex = self.exclusion(b, &role, &wt.asg_subject);
                                match self.ensure_assignment(b, &role, &wt.asg_subject, &ex)? {
                                    AsgStatus::Ready(a) => j.assignment_id = a.id.clone(),
                                    AsgStatus::Asked => {
                                        changed = true;
                                        continue;
                                    }
                                    _ => continue,
                                }
                            }
                        }
                        self.requeue_job(j, true)?;
                    }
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
            let Some(role) = self.role_for(b, wt.kind) else {
                continue;
            };
            let st = if wt.fresh {
                self.fresh_assignment(b, &role, &wt.asg_subject)?
            } else {
                let ex = self.exclusion(b, &role, &wt.asg_subject);
                self.ensure_assignment(b, &role, &wt.asg_subject, &ex)?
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
