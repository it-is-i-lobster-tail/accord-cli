//! The workflow engine: what an objective needs next, derived from its
//! board.
//!
//! After every accepted change set the engine *settles* the objective inside
//! the same transaction:
//!
//! 1. [`supersede`](Wtx::supersede): reopen stale approvals and supersede
//!    baselines/plans that are no longer current or no longer the latest,
//!    to a fixpoint;
//! 2. [`advance_once`](Wtx::advance_once): at most one record-changing step
//!    — automatic findings (a build failure, a failed required criterion),
//!    finding routing (code → corrective task built on the failing
//!    candidate's commit; interface → design reopened; assumption → brief
//!    invalidated and design reopened; product → user question),
//!    automatic resolution, task questions (escalated / blocked tasks), then
//!    the job phase, which computes the jobs the board needs (with the Go
//!    dedupe keys) and reconciles the job table with them;
//! 3. repeat 1–2 until nothing changes (bounded), then
//!    [`finalize_status`](Wtx::finalize_status) stores phase, readiness,
//!    state and status reason (completed when ready and no verify attempt on
//!    the current candidate is still in flight; waiting for input on an
//!    objective-wide question or open questions with no active job; blocked
//!    when an assignment is impossible; else active).
//!
//! Partial results wait: the records created by the attempts of a live job
//! whose latest attempt has not delivered its terminal report are
//! [deferred](Wtx::deferred_records) — not routed, deriving no automatic
//! finding and resolving nothing — until that terminal report (or until
//! the job is no longer queued or running).
//!
//! Everything above runs from the objective's resolved plan (see
//! [`accord_plan::ResolvedPlan`]): which phases exist, who authors and who
//! checks, round limits, and what happens when a check finds no accord
//! (`on_no_accord`: ask the user — continue, accept the latest result,
//! stop, or free-text guidance —, fail, or accept). Absent phases are
//! covered by the service: no check → the coordinator approves ("no check
//! in plan"); no breakdown → one task covering every criterion; no
//! integrate → a mechanical merge.

mod correction;
mod findings;
pub(crate) mod jobs;
pub(crate) mod planning;
pub(crate) mod steps;

use accord_board::Board;
use accord_core::record::{
    Answer, ApprovalState, BaselineState, Escalation, Finding, FindingState, ObjectiveState, Phase,
    PlanState, Question, QuestionOption, QuestionState, Readiness, Task, TaskState,
};
use accord_core::{AttemptState, EventType, JobKind, JobState, Kind, Persona, Result};

use std::collections::HashSet;

use crate::report::attempt_log;
use crate::wtx::{COORDINATOR, Wtx};

pub(crate) use jobs::grants;
pub use jobs::refresh_job_answers;
pub use planning::{OPT_ACCEPT_PROPOSAL, OPT_PLAN_PREFIX};
pub use steps::{ACCEPTED_NO_ACCORD, MERGE_CONFLICT, NO_CHECK, OPT_ACCEPT_LATEST};

/// Answer option: grant another bound.
pub const OPT_CONTINUE: &str = "continue";
/// Answer option: cancel the objective.
pub const OPT_STOP: &str = "stop";
/// Answer option: retry a job.
pub const OPT_RETRY: &str = "retry";

/// Bounds the derive/advance fixpoint loop.
const MAX_SETTLE_ITERATIONS: usize = 64;

/// Paused, cancelled and failed objectives keep their state.
pub(crate) fn sticky(state: ObjectiveState) -> bool {
    matches!(
        state,
        ObjectiveState::Paused | ObjectiveState::Cancelled | ObjectiveState::Failed
    )
}

pub(crate) fn retry_options() -> Vec<QuestionOption> {
    vec![
        QuestionOption {
            key: OPT_RETRY.into(),
            label: "Retry the job".into(),
            consequences: "The job is queued again with a fresh attempt budget.".into(),
        },
        QuestionOption {
            key: OPT_STOP.into(),
            label: "Stop and cancel the objective".into(),
            consequences: "The objective is cancelled.".into(),
        },
    ]
}

