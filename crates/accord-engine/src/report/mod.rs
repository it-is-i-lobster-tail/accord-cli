//! The check-in protocol: one report is one write
//! transaction.
//!
//! 1. **Authenticate** — the identity is re-validated inside the
//!    transaction (an attempt must still be running, its job running and its
//!    assignment active); an agent may only report on its own objective and
//!    use its assignment ID as consumer.
//! 2. **Idempotency** — the request ID's receipt, if stored, is replayed
//!    when the canonical content hash matches (`request_id_reuse`
//!    otherwise). A replay applies only the cursor ack and dispatches
//!    nothing. An attempt that sends no request ID gets
//!    `att:<attempt_id>:<hash16(canonical changes)>`, so a resent report is
//!    a replay; the user must send one.
//! 3. **Permissions** — every change's op against the persona matrix and
//!    the attempt's job kind, before anything else.
//! 4. **Expected revisions** — all checked before anything is applied; one
//!    conflict lists every stale record.
//! 5. **Apply** each change: validation, gate rules, writes (IDs from
//!    [`accord_core::ids::change_id`]). `verify.complete` is checked after
//!    all changes of the report are applied.
//! 6. **Derive and advance** to a fixpoint, then `report.accepted`, the
//!    receipt and the cursor ack.
//!
//! Any error rolls back everything. An attempt may send several reports;
//! the first accepted one containing a terminal op of its job kind is
//! recorded as the attempt's terminal report
//! ([`crate::Engine::attempt_terminal`]). After it, the attempt is done:
//! any further report of the attempt that is not an exact replay of an
//! earlier one is refused with `gate` ("this job is already complete;
//! stop"), whatever its ops. Until it, advance defers the attempt's partial
//! results (see [`crate::workflow`]).
//!
//! The per-attempt bookkeeping (requests, records created, blocking
//! findings opened, terminal request) is kept in the store's meta table
//! under `engine.attempt.<attempt_id>`, written in the report's
//! transaction.

pub(crate) mod ops;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use accord_core::error::ConflictDetail;
use accord_core::ops::terminal_ops;
use accord_core::record::Objective;
use accord_core::{Change, Error, EventType, Identity, Op, Receipt, ReportRequest, Result, ids};
use accord_store::{ReadTx, WriteTx};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::events::committed;
use crate::wtx::{AgentCtx, Wtx};
use crate::{Inner, permission, validation};

/// What the engine remembers about one attempt's reports.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AttemptLog {
    /// Request IDs of the attempt's accepted reports, in order.
    #[serde(default)]
    pub requests: Vec<String>,
    /// Records the attempt's own changes created.
    #[serde(default)]
    pub records: Vec<String>,
    /// Titles of blocking findings the attempt opened.
    #[serde(default)]
    pub blocking: Vec<String>,
    /// The first accepted report containing a terminal op of the job kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<String>,
    /// The report that parked the attempt (`job.park`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<String>,
    /// What the agent had done when it parked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub done_so_far: String,
}

fn log_key(attempt_id: &str) -> String {
    format!("engine.attempt.{attempt_id}")
}

/// The attempt's log (empty if it never reported).
pub fn attempt_log(tx: &ReadTx<'_>, attempt_id: &str) -> Result<AttemptLog> {
    match tx.get_meta(&log_key(attempt_id))? {
        None => Ok(AttemptLog::default()),
        Some(s) => serde_json::from_str(&s)
            .map_err(|e| Error::internal(format!("corrupt attempt log {attempt_id}: {e}"))),
    }
}

pub(crate) fn put_attempt_log(
    tx: &mut WriteTx<'_>,
    attempt_id: &str,
    log: &AttemptLog,
) -> Result<()> {
    let s = serde_json::to_string(log)
        .map_err(|e| Error::internal(format!("encode attempt log: {e}")))?;
    tx.set_meta(&log_key(attempt_id), &s)?;
    Ok(())
}

// ---------------------------------------------------------------- canonical JSON

