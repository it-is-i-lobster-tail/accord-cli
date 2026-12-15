//! Events: bounded pages, consumer cursors and post-commit dispatch.
//!
//! * [`Engine::events`](crate::Engine::events) reads a page after the
//!   consumer's cursor (or an explicit `after`) and never writes; a cursor
//!   that does not exist yet reads as 0. Agents always read with their
//!   assignment ID as consumer, scoped to their objective.
//! * [`Engine::ack`](crate::Engine::ack) advances a cursor: monotonic,
//!   clamped to the newest event, scoped on first use (a later ack with a
//!   different scope is `invalid`).
//! * After every committed write that appended events the engine
//!   broadcasts one [`Committed`] notice ([`crate::Engine::subscribe`]).
//!   Notices are sent after the commit, never from inside a transaction,
//!   and never for replays, acks or failed reports.
//! * [`Engine::wait_events`](crate::Engine::wait_events) long-polls: an
//!   empty page waits for the next relevant notice (or the timeout) and
//!   reads again.

mod important;

use accord_core::service::{AckRequest, AckResponse, EventsPage, EventsRequest};
use accord_core::{Error, Identity, Kind, Record, Result};
use accord_store::ReadTx;
use tokio::sync::broadcast::error::RecvError;

use crate::{Engine, Inner, permission, spawn};

/// A committed write that appended events `first_seq..=last_seq`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    /// The objective the write concerned (`""` when unknown or service-wide).
    pub objective_id: String,
    /// First event seq appended by the write.
    pub first_seq: i64,
    /// Last event seq appended by the write.
    pub last_seq: i64,
}

/// The notice for a write that started at event seq `start`, if it appended
/// events.
pub(crate) fn committed(
    tx: &ReadTx<'_>,
    start: i64,
    objective_id: &str,
) -> Result<Option<Committed>> {
    let last = tx.max_seq()?;
    Ok((last > start).then(|| Committed {
        objective_id: objective_id.to_owned(),
        first_seq: start + 1,
        last_seq: last,
    }))
}

/// The objective record `id`, or `invalid` / `not_found`.
pub(crate) fn require_objective(tx: &ReadTx<'_>, id: &str) -> Result<Record> {
    if id.is_empty() {
        return Err(Error::invalid("objective_id is required"));
    }
    let r = tx.get_record(id)?;
    if r.kind != Kind::Objective {
        return Err(Error::not_found(format!("objective {id} not found")));
    }
    Ok(r)
}

pub(crate) fn events(inner: &Inner, who: &Identity, req: &EventsRequest) -> Result<EventsPage> {
    permission::check_current(inner, who)?;
    inner.store.read(|tx| {
        permission::viewer_objective(tx, who, &req.objective_id)?;
        let agent = permission::resolve(tx, who, &inner.instance)?;
        let (consumer, scope) =
            permission::event_scope(agent.as_ref(), &req.consumer, &req.objective_id)?;
        // Viewers page with an explicit after position and never share writable cursors.
        let cur = if who.viewer().is_some() {
            None
        } else {
            tx.get_cursor(&consumer)?
        };
        if let Some(c) = &cur
            && c.objective_id != scope
        {
            return Err(Error::invalid(format!(
                "consumer {consumer} has objective scope {:?}, not {scope:?}",
                c.objective_id
            )));
        }
        if !scope.is_empty() {
            require_objective(tx, &scope)?;
        }
        let last = cur.map_or(0, |c| c.last_seq);
        let pos = req.after.map_or(last, |a| a.max(0));
        let limit = usize::try_from(req.effective_limit()).unwrap_or(100);
        let (events, more) = tx.events_after(&scope, pos, limit)?;
        let next_seq = events.last().map_or(pos, |e| e.seq);
        let events = if req.important_only {
            important::filter(tx, inner, events)?
        } else {
            events
        };
        Ok(EventsPage {
            events,
            cursor: last,
            next_seq,
            more,
        })
    })
}

pub(crate) fn ack(inner: &Inner, who: &Identity, req: &AckRequest) -> Result<AckResponse> {
    permission::check_write(who)?;
    inner.store.write(|tx| {
        let agent = permission::resolve(tx, who, &inner.instance)?;
        let (consumer, scope) =
            permission::event_scope(agent.as_ref(), &req.consumer, &req.objective_id)?;
        if !scope.is_empty() {
            require_objective(tx, &scope)?;
        }
        let cursor = tx.advance_cursor(&consumer, &scope, req.seq)?;
        Ok(AckResponse { cursor })
    })
}

pub(crate) async fn wait_events(
    eng: Engine,
    who: Identity,
    mut req: EventsRequest,
    timeout: std::time::Duration,
) -> Result<EventsPage> {
    let deadline = tokio::time::Instant::now() + timeout;
    // Subscribe before the first read so a commit in between is not missed.
    let mut rx = eng.subscribe();
    let scope = match &who {
        Identity::Attempt { objective_id, .. } => objective_id.clone(),
        Identity::User | Identity::Client { .. } => req.objective_id.clone(),
    };
    loop {
        let page = {
            let (e, w, r) = (eng.clone(), who.clone(), req.clone());
            spawn(move || e.events(&w, r)).await?
        };
        if !page.events.is_empty() || page.more || tokio::time::Instant::now() >= deadline {
            return Ok(page);
        }
        if req.important_only {
            // Advance only this in-flight poll past routine events.
            req.after = Some(page.next_seq);
        }
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                // Recheck both client and attempt authorization, and cover a
                // commit whose notification never arrived, on the blocking pool.
                Err(_) | Ok(Err(RecvError::Closed)) => {
                    return spawn(move || eng.events(&who, req)).await;
                }
                Ok(Err(RecvError::Lagged(_))) => break,
                Ok(Ok(c)) => {
                    if scope.is_empty()
                        || c.objective_id.is_empty()
                        || c.objective_id == scope
                        || tokio::time::Instant::now() >= deadline
                    {
                        break;
                    }
                }
            }
        }
    }
}
