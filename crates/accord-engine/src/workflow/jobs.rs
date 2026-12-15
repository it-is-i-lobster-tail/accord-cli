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
    BaselineState, CandidateState, Escalation, FindingState, OutputState, PlanState, Question,
    QuestionState, Ref, Route, Task as TaskData, TaskCommit, TaskState, Verdict,
};
use accord_core::{
    AssignmentState, AttemptState, EventType, Job, JobKind, JobState, Persona, Result, ids,
};
use accord_plan::{PhaseKind, ResolvedPhase, ResolvedPlan};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use super::steps::{NO_CHECK, NoAccord, Step};
use super::{OPT_CONTINUE, retry_options};
use crate::persona::{AsgStatus, Exclusion};
use crate::report::attempt_log;
use crate::wtx::{COORDINATOR, Wtx, to_value};

/// A job advance wants to exist.
pub(crate) struct Want {
    pub(crate) kind: JobKind,
    pub(crate) subject: String,
    pub(crate) subject_rev: i64,
    pub(crate) round: i64,
    pub(crate) key: String,
    pub(crate) asg_subject: String,
    /// Tester: a new assignment for every new verify job.
    pub(crate) fresh: bool,
    pub(crate) input: Value,
    /// The custom phase the job belongs to (also in `input`).
    pub(crate) phase: Option<String>,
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

/// Answers naming a task plus objective-wide agent and product decisions.
fn answers_for(b: &Board, id: &str) -> Vec<Value> {
    b.questions()
        .iter()
        .filter(|q| q.state == QuestionState::Answered && !is_job_escalation(&q.data))
        .filter(|q| {
            q.data.subject_id == id
                || q.data.blocks.iter().any(|x| x == id)
                || (q.data.blocks.is_empty()
                    && matches!(q.data.escalation, None | Some(Escalation::ProductFinding)))
        })
        .filter_map(answer_context)
        .collect()
}

/// Answered objective-wide agent / product questions.
fn objective_answers(b: &Board) -> Vec<Value> {
    // Answers and guidance: plain and product questions, plus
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
                        | Escalation::OutputRounds
                        | Escalation::CorrectionRounds
                        | Escalation::PhaseApproval
                        | Escalation::Acceptance,
                    ) => q.data.answer.as_ref().is_some_and(|a| !a.text.is_empty()),
                    _ => false,
                }
        })
        .filter_map(answer_context)
        .collect()
}

fn answer_context(q: &accord_board::Question) -> Option<Value> {
    let answer = accord_board::question_answer(q)?;
    Some(json!({"question_id": q.rec.id, "title": q.data.title, "answer": answer}))
}

/// Refresh mutable guidance at launch and check-in, preserving the rest
/// of the queued input and any pinned handoff.
pub fn refresh_job_answers(b: &Board, job: &mut Job) {
    let Some(slot) = job.input.as_mut().and_then(|v| v.get_mut("answers")) else {
        return;
    };
    *slot = Value::Array(match job.kind {
        JobKind::Implement | JobKind::Review => answers_for(b, &job.subject_id),
        _ => objective_answers(b),
    });
}

fn task_suffix(b: &Board, task_id: &str) -> String {
    // Answers to an agent's own requests (tickets) reach it in the same job
    // (it parks and resumes); they do not make a new job.
    let n = b
        .questions()
        .iter()
        .filter(|q| q.state == QuestionState::Answered && !is_job_escalation(&q.data))
        .filter(|q| q.data.ticket.is_none())
        .filter(|q| q.data.subject_id == task_id || q.data.blocks.iter().any(|x| x == task_id))
        .count();
    match n {
        0 => String::new(),
        n => format!(":a{n}"),
    }
}

