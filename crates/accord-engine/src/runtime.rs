//! The scheduler's write path: attempt outcomes and budget exhaustion.
//!
//! * [`Engine::exec`](crate::Engine::exec) / [`Engine::query`](crate::Engine::query)
//!   run a closure in one write / read transaction (the scheduler claims
//!   jobs, creates attempts and issues tokens with
//!   [`crate::persona::issue_attempt_token`] inside `exec`).
//! * [`Engine::finish_attempt`](crate::Engine::finish_attempt) records an
//!   attempt's outcome, revokes its token, and reconciles the job, all in
//!   one transaction, then settles the objective:
//!   * `Succeeded` → job succeeded;
//!   * `Abandoned` → job re-queued now (resuming); not counted against the
//!     attempt budget, but the job fails once it has
//!     [`MAX_ABANDONED_PER_JOB`] abandoned attempts since the last user retry;
//!   * `Retry` → re-queued after [`Limits::retry_backoff`] of the attempts
//!     used, or failed once the attempt budget is spent;
//!   * `Rejected` → re-queued now with fresh context, or failed once the
//!     budget is spent;
//!   * `Failed` → job failed.
//!
//!   A failed job raises a `job_failed` question (retry / stop), or fails
//!   the objective when its plan phase says `on_attempts_exhausted: fail`. On a
//!   cancelled or failed objective a re-queue becomes a cancellation. It is
//!   idempotent: an attempt that is no longer running/uncertain is left
//!   alone.
//! * [`Engine::budget_exhausted`](crate::Engine::budget_exhausted) fails an
//!   objective whose attempt or cost budget is spent and cancels its queued
//!   jobs (idempotent).
//!
//! [`Limits::retry_backoff`]: accord_core::config::Limits::retry_backoff

use accord_core::record::{ArtifactRef, Escalation, Objective, ObjectiveState, Question};
use accord_core::{Actor, AttemptState, Config, Error, JobState, MAX_ABANDONED_PER_JOB, Result};
use accord_store::WriteTx;

use crate::Inner;
use crate::events::committed;
use crate::persona::revoke_attempt_token;
use crate::workflow::retry_options;
use crate::wtx::{COORDINATOR, Wtx};

/// How an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OutcomeKind {
    /// The worker made its terminal report.
    Succeeded,
    /// Reports were rejected; re-run with fresh context.
    Rejected,
    /// A transient failure; retry after backoff.
    Retry,
    /// The attempt was abandoned (service restart, lease lost); resume.
    Abandoned,
    /// A permanent failure.
    Failed,
}

/// An attempt's outcome, reported by the scheduler.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AttemptOutcome {
    /// The attempt.
    pub attempt_id: String,
    /// How it ended.
    pub kind: OutcomeKind,
    /// Human-readable error, if any.
    pub error: String,
    /// The error code of a rejected report, if any.
    pub error_code: String,
    /// Provider session ID (kept for resumption).
    pub session_id: String,
    /// Cost of the attempt.
    pub cost_usd: f64,
    /// The attempt log artifact.
    pub log: Option<ArtifactRef>,
}

impl AttemptOutcome {
    /// An outcome of `kind` for `attempt_id` with no other details.
    pub fn new(attempt_id: impl Into<String>, kind: OutcomeKind) -> Self {
        AttemptOutcome {
            attempt_id: attempt_id.into(),
            kind,
            error: String::new(),
            error_code: String::new(),
            session_id: String::new(),
            cost_usd: 0.0,
            log: None,
        }
    }
}