/// Writes `s` as a JSON string the way Go's `encoding/json` does (HTML
/// characters and U+2028/U+2029 escaped).
fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Canonical JSON: object keys sorted, no insignificant whitespace.
fn write_canon(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_str(out, s),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canon(out, x);
            }
            out.push(']');
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(out, k);
                out.push(':');
                if let Some(x) = m.get(k) {
                    write_canon(out, x);
                }
            }
            out.push('}');
        }
    }
}

/// The canonical encoding of a change list (Go field order `op`, `id`,
/// `expected_rev`, `data`; absent data is `null`).
fn canon_changes(out: &mut String, changes: &[Change]) {
    out.push('[');
    for (i, ch) in changes.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"op\":");
        write_str(out, ch.op.as_str());
        out.push_str(",\"id\":");
        write_str(out, &ch.id);
        out.push_str(",\"expected_rev\":");
        match ch.expected_rev {
            Some(r) => out.push_str(&r.to_string()),
            None => out.push_str("null"),
        }
        out.push_str(",\"data\":");
        write_canon(out, ch.data.as_ref().unwrap_or(&Value::Null));
        out.push('}');
    }
    out.push(']');
}

/// sha256 over canonical JSON of `{actor, changes, expected, note,
/// objective_id}` (keys sorted; empty `expected` is `null`). Ack fields are
/// excluded.
pub fn content_hash(actor: &str, req: &ReportRequest) -> String {
    let mut s = String::from("{\"actor\":");
    write_str(&mut s, actor);
    s.push_str(",\"changes\":");
    canon_changes(&mut s, &req.changes);
    s.push_str(",\"expected\":");
    if req.expected.is_empty() {
        s.push_str("null");
    } else {
        s.push('{');
        for (i, (k, v)) in req.expected.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            write_str(&mut s, k);
            let _ = write!(s, ":{v}");
        }
        s.push('}');
    }
    s.push_str(",\"note\":");
    write_str(&mut s, &req.note);
    s.push_str(",\"objective_id\":");
    write_str(&mut s, &req.objective_id);
    s.push('}');
    ids::sha256_hex(s)
}

/// The request ID derived for an attempt report sent without one:
/// `att:<attempt_id>:<hash16(canonical changes)>`.
pub fn derived_request_id(attempt_id: &str, changes: &[Change]) -> String {
    let mut s = String::new();
    canon_changes(&mut s, changes);
    format!("att:{attempt_id}:{}", ids::hash16(s))
}

// ---------------------------------------------------------------- protocol

pub(crate) fn with_change_index(mut e: Error, i: usize, op: Op) -> Error {
    e.message = format!("change {i} ({op}): {}", e.message);
    e
}

/// Ops whose `expected_rev` is ignored: user controls that race with the
/// engine's own phase/status updates and must never conflict.
fn advisory_expected(op: Op) -> bool {
    matches!(
        op,
        Op::ObjectivePause | Op::ObjectiveResume | Op::ObjectiveCancel | Op::JobRetry
    )
}