pub(crate) fn challenges_of(b: &Board, target_id: &str) -> Vec<Value> {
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

/// Open or routed findings about custom phase `phase_id`.
fn phase_findings(b: &Board, phase_id: &str) -> Vec<Value> {
    b.findings()
        .iter()
        .filter(|f| {
            f.data.phase == phase_id && matches!(f.state, FindingState::Open | FindingState::Routed)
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

/// A successful integration or an attempted build awaiting correction
/// already covers this exact set of live commits.
fn candidate_matches(b: &Board, live: &[&Task]) -> bool {
    b.candidates().iter().any(|c| {
        (b.candidate_integrated(c) || c.state == CandidateState::BuildFailed)
            && same_task_commits(&c.data.tasks, live)
    })
}

fn same_task_commits(commits: &[TaskCommit], live: &[&Task]) -> bool {
    commits.len() == live.len()
        && live.iter().all(|t| {
            commits
                .iter()
                .rev()
                .find(|tc| tc.task_id == t.rec.id)
                .is_some_and(|tc| tc.commit == t.data.candidate_commit)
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
    // Answers to agents' requests (tickets) are delivered to the asking
    // job (it resumes if it parked); they re-run nothing that finished.
    b.questions().iter().any(|q| {
        q.state == QuestionState::Answered
            && !is_job_escalation(&q.data)
            && q.data.ticket.is_none()
            && q.rec.updated_at > t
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
        // Older objectives can have an accepted request whose declaration
        // was lost on re-plan. Reconcile it before computing runnable jobs.
        let fields = crate::typed::pending_fields(b);
        if fields.iter().any(|(_, ask)| {
            ask.field_target().is_some_and(|(from, name)| {
                plan.phase_by_id(from)
                    .and_then(|p| p.published_field(name))
                    .is_none()
            })
        }) {
            let mut repaired = plan.clone();
            self.preserve_pending_fields(b, &mut repaired, COORDINATOR)?;
            if repaired != plan {
                let commit = &b
                    .objective_data()
                    .plan
                    .as_ref()
                    .expect("resolved plan")
                    .config_commit;
                self.apply_plan(
                    &repaired,
                    commit,
                    "restored pending field requests",
                    COORDINATOR,
                )?;
            }
            return Ok(true);
        }
        // Reissue pre-revision supply obligations against today's accepted
        // result. Jobs issued before migration cannot publish a late value.
        for (q, mut ask) in b.interface_asks() {
            if q.state != QuestionState::Answered
                || !ask.supplier_finished
                || ask.supplied
                || !ask.source_revision.is_empty()
                || !matches!(ask.outcome.as_str(), "added" | "saved")
            {
                continue;
            }
            let phase = ask
                .field_target()
                .and_then(|(from, name)| plan.phase_by_id(from).filter(|p| b.can_supply(p, name)));
            ask.source_revision = phase.map(|p| b.supply_revision(p)).unwrap_or_default();
            ask.supplier_finished = !ask.source_revision.is_empty();
            let mut data = q.data.clone();
            data.interface = Some(to_value(&ask)?);
            self.update(&q.rec.id, "", &data, COORDINATOR)?;
            return Ok(true);
        }
        // Supply jobs owed to interface requests run whatever phase is open.
        let mut wants: Vec<Want> = self.supply_wants(b, &fields, &plan)?;
        wants.extend(self.comms_wants(b, &plan)?);
        let last_code = plan.last_code_phase().map(|p| p.id.clone());
        for phase in &plan.phases {
            if b.phase_done(phase) {
                if last_code.as_deref() == Some(phase.id.as_str())
                    && !plan.has(PhaseKind::Integrate)
                {
                    match self.mechanical_integration(b)? {
                        Step::Next => {}
                        step => return self.finish_step(b, step, wants),
                    }
                }
                continue;
            }
            let step = match phase.kind.builtin() {
                Some(PhaseKind::Research) => self.research_step(b, phase, &mut wants)?,
                Some(PhaseKind::Design) => self.design_step(b, phase, &mut wants)?,
                Some(PhaseKind::Breakdown) => self.breakdown_step(b, phase, &mut wants)?,
                Some(PhaseKind::Implement) => self.implement_step(b, &plan, phase, &mut wants)?,
                Some(PhaseKind::Integrate) => self.integrate_step(b, phase, &mut wants)?,
                Some(PhaseKind::Verify) => self.verify_step(b, phase, &mut wants)?,
                None if phase.is_changes() => self.changes_step(b, &plan, phase, &mut wants)?,
                None => self.document_step(b, phase, &mut wants)?,
            };
            return self.finish_step(b, step, wants);
        }
        let asked = self.acceptance_step(b)?;
        Ok(self.reconcile(b, wants)? || asked)
    }

    /// One `supply` job per field an interface request added to a phase
    /// that had already finished, until the field is supplied. It runs on
    /// the phase author's assignment (its session), in a read-only
    /// checkout.
    fn supply_wants(
        &self,
        b: &Board,
        owed: &[(String, accord_board::InterfaceAsk)],
        plan: &ResolvedPlan,
    ) -> Result<Vec<Want>> {
        let mut out = Vec::new();
        for (qid, ask) in owed.iter().filter(|(_, a)| a.supply_pending(b)) {
            let Some((from, name)) = ask.field_target() else {
                continue;
            };
            let Some(phase) = plan.phase_by_id(from) else {
                continue;
            };
            let Some((spec, _)) = phase.published_field(name) else {
                continue;
            };
            let asg_subject = if phase.is_document()
                || phase.outputs.scope != accord_plan::OutputScope::Phase
                || phase.kind.builtin() == Some(PhaseKind::Verify)
            {
                crate::permission::output_subject(&self.obj_id, from)
            } else {
                self.obj_id.clone()
            };
            out.push(Want {
                kind: JobKind::Supply,
                subject: from.to_owned(),
                subject_rev: 0,
                round: 1,
                key: format!("supply:revision:{qid}"),
                asg_subject,
                fresh: false,
                phase: Some(from.to_owned()),
                input: obj(vec![
                    (crate::plan::PHASE_INPUT, json!(from)),
                    ("question", json!(qid)),
                    ("source_revision", json!(ask.source_revision)),
                    ("name", json!(name)),
                    ("field", to_value(&spec)?),
                    ("why", json!(ask.why)),
                    ("asker_phase", json!(ask.asker_phase)),
                ]),
            });
        }
        Ok(out)
    }

    /// One `consult` job per open consultation of a phase's author: it runs
    /// on that author's assignment (its session), read-only. (Disputes put
    /// to the manager are handled by the manager's runs.)
    fn comms_wants(&self, b: &Board, plan: &ResolvedPlan) -> Result<Vec<Want>> {
        let mut out = Vec::new();
        for c in b.consultations() {
            if c.state != accord_core::record::ConsultationState::Open
                || c.data.target == accord_plan::MANAGER
            {
                continue;
            }
            let Some(phase) = plan.phase_by_id(&c.data.target) else {
                continue;
            };
            out.push(Want {
                kind: JobKind::Consult,
                subject: c.rec.id.clone(),
                subject_rev: 0,
                round: 1,
                key: format!("consult:{}", c.rec.id),
                asg_subject: self.author_subject(phase),
                fresh: false,
                phase: Some(phase.id.clone()),
                input: obj(vec![
                    (crate::plan::PHASE_INPUT, json!(phase.id)),
                    ("consultation", json!(c.rec.id)),
                ]),
            });
        }
        Ok(out)
    }

    /// The subject of the assignment a finished phase's author runs extra
    /// jobs (supply, consult) on.
    fn author_subject(&self, phase: &ResolvedPhase) -> String {
        if phase.is_document()
            || phase.outputs.scope != accord_plan::OutputScope::Phase
            || phase.kind.builtin() == Some(PhaseKind::Verify)
        {
            crate::permission::output_subject(&self.obj_id, &phase.id)
        } else {
            self.obj_id.clone()
        }
    }

    /// Jobs reconcile does not derive from the phase that is open but
    /// that stay wanted while their request is: consult and manage jobs
    /// (see `comms_wants`).
    fn keeps_waiting(b: &Board, j: &Job) -> bool {
        let _ = b;
        matches!(j.kind, JobKind::Consult | JobKind::Manage) && j.state == JobState::Waiting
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
            phase: None,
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
                phase: None,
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
        let ruled = crate::consult::ruled(b, Escalation::DesignRounds.as_str(), &o);
        if phase.check.is_some()
            && done >= limit * (1 + grants(b, Escalation::DesignRounds, &o)) + ruled
        {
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
            phase: None,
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
                phase: None,
                input: obj(input),
            });
            return Ok(Step::Wait);
        }
        let done = b.plans().iter().filter(|p| pins(p)).count();
        let done = i64::try_from(done).unwrap_or(i64::MAX);
        let limit = b.round_limit(PhaseKind::Breakdown);
        let ruled = crate::consult::ruled(b, Escalation::PlanRounds.as_str(), &o);
        if phase.check.is_some()
            && done >= limit * (1 + grants(b, Escalation::PlanRounds, &o)) + ruled
        {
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
            phase: None,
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
        let tasks = b.work_tasks();
        if let Some(step) = self.task_jobs(b, phase, &tasks, wants)? {
            return Ok(step);
        }
        Ok(Step::Wait)
    }

    /// The jobs of `phase`'s tasks (implement, or a custom `changes`
    /// phase): pending tasks start once their dependencies are approved,
    /// implementing tasks want an implement job, tasks in review a review
    /// job (or the coordinator's approval without a check), approved tasks
    /// the user's approval under `human.approve`. `Some` when records
    /// changed.
    fn task_jobs(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        tasks: &[&Task],
        wants: &mut Vec<Want>,
    ) -> Result<Option<Step>> {
        let custom = phase.kind.is_custom().then(|| phase.id.clone());
        let mut changed = false;
        for t in tasks {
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
                    changed |= self.start_task(b, t)?;
                }
                TaskState::Implementing => {
                    let mut input = vec![
                        ("task", tref),
                        ("round", json!(t.data.review_cycles)),
                        ("answers", json!(answers_for(b, &t.rec.id))),
                        ("review_challenges", json!(challenges_of(b, &t.rec.id))),
                    ];
                    if let Some(id) = &custom {
                        input.push((crate::plan::PHASE_INPUT, json!(id)));
                    }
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
                        phase: custom.clone(),
                        input: obj(input),
                    });
                }
                TaskState::InReview => {
                    if phase.check.is_none() {
                        let commit = t.data.candidate_commit.clone();
                        self.approve_as(&t.rec, &commit, Persona::Coordinator, NO_CHECK)?;
                        self.set_state(&t.rec.id, TaskState::Approved.as_str(), COORDINATOR)?;
                        changed = true;
                        continue;
                    }
                    let mut input = vec![
                        ("task", tref),
                        ("commit", json!(t.data.candidate_commit)),
                        ("round", json!(t.data.review_cycles)),
                        ("answers", json!(answers_for(b, &t.rec.id))),
                    ];
                    if let Some(id) = &custom {
                        input.push((crate::plan::PHASE_INPUT, json!(id)));
                    }
                    wants.push(Want {
                        kind: JobKind::Review,
                        subject: t.rec.id.clone(),
                        subject_rev: t.rec.rev,
                        round: t.data.review_cycles,
                        key: format!(
                            "review:{}:{}:{}{}",
                            t.rec.id,
                            t.rec.rev,
                            t.data.candidate_commit,
                            task_suffix(b, &t.rec.id)
                        ),
                        asg_subject: t.rec.id.clone(),
                        fresh: false,
                        phase: custom.clone(),
                        input: obj(input),
                    });
                }
                TaskState::Approved if b.task_approved(t) && b.human_needed(phase) => {
                    let subject = Board::task_approval_subject(phase, t);
                    changed |=
                        self.ask_phase_approval(b, phase, &subject, vec![t.rec.id.clone()])?;
                }
                _ => {}
            }
        }
        // Rebuild wants from the updated revisions before reconciling jobs.
        Ok(changed.then_some(Step::Changed))
    }

    /// A custom `changes` phase: the service opens the phase's task (once),
    /// which the phase's agent implements in its own worktree on top of
    /// every approved task so far and its checker reviews like an
    /// implement task; corrective tasks of the phase (findings) run the
    /// same way. The phase is done when all its tasks are approved.
    fn changes_step(
        &mut self,
        b: &Board,
        plan: &ResolvedPlan,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let tasks = b.phase_tasks(&phase.id);
        if tasks.is_empty() {
            return self.open_phase_task(b, plan, phase);
        }
        if let Some(step) = self.task_jobs(b, phase, &tasks, wants)? {
            return Ok(step);
        }
        Ok(Step::Wait)
    }

    /// Creates the task of a custom `changes` phase: pending, depending on
    /// every approved task so far (its worktree starts from their commits);
    /// it serves every active criterion when the plan has no implement
    /// phase.
    fn open_phase_task(
        &mut self,
        b: &Board,
        plan: &ResolvedPlan,
        phase: &ResolvedPhase,
    ) -> Result<Step> {
        let Some(kind) = phase.custom.as_ref() else {
            return Ok(Step::Stop);
        };
        let od = b.objective_data();
        let criteria = if plan.has(PhaseKind::Implement) {
            Vec::new()
        } else {
            b.active_criteria()
                .iter()
                .map(|c| c.rec.id.clone())
                .collect()
        };
        let deps: Vec<String> = b
            .live_tasks()
            .iter()
            .filter(|t| b.task_approved(t))
            .map(|t| t.rec.id.clone())
            .collect();
        let mut description = String::new();
        if !kind.description.is_empty() {
            description.push_str(&kind.description);
            description.push_str("\n\n");
        }
        description.push_str(&format!(
            "Phase {} ({} kind) of objective {:?}.\n\n{}",
            phase.id, kind.name, od.title, od.description
        ));
        let task = TaskData {
            title: format!("{}: {}", phase.id, od.title),
            description,
            criteria,
            deps,
            phase: phase.id.clone(),
            ..Default::default()
        };
        let mut key = format!("phase-{}", phase.id);
        let mut n = 2;
        while self
            .tx
            .get_record_by_key(&self.obj_id, accord_core::Kind::Task, &key)
            .is_ok()
        {
            key = format!("phase-{}-{n}", phase.id);
            n += 1;
        }
        let id = self.derived_id(accord_core::Kind::Task.id_prefix());
        self.create(
            &id,
            accord_core::Kind::Task,
            &key,
            TaskState::Pending.as_str(),
            &task,
            COORDINATOR,
        )?;
        Ok(Step::Changed)
    }

    /// A custom `document` phase: the author writes the phase's document
    /// (`output.submit`); its checker judges each submission (or the
    /// coordinator approves it without a check). Rounds are counted from
    /// the last accepted round; at the limit the check's `on_no_accord`
    /// decides.
    fn document_step(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        wants: &mut Vec<Want>,
    ) -> Result<Step> {
        if b.phase_result_done(phase) {
            return self.gate(b, phase);
        }
        let o = self.obj_id.clone();
        let subject = crate::permission::output_subject(&o, &phase.id);
        let out = b.output_for_phase(&phase.id);
        if let Some(out) = out.filter(|x| x.state == OutputState::Proposed) {
            if phase.check.is_none() {
                self.approve_as(&out.rec, "", Persona::Coordinator, NO_CHECK)?;
                let mut d = out.data.clone();
                d.accepted_round = d.round;
                self.update(&out.rec.id, OutputState::Approved.as_str(), &d, COORDINATOR)?;
                return Ok(Step::Changed);
            }
            wants.push(Want {
                kind: JobKind::CustomCheck,
                subject: out.rec.id.clone(),
                subject_rev: out.rec.rev,
                round: out.data.round,
                key: format!("custom_check:{}:{}", out.rec.id, out.data.submitted_rev),
                asg_subject: subject,
                fresh: false,
                phase: Some(phase.id.clone()),
                input: obj(vec![
                    (crate::plan::PHASE_INPUT, json!(phase.id)),
                    ("output", to_value(&ref_of(&out.rec))?),
                    ("round", json!(out.data.round)),
                ]),
            });
            return Ok(Step::Wait);
        }
        let mut input = vec![
            (crate::plan::PHASE_INPUT, json!(phase.id)),
            ("answers", json!(objective_answers(b))),
            ("findings", json!(phase_findings(b, &phase.id))),
        ];
        let mut round = 1;
        let mut accepted = 0;
        if let Some(out) = out {
            round = out.data.round + 1;
            accepted = out.data.accepted_round;
            input.push(("previous_output", to_value(&ref_of(&out.rec))?));
            input.push(("challenges", json!(challenges_of(b, &out.rec.id))));
        }
        input.push(("round", json!(round)));
        let done = round - 1 - accepted;
        let limit = b.phase_round_limit(phase);
        let ruled = crate::consult::ruled(b, Escalation::OutputRounds.as_str(), &subject);
        if phase.check.is_some()
            && done >= limit * (1 + grants(b, Escalation::OutputRounds, &subject)) + ruled
        {
            return self.no_accord(
                b,
                phase,
                NoAccord::Output {
                    phase: phase.id.clone(),
                    done,
                    limit,
                },
            );
        }
        wants.push(Want {
            kind: JobKind::Custom,
            subject: o.clone(),
            subject_rev: b.objective().rev,
            round,
            key: format!("custom:{o}:{}:{round}", phase.id),
            asg_subject: subject,
            fresh: false,
            phase: Some(phase.id.clone()),
            input: obj(input),
        });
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
        let mut input = vec![("tasks", to_value(&tcs)?)];
        if let Some(previous) = b.candidates().last()
            && previous.state == CandidateState::Superseded
            && same_task_commits(&previous.data.tasks, &live)
        {
            let subject = format!("{}:{}@{}", phase.id, previous.rec.id, previous.data.commit);
            if let Some(answer) = b.questions().iter().find_map(|q| {
                (q.state == QuestionState::Answered
                    && q.data.escalation == Some(Escalation::PhaseApproval)
                    && q.data.subject_id == subject)
                    .then_some(q.data.answer.as_ref())
                    .flatten()
                    .filter(|a| a.option_key == accord_board::OPT_REJECT)
            }) {
                input.push((
                    "rejection",
                    json!({
                        "candidate_id": previous.rec.id,
                        "feedback": answer.text,
                    }),
                ));
            }
        }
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
            phase: None,
            input: obj(input),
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
        let Some(inputs) = b.verification_key(cc) else {
            return Ok(Step::Wait);
        };
        let criteria = b.verification_criteria(cc);
        if b.verification_receipt(cc).is_some()
            && !criteria.remaining.iter().any(|c| c.data.required)
        {
            return Ok(Step::Wait);
        }
        let (_, od) = self.objective()?;
        let env = accord_core::config::verification_env_name(od.overrides.as_ref()).to_owned();
        // Partial results do not change the key. Input edits always create a new job.
        let key = format!("verify:{}:{}", cc.rec.id, ids::hash16(&inputs));
        wants.push(Want {
            kind: JobKind::Verify,
            subject: cc.rec.id.clone(),
            subject_rev: cc.rec.rev,
            round: 1,
            key,
            asg_subject: cc.rec.id.clone(),
            fresh: true,
            phase: None,
            input: obj(vec![
                ("candidate", to_value(&ref_of(&cc.rec))?),
                ("commit", json!(cc.data.commit)),
                ("criteria", json!(criteria.remaining_ids())),
                (
                    "criterion_revisions",
                    json!(
                        b.active_criteria()
                            .into_iter()
                            .map(|c| (&c.rec.id, c.rec.rev))
                            .collect::<std::collections::BTreeMap<_, _>>()
                    ),
                ),
                (
                    "verification_handoff",
                    b.verification_handoff(phase, cc, &inputs),
                ),
                ("verification_key", json!(inputs)),
                ("environment_key", json!(b.verification_env_key())),
                ("environment", json!(env)),
            ]),
        });
        Ok(Step::Wait)
    }

    /// Starts a pending task: its implementer (and reviewer, when the
    /// implement phase has a check) must be assignable.
    fn start_task(&mut self, b: &Board, t: &Task) -> Result<bool> {
        let phase = (!t.data.phase.is_empty()).then_some(t.data.phase.as_str());
        let Some(imp_role) = self.role_for(b, JobKind::Implement, phase) else {
            return Ok(false);
        };
        let imp = match self.ensure_assignment(b, &imp_role, &t.rec.id, &Exclusion::default())? {
            AsgStatus::Ready(a) => a,
            st => return Ok(st == AsgStatus::Asked),
        };
        if let Some(rev_role) = self.role_for(b, JobKind::Review, phase) {
            let independent = b
                .task_phase(t)
                .and_then(|p| p.check.as_ref())
                .is_some_and(|c| c.independent_provider);
            let ex = if independent {
                self.task_author_exclusion(b, &imp)?
            } else {
                Exclusion::default()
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
        let mut jobs = self.tx.list_jobs(&self.obj_id)?;
        for j in &mut jobs {
            if j.kind == JobKind::Verify
                && j.state == JobState::Running
                && j.input.as_ref().and_then(|i| i["environment_key"].as_str())
                    != Some(b.verification_env_key())
            {
                self.set_job_state(
                    j.clone(),
                    JobState::Cancelled,
                    "verification environment superseded",
                )?;
                j.state = JobState::Cancelled;
                continue;
            }
            // A user may reopen a task while its reviewer is still running.
            // Revoke the stale claim before it can block the replacement.
            if j.state == JobState::Running
                && j.kind == JobKind::Review
                && b.task_by_id(&j.subject_id)
                    .is_none_or(|t| t.rec.rev != j.subject_rev)
                && let Some(a) = self
                    .tx
                    .list_attempts_by_job(&j.id)?
                    .into_iter()
                    .max_by_key(|a| a.n)
                && crate::report::attempt_log(self.rtx(), &a.id)?
                    .terminal
                    .is_none()
            {
                self.set_job_state(j.clone(), JobState::Cancelled, "review input superseded")?;
                continue;
            }
            // Manager jobs are the manager step's own (crate::manager).
            if matches!(j.state, JobState::Queued | JobState::Waiting)
                && j.kind != JobKind::Manage
                && !wants.iter().any(|w| w.key == j.dedupe_key)
                && !Self::keeps_waiting(b, j)
            {
                self.set_job_state(j.clone(), JobState::Cancelled, "no longer needed")?;
            }
        }
        let mut changed = false;
        for wt in wants {
            if let Ok(mut j) = self.tx.get_job_by_dedupe_key(&wt.key) {
                // A late field belongs to the requesting job. New jobs (including
                // siblings in this phase) cannot own that dependency.
                if crate::typed::supply_pending_for(b, &j.id) {
                    continue;
                }
                // Cancellation revokes publication immediately. Leave the job and its
                // workspace assigned to the old attempt until finish_attempt settles it.
                if j.state == JobState::Cancelled
                    && self
                        .tx
                        .list_attempts_by_job(&j.id)?
                        .iter()
                        .any(|a| matches!(a.state, AttemptState::Running | AttemptState::Uncertain))
                {
                    continue;
                }
                if matches!(j.state, JobState::Queued | JobState::Cancelled)
                    && crate::plan::is_checker(j.kind)
                    && let Some(role) =
                        self.role_for(b, j.kind, crate::plan::job_phase_id(j.input.as_ref()))
                {
                    let exclude = self.exclusion(b, &role, &wt.asg_subject);
                    let prior = self.tx.get_assignment(&j.assignment_id)?;
                    if prior.state != AssignmentState::Active
                        || (!cfg.allow_same_provider
                            && !exclude.allows(&prior.provider, b.assignment_family(&prior.id)))
                    {
                        match self.ensure_assignment(b, &role, &wt.asg_subject, &exclude)? {
                            AsgStatus::Ready(next) => {
                                self.tx.reassign_job(&j, &next.id)?;
                                j.assignment_id = next.id.clone();
                            }
                            outcome => {
                                if j.state == JobState::Queued {
                                    self.set_job_state(
                                        j,
                                        JobState::Cancelled,
                                        "waiting for an independent checker",
                                    )?;
                                }
                                changed |= outcome == AsgStatus::Asked;
                                continue;
                            }
                        }
                    }
                }
                match j.state {
                    JobState::Queued
                        if wt.input.get("answers").is_some()
                            && j.input.as_ref().and_then(|input| input.get("answers"))
                                != wt.input.get("answers") =>
                    {
                        if let Some(input) = j.input.as_mut() {
                            input["answers"] = wt.input["answers"].clone();
                            self.tx.update_job(&j)?;
                        }
                    }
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
                        let phase = crate::plan::job_phase_id(j.input.as_ref()).map(str::to_owned);
                        if let Some(role) = self.role_for(b, j.kind, phase.as_deref()) {
                            let fits = self.tx.get_assignment(&j.assignment_id).is_ok_and(|a| {
                                crate::workflow::planning::assignment_fits(&a, &role)
                            });
                            if !fits {
                                let ex = self.exclusion(b, &role, &wt.asg_subject);
                                match self.ensure_assignment(b, &role, &wt.asg_subject, &ex)? {
                                    AsgStatus::Ready(a) => {
                                        self.tx.reassign_job(&j, &a.id)?;
                                        j.assignment_id = a.id.clone();
                                    }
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
                o.state == JobState::Running
                    && o.kind == wt.kind
                    && o.subject_id == wt.subject
                    && (o.kind != JobKind::Review || o.subject_rev == wt.subject_rev)
            });
            if busy {
                continue;
            }
            changed |= self.create_job(b, wt, cfg.limits.max_attempts_per_job)?;
        }
        Ok(changed)
    }

    /// Creates the job `wt` wants (with its assignment); `true` when the
    /// board changed without a job (the user was asked to pick a model).
    pub(crate) fn create_job(&mut self, b: &Board, wt: Want, max_attempts: i64) -> Result<bool> {
        let Some(role) = self.role_for(b, wt.kind, wt.phase.as_deref()) else {
            return Ok(false);
        };
        let st = if wt.fresh {
            self.fresh_assignment(b, &role, &wt.asg_subject)?
        } else {
            let ex = self.exclusion(b, &role, &wt.asg_subject);
            self.ensure_assignment(b, &role, &wt.asg_subject, &ex)?
        };
        let asg = match st {
            AsgStatus::Ready(a) => a,
            AsgStatus::Asked => return Ok(true),
            _ => return Ok(false),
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
            max_attempts,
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
        Ok(false)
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
            JobState::Waiting => EventType::JobWaiting,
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

    /// Cancels every queued (or waiting) job of the objective.
    pub(crate) fn cancel_queued_jobs(&mut self, why: &str) -> Result<()> {
        for j in self.tx.list_jobs(&self.obj_id)? {
            // The manager may still answer the user about a finished
            // objective's last questions; its run ends by itself.
            if matches!(j.state, JobState::Queued | JobState::Waiting) && j.kind != JobKind::Manage
            {
                self.set_job_state(j, JobState::Cancelled, why)?;
            }
        }
        Ok(())
    }
}