/// The answer as text: the chosen option's label and the free text.
pub(crate) fn answer_text(q: &Question) -> String {
    let Some(a) = &q.answer else {
        return String::new();
    };
    let mut parts = Vec::new();
    if !a.option_key.is_empty() {
        let label = q
            .options
            .iter()
            .filter(|o| o.key == a.option_key)
            .map(|o| o.label.clone())
            .next_back()
            .unwrap_or_else(|| a.option_key.clone());
        parts.push(label);
    }
    if !a.text.is_empty() {
        parts.push(a.text.clone());
    }
    parts.join(" — ")
}

/// Orders tasks so that dependencies come first (stable otherwise).
pub(crate) fn order_by_deps<'t>(tasks: &[&'t accord_board::Task]) -> Vec<&'t accord_board::Task> {
    let mut out: Vec<&accord_board::Task> = Vec::with_capacity(tasks.len());
    let mut left: Vec<&accord_board::Task> = tasks.to_vec();
    while !left.is_empty() {
        let before = left.len();
        let mut rest = Vec::new();
        for t in left {
            let ready = t.data.deps.iter().all(|d| {
                out.iter().any(|o| o.rec.id == *d) || !tasks.iter().any(|x| x.rec.id == *d)
            });
            if ready {
                out.push(t);
            } else {
                rest.push(t);
            }
        }
        if rest.len() == before {
            out.extend(rest);
            break;
        }
        left = rest;
    }
    out
}

impl Wtx<'_, '_> {
    /// Runs derivation and advance to a fixpoint, then stores the
    /// objective's phase, readiness, state and status reason.
    pub(crate) fn settle(&mut self) -> Result<()> {
        let mut iter = 0;
        loop {
            self.supersede()?;
            let b = self.board()?;
            if !self.advance_once(&b)? {
                break;
            }
            if iter >= MAX_SETTLE_ITERATIONS {
                tracing::warn!(objective = %self.obj_id, "engine: advance did not reach a fixpoint");
                break;
            }
            iter += 1;
        }
        self.finalize_status()
    }