pub(crate) fn report(
    inner: &Inner,
    who: &Identity,
    mut req: ReportRequest,
    attempt_owner: &str,
) -> Result<Receipt> {
    permission::check_write(who)?;
    if req.request_id.is_empty() {
        match who {
            Identity::User | Identity::Client { .. } => {
                return Err(Error::invalid("request_id is required"));
            }
            Identity::Attempt { attempt_id, .. } => {
                req.request_id = derived_request_id(attempt_id, &req.changes);
            }
        }
    }
    let actor = who.actor();
    let actor_s = actor.to_string();
    let receipt_actor = who.receipt_actor();
    let hash = content_hash(&receipt_actor, &req);
    let action = crate::effects::Action::Report(who.clone(), req.clone());
    inner.write_with_git(&req.objective_id,&action,|tx,git| {
        // 1. Authenticate.
        let agent = permission::resolve(tx, who, attempt_owner)?;
        if let Some(a) = &agent {
            if req.objective_id != a.assignment.objective_id {
                return Err(Error::forbidden(format!(
                    "assignment {} belongs to objective {}",
                    a.assignment.id, a.assignment.objective_id
                )));
            }
            if !req.consumer.is_empty() && req.consumer != a.assignment.id {
                return Err(Error::forbidden(
                    "an agent may only use the consumer named by its assignment ID",
                ));
            }
        }
        // 2. Idempotency.
        if let Some(stored) = tx.get_receipt(&req.request_id)? {
            if stored.content_hash != hash {
                return Err(Error::request_id_reuse(format!(
                    "request_id {} was already used for different content",
                    req.request_id
                )));
            }
            let mut r: Receipt = serde_json::from_str(&stored.receipt)
                .map_err(|e| Error::internal(format!("decode receipt: {e}")))?;
            r.replayed = true;
            let obj = r.objective_id.clone();
            let cur = ack(tx, agent.as_ref(), &req, &obj)?;
            if cur >= 0 {
                r.cursor = cur;
            }
            return Ok((r, None));
        }
        // One terminal result per attempt: once the attempt's terminal
        // report was accepted, anything but an exact replay is refused.
        let mut log = match &agent {
            Some(a) => Some(attempt_log(tx, &a.attempt.id)?),
            None => None,
        };
        if let (Some(a), Some(l)) = (&agent, &log)
            && let Some(t) = &l.terminal
        {
            return Err(Error::gate(format!(
                "this job is already complete; stop (attempt {} delivered its result in report {t}; only an exact replay of an earlier call is accepted)",
                a.attempt.id
            )));
        }
        if let (Some(a), Some(l)) = (&agent, &log)
            && let Some(p) = &l.parked
        {
            return Err(Error::gate(format!(
                "this attempt is parked (report {p}); stop — the job resumes in this session when the answers arrive (attempt {})",
                a.attempt.id
            )));
        }
        let start = tx.max_seq()?;
        // 3. The persona matrix and job kind do not depend on board state:
        // a forbidden op is forbidden whatever its payload.
        let kind = agent.as_ref().map(|a| a.job.kind);
        for (i, ch) in req.changes.iter().enumerate() {
            permission::check_op(actor.persona, kind, ch.op)
                .map_err(|e| with_change_index(e, i, ch.op))?;
        }
        let mut w = Wtx::new(inner, tx, req.request_id.clone(), actor.clone());
        w.git=git;
        w.agent = agent.clone();
        resolve_objective(&mut w, &req)?;
        let mut blocking_here = Vec::new();
        if req.changes.len() == 1 && req.changes[0].op == Op::ObjectiveCreate {
            ops::apply(&mut w, 0, &req.changes[0])?;
        } else {
            // 4. Expected revisions, all checked before anything is applied.
            check_expected(&w, &req)?;
            gate_objective_state(&w)?;
            if w.agent.is_some() {
                w.authorize_repository()?;
            }
            // An approve in an attempt that opened a blocking finding (here
            // or in an earlier report) is downgraded.
            if let Some(l) = &log {
                w.opened_blocking.clone_from(&l.blocking);
            }
            for ch in &req.changes {
                if let Some(t) = validation::is_blocking_finding(ch) {
                    blocking_here.push(t.clone());
                    w.opened_blocking.push(t);
                }
            }
            // 5. Apply each change.
            let mut verify_at = None;
            for (i, ch) in req.changes.iter().enumerate() {
                ops::apply(&mut w, i, ch).map_err(|e| with_change_index(e, i, ch.op))?;
                if ch.op == Op::VerifyComplete {
                    verify_at = Some(i);
                }
            }
            // A result may not be submitted while a request that blocks
            // it is open (the agent parks instead).
            if let Some(a) = &agent {
                let b = w.board()?;
                crate::tickets::submit_gate(&b, &a.job, &req.changes)?;
                if req.changes.iter().any(|c| c.op == Op::JobPark)
                    && crate::tickets::submits_result(a.job.kind, &req.changes)
                {
                    return Err(Error::invalid(
                        "job.park and a result cannot be in the same report",
                    ));
                }
            }
            if let Some(i) = verify_at {
                let b = w.board()?;
                let mut created = log.as_ref().map(|l| l.records.clone()).unwrap_or_default();
                created.extend(w.created.iter().cloned());
                let asg = w.assignment().cloned();
                let verifies = w.verify_subject();
                let who = validation::Caller {
                    persona: actor.persona,
                    assignment: asg.as_ref(),
                    verifies: verifies.as_deref(),
                };
                validation::verify_complete(&b, who, &created)
                    .map_err(|e| with_change_index(e, i, Op::VerifyComplete))?;
                let candidate = verifies.as_deref().and_then(|id| b.candidate_by_id(id))
                    .ok_or_else(|| Error::gate("missing verification candidate"))?;
                let phase = b.plan_phase(accord_plan::PhaseKind::Verify)
                    .ok_or_else(|| Error::gate("missing verification phase"))?;
                let key = b.verification_key(candidate).ok_or_else(|| Error::gate("missing verification inputs"))?;
                let completion: accord_core::ops::VerifyComplete = req.changes[i].decode()?;
                let result = b.verification_snapshot(candidate, completion.summary);
                w.store_published(&phase.id, |published| {
                    published.service.insert(candidate.rec.id.clone(),
                        serde_json::json!({"inputs": key, "request": req.request_id, "result": result}));
                })?;
            }
        }
        // The attempt log is written before advance runs: advance defers
        // the partial results of an attempt that has not delivered its
        // terminal report yet, and acts on them once it has.
        if let (Some(a), Some(l)) = (&agent, log.as_mut()) {
            let now = attempt_log(w.rtx(), &a.attempt.id)?;
            l.parked = now.parked;
            l.done_so_far = now.done_so_far;
            l.requests.push(req.request_id.clone());
            l.records.extend(w.created.iter().cloned());
            l.blocking.extend(blocking_here);
            let terminal = terminal_ops(a.job.kind);
            if req.changes.iter().any(|c| terminal.contains(&c.op)) {
                l.terminal = Some(req.request_id.clone());
            }
            put_attempt_log(w.tx, &a.attempt.id, l)?;
        }
        // 6. Derive and advance.
        w.settle()?;
        let p = crate::payload! {
            "changes": req.changes.len(),
            "note": req.note,
            "records": w.refs.len(),
            "jobs": w.jobs.len(),
        };
        w.event(EventType::ReportAccepted, "", 0, &actor_s, Some(p))?;
        let last = w.tx.max_seq()?;
        let mut r = Receipt {
            request_id: req.request_id.clone(),
            objective_id: w.obj_id.clone(),
            accepted: true,
            replayed: false,
            first_seq: start + 1,
            last_seq: last,
            records: w.refs.clone(),
            jobs: w.jobs.clone(),
            cursor: 0,
        };
        let obj = w.obj_id.clone();
        drop(w);
        let cur = ack(tx, agent.as_ref(), &req, &obj)?;
        if cur >= 0 {
            r.cursor = cur;
        }
        let json = serde_json::to_string(&r)
            .map_err(|e| Error::internal(format!("encode receipt: {e}")))?;
        tx.put_receipt(&req.request_id, &receipt_actor, &hash, &json)?;
        let c = committed(tx, start, &obj)?;
        Ok((r, c))
    })
}

