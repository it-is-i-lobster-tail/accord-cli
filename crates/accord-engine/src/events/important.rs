//! Current, minimal notifications derived from a bounded page of the event log.

use accord_core::record::{
    ApprovalState, Escalation, ManagerRequestState, ObjectiveState, Question, QuestionState,
};
use accord_core::{AttemptState, Event, EventType, JobState, Kind, Result};
use accord_store::{ReadTx, StoreError};
use serde_json::{Value, json};

use crate::Inner;

fn present<T>(result: accord_store::Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn terminal(state: &str) -> bool {
    matches!(
        state.parse(),
        Ok(ObjectiveState::Failed | ObjectiveState::Completed | ObjectiveState::Cancelled)
    )
}

fn signal(tx: &ReadTx<'_>, inner: &Inner, e: &Event) -> Result<Option<Value>> {
    let Some(kind) = e.kind() else {
        return Ok(None);
    };
    let data = e.payload.as_ref().unwrap_or(&Value::Null);
    let obj = &e.objective_id;
    match kind {
        EventType::RecordCreated | EventType::Escalated
            if kind == EventType::Escalated || data["kind"] == "question" =>
        {
            let Some(q) = present(tx.get_record(&e.record_id))? else {
                return Ok(None);
            };
            if q.objective_id != *obj
                || q.kind != Kind::Question
                || q.state != QuestionState::Open.as_str()
                || terminal(&tx.get_record(obj)?.state)
            {
                return Ok(None);
            }
            let question = q.decode::<Question>()?;
            // Service-raised questions generate both record.created and escalated.
            if question.escalation.is_some() != (kind == EventType::Escalated) {
                return Ok(None);
            }
            let name = match question.escalation {
                Some(Escalation::PhaseApproval) => {
                    let b = crate::wtx::load_board(tx, inner, obj, true)?;
                    if !b
                        .pending_approvals()
                        .iter()
                        .any(|(_, subject)| *subject == question.subject_id)
                    {
                        return Ok(None);
                    }
                    "approval_needed"
                }
                Some(Escalation::Acceptance) => {
                    let b = crate::wtx::load_board(tx, inner, obj, true)?;
                    if b.acceptance_mode() != accord_plan::Acceptance::User
                        || b.user_accepted()
                        || b.acceptance_subject().as_deref() != Some(&question.subject_id)
                    {
                        return Ok(None);
                    }
                    "approval_needed"
                }
                Some(_) => "escalation",
                None => "question",
            };
            Ok(Some(json!({"signal":name})))
        }
        EventType::RecordCreated | EventType::RecordUpdated
            if data["kind"] == "manager_request" =>
        {
            let Some(r) = present(tx.get_record(&e.record_id))? else {
                return Ok(None);
            };
            if r.kind != Kind::ManagerRequest || r.objective_id != *obj || r.rev != e.record_rev {
                return Ok(None);
            }
            let name = match r.state.parse() {
                Ok(ManagerRequestState::Answered) => "manager_answered",
                Ok(ManagerRequestState::Failed) => "manager_failed",
                _ => return Ok(None),
            };
            Ok(Some(json!({"signal":name})))
        }
        EventType::ApprovalReopened => {
            let b = crate::wtx::load_board(tx, inner, obj, false)?;
            let Some(a) = b.approvals().iter().find(|a| a.rec.id == e.record_id) else {
                return Ok(None);
            };
            let target = &a.data.target.id;
            if terminal(b.objective_state().as_str())
                || a.state != ApprovalState::Reopened
                || b.record(target)
                    .is_none_or(|r| matches!(r.state.as_str(), "superseded" | "cancelled"))
                || b.approvals_for(target).into_iter().any(|newer| {
                    b.approval_current(newer)
                        && (newer.data.persona == a.data.persona
                            || newer.data.persona == accord_core::Persona::User)
                })
            {
                return Ok(None);
            }
            Ok(Some(
                json!({"signal":"approval_reopened","target_id":target}),
            ))
        }
        EventType::JobFailed => {
            let Some(id) = data["job_id"].as_str() else {
                return Ok(None);
            };
            let Some(j) = present(tx.get_job(id))? else {
                return Ok(None);
            };
            if j.objective_id != *obj
                || j.state != JobState::Failed
                || data["attempts"].as_i64().is_some_and(|n| n != j.attempts)
            {
                return Ok(None);
            }
            Ok(Some(json!({"signal":"job_failed","job_id":j.id})))
        }
        EventType::AttemptUncertain => {
            let Some(id) = data["attempt_id"].as_str() else {
                return Ok(None);
            };
            let Some(a) = present(tx.get_attempt(id))? else {
                return Ok(None);
            };
            if a.state != AttemptState::Uncertain || tx.get_job(&a.job_id)?.objective_id != *obj {
                return Ok(None);
            }
            Ok(Some(
                json!({"signal":"attempt_uncertain","attempt_id":a.id,"job_id":a.job_id}),
            ))
        }
        EventType::StatusChanged => {
            let Some(state) = data["to"].as_str() else {
                return Ok(None);
            };
            if !(terminal(state)
                || matches!(
                    state.parse(),
                    Ok(ObjectiveState::Paused | ObjectiveState::Blocked)
                ))
                || tx.get_record(obj)?.state != state
                || tx.latest_event_seq(obj, EventType::StatusChanged)? != Some(e.seq)
            {
                return Ok(None);
            }
            Ok(Some(json!({"signal":"objective_status","state":state})))
        }
        _ => Ok(None),
    }
}

pub(super) fn filter(tx: &ReadTx<'_>, inner: &Inner, raw: Vec<Event>) -> Result<Vec<Event>> {
    let mut selected = Vec::new();
    for mut e in raw {
        if let Some(payload) = signal(tx, inner, &e)? {
            // Actor strings, request IDs, and original payloads can contain
            // operator-supplied text. Only verified identifiers and enums leave.
            if matches!(
                e.kind(),
                Some(EventType::JobFailed | EventType::AttemptUncertain)
            ) {
                e.record_id.clear();
                e.record_rev = 0;
            }
            e.actor.clear();
            e.request_id.clear();
            e.payload = Some(payload);
            selected.push(e);
        }
    }
    Ok(selected)
}
