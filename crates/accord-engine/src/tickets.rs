//! Tickets and parking (docs/PLANS.md, "Agents are not blocked").
//!
//! Every request an agent makes — a question to the user, an interface
//! request, a consultation — is recorded with a [`Ticket`]: what its answer
//! blocks (`nothing`, a named `part`, or the `result`) and the asking job.
//! The agent keeps working; answers reach it through `accord_checkin`.
//!
//! * A result submission (the job kind's terminal op, except `task.block`)
//!   is refused with `gate` while one of the job's tickets that blocks
//!   `result` is open ([`submit_gate`]); the agent parks instead.
//! * `job.park` ends the attempt as *waiting*: the attempt is `parked`,
//!   the job `waiting` and its attempt budget is not charged. An attempt
//!   that simply ends while a result-blocking ticket is open is treated
//!   the same way ([`Wtx::park_attempt`], called by `finish_attempt`).
//! * When every result-blocking ticket of a waiting job is answered, the
//!   job is re-queued on the same assignment (the same provider session)
//!   ([`Wtx::resume_parked`], part of every settle).
//!
//! `nothing` and `part` tickets block no scheduling; questions with a
//! ticket never block a task or the objective.

use accord_board::Board;
use accord_core::ops::{JobPark, terminal_ops};
use accord_core::record::{Ticket, TicketBlocks};
use accord_core::{Attempt, AttemptState, Change, Error, EventType, Job, JobState, Op, Result};

use crate::report::{attempt_log, put_attempt_log};
use crate::wtx::Wtx;

/// The prefix of a parked attempt's `error` (how it ended, for the next
/// prompt), followed by what the agent had done so far.
pub const PARKED_PREFIX: &str = "parked, waiting for answers: ";

/// Whether `changes` submit the job's result (its terminal op; blocking a
/// task is not a result).
pub(crate) fn submits_result(kind: accord_core::JobKind, changes: &[Change]) -> bool {
    let terminal = terminal_ops(kind);
    changes
        .iter()
        .any(|c| terminal.contains(&c.op) && c.op != Op::TaskBlock)
}

/// Refuses a result submission while one of the job's tickets that blocks
/// its result is open.
pub(crate) fn submit_gate(b: &Board, job: &Job, changes: &[Change]) -> Result<()> {
    if !submits_result(job.kind, changes) {
        return Ok(());
    }
    let open = b.open_result_tickets(&job.id);
    if open.is_empty() {
        return Ok(());
    }
    Err(Error::gate(format!(
        "you cannot submit your result while requests that block it are open ({}); keep working on what they do not block, then call accord_park with what you have done so far — the job resumes in this session when the answers arrive",
        open.join(", ")
    ))
    .with_details(serde_json::json!({"open_tickets": open, "park": true})))
}

/// The ticket of a request made by the attempt's job.
pub(crate) fn ticket(
    job: &Job,
    blocks: Option<TicketBlocks>,
    part: &str,
    insist: &str,
) -> Result<Ticket> {
    let blocks = blocks.unwrap_or_default();
    let part = part.trim().to_owned();
    if blocks == TicketBlocks::Part && part.is_empty() {
        return Err(Error::invalid(
            "blocks: part needs part, the name of the part of your work the answer blocks",
        ));
    }
    if blocks != TicketBlocks::Part && !part.is_empty() {
        return Err(Error::invalid("part is only given with blocks: part"));
    }
    Ok(Ticket {
        blocks,
        part,
        job_id: job.id.clone(),
        insist: insist.trim().to_owned(),
    })
}

impl Wtx<'_, '_> {
    /// `job.park`: records the park in the attempt log; the attempt ends
    /// waiting when its process exits (see [`Wtx::park_attempt`]).
    pub(crate) fn job_park(&mut self, p: &JobPark) -> Result<()> {
        let Some(a) = self.agent.clone() else {
            return Err(Error::forbidden("job.park is an agent's op"));
        };
        let b = self.board()?;
        let open = b.open_result_tickets(&a.job.id);
        if open.is_empty() {
            return Err(Error::gate(
                "nothing you asked blocks your result: submit it (answers to your other requests arrive at accord_checkin)",
            ));
        }
        let mut log = attempt_log(self.rtx(), &a.attempt.id)?;
        log.parked = Some(self.req_id.clone());
        log.done_so_far = p.done_so_far.trim().to_owned();
        put_attempt_log(self.tx, &a.attempt.id, &log)
    }

    /// Whether the ending attempt `at` of job `j` parks: it called
    /// `job.park`, or it ends without its terminal report while a ticket
    /// that blocks its result is open. Returns what the agent had done so
    /// far (empty when unknown).
    pub(crate) fn parks(&self, j: &Job, at: &Attempt) -> Result<Option<String>> {
        let log = attempt_log(self.rtx(), &at.id)?;
        if log.terminal.is_some() {
            return Ok(None);
        }
        if log.parked.is_some() {
            return Ok(Some(log.done_so_far));
        }
        let b = self.board()?;
        if b.open_result_tickets(&j.id).is_empty() {
            return Ok(None);
        }
        Ok(Some(String::new()))
    }

    /// Ends `at` as parked and moves `j` to waiting: no attempt budget is
    /// used (`attempt_base` absorbs the attempt).
    pub(crate) fn park_attempt(&mut self, mut j: Job, at: &mut Attempt, done: &str) -> Result<()> {
        at.state = AttemptState::Parked;
        at.error = format!("{PARKED_PREFIX}{done}");
        j.state = JobState::Waiting;
        j.attempt_base += 1;
        j.attempt_base = j.attempt_base.min(j.attempts);
        j.error.clear();
        self.tx.update_job(&j)?;
        let b = self.board()?;
        let open = b.open_result_tickets(&j.id);
        self.job_event(
            &j,
            EventType::JobWaiting,
            &format!("parked, waiting for {}", open.join(", ")),
        )
    }

    /// Re-queues every waiting job whose result-blocking tickets are all
    /// answered (same assignment, so the same provider session); returns
    /// whether one was re-queued.
    pub(crate) fn resume_parked(&mut self, b: &Board) -> Result<bool> {
        let mut did = false;
        for j in b.waiting_jobs() {
            if !b.open_result_tickets(&j.id).is_empty() {
                continue;
            }
            let mut j = j.clone();
            j.state = JobState::Queued;
            j.error.clear();
            j.not_before = self.now();
            self.tx.update_job(&j)?;
            if let Ok(mut a) = self.tx.get_assignment(&j.assignment_id)
                && a.state != accord_core::AssignmentState::Active
            {
                a.state = accord_core::AssignmentState::Active;
                self.tx.update_assignment(&a)?;
            }
            self.note_job(&j.id);
            self.job_event(&j, EventType::JobQueued, "answers arrived; resuming")?;
            did = true;
        }
        Ok(did)
    }
}