/// Validates the request's objective and sets `w.obj_id`.
fn resolve_objective(w: &mut Wtx<'_, '_>, req: &ReportRequest) -> Result<()> {
    let creates = req
        .changes
        .iter()
        .filter(|c| c.op == Op::ObjectiveCreate)
        .count();
    if creates > 0 {
        if creates != 1 || req.changes.len() != 1 {
            return Err(Error::invalid(
                "objective.create must be the only change in its report",
            ));
        }
        if !req.objective_id.is_empty() {
            return Err(Error::invalid(
                "objective.create must not name an objective_id",
            ));
        }
        if !req.expected.is_empty() {
            return Err(Error::invalid(
                "objective.create takes no expected revisions",
            ));
        }
        return Ok(());
    }
    if req.objective_id.is_empty() {
        return Err(Error::invalid("objective_id is required"));
    }
    let r = w.tx.get_record(&req.objective_id)?;
    if r.kind != accord_core::Kind::Objective {
        return Err(Error::not_found(format!(
            "objective {} not found",
            req.objective_id
        )));
    }
    w.obj_id = r.id;
    Ok(())
}

/// Verifies `expected` and every change's `expected_rev` against the records
/// as they are before the report; mismatches yield one conflict listing
/// every stale record.
fn check_expected(w: &Wtx<'_, '_>, req: &ReportRequest) -> Result<()> {
    let mut want: BTreeMap<String, i64> = BTreeMap::new();
    let mut add = |id: &str, rev: i64| -> Result<()> {
        if let Some(&prev) = want.get(id)
            && prev != rev
        {
            return Err(Error::invalid(format!(
                "record {id} is expected at two different revisions ({prev}, {rev})"
            )));
        }
        want.insert(id.to_owned(), rev);
        Ok(())
    };
    for (id, rev) in &req.expected {
        add(id, *rev)?;
    }
    for (i, ch) in req.changes.iter().enumerate() {
        let Some(rev) = ch.expected_rev else { continue };
        if advisory_expected(ch.op) {
            continue;
        }
        if ch.id.is_empty() {
            return Err(Error::invalid(format!(
                "change {i}: expected_rev requires an id"
            )));
        }
        add(&ch.id, rev)?;
    }
    let mut stale = BTreeMap::new();
    for (id, rev) in &want {
        let r = w.tx.get_record(id)?;
        if r.objective_id != w.obj_id {
            return Err(Error::forbidden(format!(
                "record {id} belongs to another objective"
            )));
        }
        if r.rev != *rev {
            stale.insert(
                id.clone(),
                ConflictDetail {
                    expected: *rev,
                    actual: r.rev,
                },
            );
        }
    }
    if !stale.is_empty() {
        return Err(Error::conflict_revisions(
            "stale expected revision(s); re-read and resubmit with a new request ID",
            &stale,
        ));
    }
    Ok(())
}