    /// Reopens stale approvals and supersedes baselines/plans that are no
    /// longer current (or no longer the latest), to a fixpoint.
    pub(crate) fn supersede(&mut self) -> Result<()> {
        for _ in 0..MAX_SETTLE_ITERATIONS {
            let b = self.board()?;
            let mut did = false;
            for a in b.stale_approvals() {
                let why = b.approval_currency(a).err().unwrap_or_default();
                let r = self.set_state(&a.rec.id, ApprovalState::Reopened.as_str(), COORDINATOR)?;
                let p = crate::payload! {
                    "target": a.data.target,
                    "target_kind": a.data.target_kind,
                    "verdict": a.data.verdict,
                    "reason": why,
                };
                self.event(
                    EventType::ApprovalReopened,
                    &a.rec.id,
                    r.rev,
                    COORDINATOR,
                    Some(p),
                )?;
                did = true;
            }
            let lb = b.latest_baseline().map(|x| x.rec.id.clone());
            for bl in b.baselines() {
                if bl.state == BaselineState::Superseded {
                    continue;
                }
                if lb.as_ref().is_some_and(|id| *id != bl.rec.id) || !b.baseline_current(bl) {
                    self.set_state(&bl.rec.id, BaselineState::Superseded.as_str(), COORDINATOR)?;
                    did = true;
                }
            }
            let lp = b.latest_plan().map(|x| x.rec.id.clone());
            for p in b.plans() {
                if p.state == PlanState::Superseded {
                    continue;
                }
                if lp.as_ref().is_some_and(|id| *id != p.rec.id) || !b.plan_current(p) {
                    self.set_state(&p.rec.id, PlanState::Superseded.as_str(), COORDINATOR)?;
                    did = true;
                }
            }
            if !did {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Recomputes and stores phase, readiness, state and reason.
    pub(crate) fn finalize_status(&mut self) -> Result<()> {
        let b = self.board()?;
        let (ready, _) = b.readiness();
        let mut phase = b.phase();
        let mut state = b.objective_state();
        let mut reason = b.objective_data().status_reason.clone();
        if !sticky(state) {
            // A request whose answer blocks nothing never holds the
            // objective: it stays in the inbox while the work goes on.
            let open: Vec<_> = b
                .open_questions()
                .into_iter()
                .filter(|q| !accord_board::blocks_nothing(q))
                .collect();
            let active = b
                .jobs()
                .iter()
                .any(|j| matches!(j.state, JobState::Queued | JobState::Running));
            let holding = if ready == Readiness::NotReady {
                None
            } else {
                self.verify_in_flight(&b)?
            };
            if let Some(att) = holding {
                // Ready, but a tester is still at work on the candidate: its
                // remaining reports may still break readiness.
                state = ObjectiveState::Active;
                reason = format!("verification in progress: completion waits for attempt {att}");
                phase = Phase::Verification;
            } else if ready != Readiness::NotReady {
                state = ObjectiveState::Completed;
                reason = ready.as_str().to_owned();
                phase = Phase::Done;
            } else if b.objective_wide_question_open() || (!open.is_empty() && !active) {
                let ids: Vec<&str> = open.iter().map(|q| q.rec.id.as_str()).collect();
                state = ObjectiveState::WaitingInput;
                reason = format!("waiting for your answer to {}", ids.join(", "));
            } else if self.stuck_after_accept(&b) {
                state = ObjectiveState::Blocked;
                reason = "correction rounds ran out and the plan accepts the latest result, but required criteria still fail; agreement never overrides a failing check — accept an exception or re-plan".to_owned();
            } else if !self.blocked.is_empty() {
                state = ObjectiveState::Blocked;
                reason = self.blocked.clone();
            } else {
                state = ObjectiveState::Active;
                reason = String::new();
            }
        }
        let phase_id = if phase == Phase::Custom {
            b.open_phase().map(|p| p.id.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        self.set_objective(Some(state), COORDINATOR, |o| {
            o.phase = phase;
            o.phase_id = phase_id;
            o.readiness = ready;
            o.status_reason = reason;
        })
    }

    /// Performs at most one record-changing step of the workflow (or the job
    /// reconciliation); reports whether records changed.
    pub(crate) fn advance_once(&mut self, b: &Board) -> Result<bool> {
        if sticky(b.objective_state()) {
            return Ok(false);
        }
        if self.withdraw_stale_questions(b)? {
            return Ok(true);
        }
        // The manager runs beside the work (its own slot) and is never held
        // by an open question.
        if self.manager_step(b)? {
            return Ok(true);
        }
        if b.readiness().0 != Readiness::NotReady {
            // Completion waits for a verify attempt still in flight on the
            // current candidate (like its partial results); nothing else is
            // needed meanwhile.
            if self.verify_in_flight(b)?.is_none() {
                self.cancel_queued_jobs("objective is complete")?;
            }
            return Ok(false);
        }
        if self.resume_parked(b)? {
            return Ok(true);
        }
        let deferred = self.deferred_records()?;
        if self.auto_findings(b, &deferred)?
            || self.route_findings(b, &deferred)?
            || self.resolve_findings(b, &deferred)?
        {
            return Ok(true);
        }
        if self.task_questions(b)? {
            return Ok(true);
        }
        if b.objective_wide_question_open() {
            return Ok(false);
        }
        if self.job_phase(b)? {
            return Ok(true);
        }
        // A job the phase cancelled releases its deferred results: go round
        // again so they are processed in this transaction.
        Ok(!deferred.is_empty() && self.deferred_records()? != deferred)
    }

    /// The records whose effects advance holds back: everything created by
    /// the attempts of a live (queued or running) job of the objective whose
    /// latest attempt has not delivered its terminal report. A job's partial
    /// results are acted on once its terminal report is accepted (in that
    /// report's advance), or once the job stops being live (succeeded,
    /// failed or cancelled). An attempt that ends without a terminal report
    /// and is retried (retry, rejected, abandoned) keeps its partial results
    /// deferred until the retry delivers its terminal report, so acting on
    /// them cannot make the retry impossible; a job that fails for good has
    /// them processed at once.
    pub(crate) fn deferred_records(&self) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        for j in self.tx.list_jobs(&self.obj_id)? {
            if !matches!(
                j.state,
                JobState::Queued | JobState::Running | JobState::Waiting
            ) {
                continue;
            }
            let mut attempts = self.tx.list_attempts_by_job(&j.id)?;
            attempts.sort_by_key(|a| a.n);
            let mut logs = Vec::with_capacity(attempts.len());
            for a in &attempts {
                logs.push(attempt_log(self.rtx(), &a.id)?);
            }
            if logs.last().is_none_or(|l| l.terminal.is_some()) {
                continue;
            }
            // The attempts since the job's last terminal report.
            for l in logs.iter().rev().take_while(|l| l.terminal.is_none()) {
                out.extend(l.records.iter().cloned());
            }
        }
        Ok(out)
    }

    /// The attempt of a running verify job on the current candidate that
    /// has not delivered its terminal report, if any. While there is one,
    /// readiness does not complete the objective (its partial results are
    /// deferred; so is the completion they imply). Once the attempt reports
    /// `verify.complete`, the receipt and all remaining gates determine readiness.
    pub(crate) fn verify_in_flight(&self, b: &Board) -> Result<Option<String>> {
        let Some(cand) = b.current_candidate() else {
            return Ok(None);
        };
        for j in self.tx.list_jobs(&self.obj_id)? {
            if j.kind != JobKind::Verify
                || j.state != JobState::Running
                || j.subject_id != cand.rec.id
            {
                continue;
            }
            let Some(a) = self
                .tx
                .list_attempts_by_job(&j.id)?
                .into_iter()
                .max_by_key(|a| a.n)
            else {
                continue;
            };
            if matches!(a.state, AttemptState::Running | AttemptState::Uncertain)
                && attempt_log(self.rtx(), &a.id)?.terminal.is_none()
            {
                return Ok(Some(a.id));
            }
        }
        Ok(None)
    }

    // ------------------------------------------------------------ questions

    /// Creates a coordinator question unless an open one with the same
    /// escalation and subject exists; returns whether one was created.
    pub(crate) fn escalate(&mut self, b: &Board, mut q: Question) -> Result<bool> {
        if b.open_questions()
            .iter()
            .any(|o| o.data.escalation == q.escalation && o.data.subject_id == q.subject_id)
        {
            return Ok(false);
        }
        q.source = COORDINATOR.to_owned();
        let id = self.derived_id(Kind::Question.id_prefix());
        let r = self.create(
            &id,
            Kind::Question,
            "",
            QuestionState::Open.as_str(),
            &q,
            COORDINATOR,
        )?;
        let p = crate::payload! {"escalation": q.escalation, "subject_id": q.subject_id};
        self.event(EventType::Escalated, &r.id, r.rev, COORDINATOR, Some(p))?;
        Ok(true)
    }

    /// Applies the effect of the user's answer to a question.
    pub(crate) fn on_answer(&mut self, qid: &str, q: &Question) -> Result<()> {
        let key = q
            .answer
            .as_ref()
            .map(|a| a.option_key.clone())
            .unwrap_or_default();
        if key == OPT_STOP
            && matches!(
                q.escalation,
                Some(
                    Escalation::DesignRounds
                        | Escalation::PlanRounds
                        | Escalation::ReviewCycles
                        | Escalation::CorrectionRounds
                        | Escalation::OutputRounds
                        | Escalation::JobFailed
                        | Escalation::NoProgress
                        | Escalation::TaskBlocked
                )
            )
        {
            let actor = self.actor_string();
            return self.cancel_objective(&format!("stopped by user at question {qid}"), &actor);
        }
        let actor = self.actor_string();
        match q.escalation {
            None => self.revisit_asker(q)?,
            Some(
                Escalation::DesignRounds
                | Escalation::PlanRounds
                | Escalation::ReviewCycles
                | Escalation::CorrectionRounds
                | Escalation::OutputRounds,
            ) => self.on_no_accord_answer(qid, q)?,
            Some(Escalation::PlanSelection) => self.on_plan_selection(q, &actor)?,
            Some(Escalation::PhaseApproval) => self.on_phase_approval(q, qid)?,
            Some(Escalation::Acceptance) => self.on_acceptance(q, qid)?,
            Some(Escalation::InterfaceRequest) => self.on_interface_answer(qid, q)?,
            Some(Escalation::TaskBlocked) => {
                if let Ok(t) = self.tx.get_record(&q.subject_id)
                    && t.state == TaskState::Blocked.as_str()
                {
                    let mut d = t.decode::<Task>()?;
                    d.blocker.clear();
                    self.update(&t.id, TaskState::Implementing.as_str(), &d, &actor)?;
                }
            }
            Some(Escalation::JobFailed | Escalation::NoProgress) => {
                if key == OPT_RETRY {
                    let j = self.tx.get_job(&q.subject_id)?;
                    if matches!(
                        j.state,
                        JobState::Failed | JobState::Succeeded | JobState::Cancelled
                    ) {
                        self.requeue_job(j, true)?;
                    }
                }
            }
            Some(Escalation::ProductFinding) => {
                if let Ok(f) = self.tx.get_record(&q.subject_id)
                    && (f.state == FindingState::Open.as_str()
                        || f.state == FindingState::Routed.as_str())
                {
                    let mut d = f.decode::<Finding>()?;
                    d.resolution = format!("answered by user ({qid}): {}", answer_text(q));
                    self.update(&f.id, FindingState::Resolved.as_str(), &d, COORDINATOR)?;
                }
            }
            Some(Escalation::ManualModel) => {
                let Some((per, subject, agent)) =
                    crate::persona::parse_manual_subject(&q.subject_id)
                else {
                    return Err(accord_core::Error::internal(format!(
                        "malformed manual_model subject {:?}",
                        q.subject_id
                    )));
                };
                let b = self.board()?;
                let role = self.role_by_persona(&b, per, &agent).ok_or_else(|| {
                    accord_core::Error::gate(format!("the plan no longer has the {agent} ({per})"))
                })?;
                let ex = self.exclusion(&b, &role, &subject);
                self.create_assignment(&role, &subject, &key, &ex)?;
            }
        }
        Ok(())
    }

    /// The rule for an answered worker question: the asking persona's stage
    /// runs again with the answer while that stage's artifact is not yet
    /// approved. When the asker's run produced an unapproved artifact along
    /// with the question, that artifact is set aside so a new round is
    /// wanted (architect: proposed baseline superseded; planner: proposed
    /// plan superseded; implementer: task in review → implementing). Other
    /// personas' answers flow downstream; reconcile re-queues the asker's
    /// own job because an answer arrived after its last attempt.
    pub(crate) fn revisit_asker(&mut self, q: &Question) -> Result<()> {
        // An agent's request (a ticket) is answered into the asking job: it
        // parked if the answer blocked its result, and resumes.
        if q.ticket.is_some() {
            return Ok(());
        }
        let (per, asg_id) = q.source.split_once(':').unwrap_or((q.source.as_str(), ""));
        let b = self.board()?;
        match per.parse::<Persona>() {
            Ok(Persona::Architect) => {
                if b.approved_baseline().is_some() {
                    return Ok(());
                }
                if let Some(lb) = b.latest_baseline()
                    && lb.state == BaselineState::Proposed
                {
                    self.set_state(&lb.rec.id, BaselineState::Superseded.as_str(), COORDINATOR)?;
                }
            }
            Ok(Persona::Planner) => {
                if b.approved_plan().is_some() {
                    return Ok(());
                }
                if let Some(lp) = b.latest_plan()
                    && lp.state == PlanState::Proposed
                {
                    self.set_state(&lp.rec.id, PlanState::Superseded.as_str(), COORDINATOR)?;
                }
            }
            Ok(Persona::Author) => {
                let Ok(a) = self.tx.get_assignment(asg_id) else {
                    return Ok(());
                };
                let phase = a.subject_id.split_once(':').map_or("", |(_, p)| p);
                if let Some(o) = b.output_for_phase(phase)
                    && o.state == accord_core::record::OutputState::Proposed
                {
                    self.set_state(
                        &o.rec.id,
                        accord_core::record::OutputState::Reopened.as_str(),
                        COORDINATOR,
                    )?;
                }
            }
            Ok(Persona::Implementer) => {
                let Ok(a) = self.tx.get_assignment(asg_id) else {
                    return Ok(()); // unknown asker: nothing to revisit
                };
                if let Some(t) = b.task_by_id(&a.subject_id)
                    && t.state == TaskState::InReview
                {
                    self.set_state(&t.rec.id, TaskState::Implementing.as_str(), COORDINATOR)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Raises the user question for escalated and blocked tasks.
    pub(crate) fn task_questions(&mut self, b: &Board) -> Result<bool> {
        for t in b.live_tasks() {
            let q = match t.state {
                TaskState::Escalated => {
                    let Some(phase) = b.task_phase(t).cloned() else {
                        continue;
                    };
                    let what = steps::NoAccord::Review {
                        task_id: t.rec.id.clone(),
                        cycles: t.data.review_cycles,
                        limit: b.task_round_limit(t),
                    };
                    match self.no_accord(b, &phase, what)? {
                        steps::Step::Changed => return Ok(true),
                        _ => continue,
                    }
                }
                TaskState::Blocked => Question {
                    title: format!("Task {:?} is blocked", t.data.title),
                    context: format!(
                        "The implementer of task {} reported a blocker: {}",
                        t.rec.id, t.data.blocker
                    ),
                    options: vec![
                        QuestionOption {
                            key: OPT_CONTINUE.into(),
                            label: "Continue with my guidance".into(),
                            consequences: "The task returns to implementation; your answer text is passed to the implementer.".into(),
                        },
                        QuestionOption {
                            key: OPT_STOP.into(),
                            label: "Stop and cancel the objective".into(),
                            consequences: "The objective is cancelled.".into(),
                        },
                    ],
                    recommendation: "Answer with guidance that resolves the blocker.".into(),
                    blocks: vec![t.rec.id.clone()],
                    escalation: Some(Escalation::TaskBlocked),
                    subject_id: t.rec.id.clone(),
                    ..Default::default()
                },
                _ => continue,
            };
            if self.escalate(b, q)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Answers open `job_failed` / `no_progress` questions about a job with
    /// `retry`.
    pub(crate) fn clear_job_escalations(&mut self, job_id: &str, text: &str) -> Result<()> {
        for r in self.tx.list_records(&self.obj_id, &[Kind::Question])? {
            if r.state != QuestionState::Open.as_str() {
                continue;
            }
            let mut q = r.decode::<Question>()?;
            if matches!(
                q.escalation,
                Some(Escalation::JobFailed | Escalation::NoProgress)
            ) && q.subject_id == job_id
            {
                q.answer = Some(Answer {
                    option_key: OPT_RETRY.into(),
                    text: text.into(),
                    ..Default::default()
                });
                self.update(&r.id, QuestionState::Answered.as_str(), &q, COORDINATOR)?;
            }
        }
        Ok(())
    }

    /// Revoke running jobs as well so the scheduler stops their process groups.
    pub(crate) fn cancel_objective(&mut self, reason: &str, actor: &str) -> Result<()> {
        let reason = reason.to_owned();
        let why = format!("objective cancelled: {reason}");
        self.set_objective(Some(ObjectiveState::Cancelled), actor, |o| {
            o.status_reason = reason;
        })?;
        for job in self.tx.list_jobs(&self.obj_id)? {
            if matches!(
                job.state,
                JobState::Running | JobState::Queued | JobState::Waiting
            ) {
                self.set_job_state(job, JobState::Cancelled, &why)?;
            }
        }
        Ok(())
    }
}