pub(crate) fn exec<T>(inner: &Inner, f: impl FnOnce(&mut WriteTx<'_>) -> Result<T>) -> Result<T> {
    inner.write(|tx| {
        let start = tx.max_seq()?;
        let v = f(tx)?;
        let c = committed(tx, start, "")?;
        Ok((v, c))
    })
}

pub(crate) fn objective_config(inner: &Inner, objective_id: &str) -> Result<Config> {
    inner.store.read(|tx| {
        let r = tx.get_record(objective_id)?;
        let od = r.decode::<Objective>()?;
        Ok(inner.cfg.resolve(od.overrides.as_ref()))
    })
}

pub(crate) fn finish_attempt(inner: &Inner, out: AttemptOutcome) -> Result<()> {
    let obj = inner.store.read::<_, Error, _>(|tx| {
        Ok(tx
            .get_job(&tx.get_attempt(&out.attempt_id)?.job_id)?
            .objective_id)
    })?;
    let action = crate::effects::Action::Finish(out.clone());
    inner.write_with_git(&obj,&action,|tx,git| {
        let start = tx.max_seq()?;
        let mut at = tx.get_attempt(&out.attempt_id)?;
        if at.state != AttemptState::Running && at.state != AttemptState::Uncertain {
            return Ok(((), None));
        }
        let mut j = tx.get_job(&at.job_id)?;
        let obj = j.objective_id.clone();
        let now = inner.clock.now();
        let mut w = Wtx::new(inner, tx, format!("finish:{}", at.id), Actor::coordinator());
        w.git=git;
        w.obj_id.clone_from(&obj);
        // An attempt that parked, or ended while a request that blocks its
        // result is open, ends waiting (no failure, no budget used).
        let parked = if j.state == JobState::Running && out.kind != OutcomeKind::Failed {
            w.parks(&j, &at)?
        } else {
            None
        };
        at.state = match out.kind {
            OutcomeKind::Succeeded => AttemptState::Succeeded,
            OutcomeKind::Abandoned => AttemptState::Abandoned,
            OutcomeKind::Rejected | OutcomeKind::Retry | OutcomeKind::Failed => {
                AttemptState::Failed
            }
        };
        at.ended_at = Some(now);
        at.error.clone_from(&out.error);
        at.cost_usd += out.cost_usd;
        if !out.session_id.is_empty() {
            at.session_id.clone_from(&out.session_id);
        }
        if out.log.is_some() {
            at.log.clone_from(&out.log);
        }
        revoke_attempt_token(&mut at);
        if let Ok(mut a) = w.tx.get_assignment(&j.assignment_id) {
            a.attempts += 1;
            a.cost_usd += out.cost_usd;
            if !out.session_id.is_empty() {
                a.session_id.clone_from(&out.session_id);
            }
            w.tx.update_assignment(&a)?;
        }
        if let Some(done) = parked {
            let (obj_rec, _) = w.objective()?;
            let dead = matches!(
                obj_rec.state_as::<Objective>()?,
                ObjectiveState::Cancelled | ObjectiveState::Failed
            );
            if dead {
                at.state = AttemptState::Parked;
                w.tx.update_attempt(&at)?;
                w.set_job_state(j, JobState::Cancelled, "objective is no longer running")?;
            } else {
                w.park_attempt(j, &mut at, &done)?;
                w.tx.update_attempt(&at)?;
            }
            w.settle()?;
            drop(w);
            let c = committed(tx, start, &obj)?;
            return Ok(((), c));
        }
        w.tx.update_attempt(&at)?;
        if j.state == JobState::Running {
            let (obj_rec, _) = w.objective()?;
            let obj_state = obj_rec.state_as::<Objective>()?;
            let dead = matches!(obj_state, ObjectiveState::Cancelled | ObjectiveState::Failed);
            j.error.clone_from(&out.error);
            let limits = w.config()?.limits;
            enum Next {
                Succeed,
                Requeue(time::OffsetDateTime, String),
                Fail(String),
            }
            if out.kind == OutcomeKind::Abandoned {
                // Not the worker's fault: an abandoned attempt does not use
                // the attempt budget, but abandonment is bounded separately.
                j.abandoned += 1;
            }
            let used = j.attempts_used();
            let exhausted = used >= j.max_attempts;
            let next = match out.kind {
                OutcomeKind::Succeeded => Next::Succeed,
                OutcomeKind::Abandoned if j.abandoned >= MAX_ABANDONED_PER_JOB => Next::Fail(format!(
                    "attempt abandoned {} times (service restarts or lost leases)",
                    j.abandoned
                )),
                OutcomeKind::Abandoned => Next::Requeue(now, "attempt abandoned; resuming".into()),
                OutcomeKind::Retry if exhausted => Next::Fail("attempts exhausted".into()),
                OutcomeKind::Retry => {
                    let n = u32::try_from(used.max(1)).unwrap_or(u32::MAX);
                    Next::Requeue(
                        now + limits.retry_backoff(n).to_time(),
                        "retry after transient failure".into(),
                    )
                }
                OutcomeKind::Rejected if exhausted => Next::Fail(format!(
                    "reports rejected repeatedly ({})",
                    out.error_code
                )),
                OutcomeKind::Rejected => Next::Requeue(
                    now,
                    format!(
                        "report rejected ({}); re-queued with fresh context",
                        out.error_code
                    ),
                ),
                OutcomeKind::Failed => Next::Fail("permanent failure".into()),
            };
            match next {
                Next::Succeed => w.set_job_state(j, JobState::Succeeded, "")?,
                Next::Requeue(not_before, why) => {
                    if dead {
                        w.set_job_state(
                            j,
                            JobState::Cancelled,
                            &format!("objective is {obj_state}"),
                        )?;
                    } else {
                        j.state = JobState::Queued;
                        j.not_before = not_before;
                        w.tx.update_job(&j)?;
                        w.note_job(&j.id);
                        w.job_event(&j, accord_core::EventType::JobQueued, &why)?;
                    }
                }
                Next::Fail(why) => {
                    let (jid, kind) = (j.id.clone(), j.kind);
                    let phase = crate::plan::job_phase_id(j.input.as_ref()).map(str::to_owned);
                    let started = j.attempts - j.attempt_base;
                    w.set_job_state(j, JobState::Failed, &out.error)?;
                    let b = w.board()?;
                    let fail = b
                        .plan()
                        .and_then(|p| crate::plan::job_phase(p, kind, phase.as_deref()))
                        .is_some_and(|ph| {
                            ph.on_attempts_exhausted == accord_plan::OnAttemptsExhausted::Fail
                        });
                    if kind == accord_core::JobKind::Manage {
                        // Nothing waits on the manager: its requests fail
                        // and the items for the user stay as they are.
                        let failed = w.tx.get_job(&jid)?;
                        w.manager_job_failed(&failed, &out.error)?;
                    } else if !dead && fail {
                        w.fail_objective(&format!(
                            "job {jid} ({kind}) failed: {why} after {started} attempt(s) (on_attempts_exhausted: fail): {}",
                            out.error
                        ))?;
                    } else if !dead {
                        w.escalate(
                            &b,
                            Question {
                                title: format!("Job {jid} ({kind}) failed"),
                                context: format!(
                                    "{why} after {started} attempt(s): {}",
                                    out.error
                                ),
                                options: retry_options(),
                                recommendation: "Check the attempt log in the work view; retry if the cause was transient.".into(),
                                escalation: Some(Escalation::JobFailed),
                                subject_id: jid,
                                ..Default::default()
                            },
                        )?;
                    }
                }
            }
        }
        w.settle()?;
        drop(w);
        let c = committed(tx, start, &obj)?;
        Ok(((), c))
    })
}

pub(crate) fn budget_exhausted(inner: &Inner, objective_id: &str, reason: &str) -> Result<()> {
    inner.write(|tx| {
        let start = tx.max_seq()?;
        budget_exhausted_in(inner, tx, objective_id, reason)?;
        let c = committed(tx, start, objective_id)?;
        Ok(((), c))
    })
}

pub(crate) fn budget_exhausted_in(
    inner: &Inner,
    tx: &mut WriteTx<'_>,
    objective_id: &str,
    reason: &str,
) -> Result<()> {
    let start = tx.max_seq()?;
    let r = tx.get_record(objective_id)?;
    if r.kind != accord_core::Kind::Objective {
        return Err(Error::not_found(format!(
            "objective {objective_id} not found"
        )));
    }
    if matches!(
        r.state_as::<Objective>()?,
        ObjectiveState::Cancelled | ObjectiveState::Failed | ObjectiveState::Completed
    ) {
        return Ok(());
    }
    let mut w = Wtx::new(
        inner,
        tx,
        format!("budget:{objective_id}:{start}"),
        Actor::coordinator(),
    );
    w.obj_id = objective_id.to_owned();
    let reason = if reason.is_empty() {
        "budget exhausted".to_owned()
    } else {
        reason.to_owned()
    };
    let why = format!("objective failed: {reason}");
    w.set_objective(Some(ObjectiveState::Failed), COORDINATOR, |o| {
        o.status_reason = reason;
    })?;
    w.cancel_queued_jobs(&why)?;
    Ok(())
}