/// Changes to a cancelled objective are refused (anyone); to a failed one,
/// agent changes are.
fn gate_objective_state(w: &Wtx<'_, '_>) -> Result<()> {
    let r = w.tx.get_record(&w.obj_id)?;
    let state = r.state_as::<Objective>()?;
    validation::objective_open(&w.obj_id, state, w.agent.is_some())
}

/// Applies the reporter's cursor ack. Returns the cursor position, or -1
/// when the reporter has no consumer.
fn ack(
    tx: &mut WriteTx<'_>,
    agent: Option<&AgentCtx>,
    req: &ReportRequest,
    objective_id: &str,
) -> Result<i64> {
    let (consumer, scope) = if let Some(a) = agent {
        (a.assignment.id.clone(), a.assignment.objective_id.clone())
    } else if !req.consumer.is_empty() {
        // The user's cursor keeps the scope it was created with; a cursor
        // first created by a report ack is unscoped (all objectives).
        let scope = tx
            .get_cursor(&req.consumer)?
            .map(|c| c.objective_id)
            .unwrap_or_default();
        (req.consumer.clone(), scope)
    } else {
        (String::new(), objective_id.to_owned())
    };
    if consumer.is_empty() {
        return Ok(-1);
    }
    if req.last_processed_seq <= 0 {
        return Ok(tx.get_cursor(&consumer)?.map_or(-1, |c| c.last_seq));
    }
    Ok(tx.advance_cursor(&consumer, &scope, req.last_processed_seq)?)
}
