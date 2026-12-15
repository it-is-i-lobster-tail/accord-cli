//! The state of one engine write transaction.
//!
//! Every mutation (a report, an attempt outcome, a budget failure) runs in
//! exactly one store write transaction. [`Wtx`] carries what the protocol,
//! the validation appliers, the persona manager and the workflow engine
//! share while it is open: the request ID that seeds deterministic IDs, the
//! actor, the reporting attempt (if any), the objective, and the refs and
//! jobs the receipt will list.

use std::collections::HashMap;

use accord_board::{Board, State};
use accord_core::record::{Objective, ObjectiveState};
use accord_core::timefmt::GO_ZERO;
use accord_core::{
    Actor, Assignment, Attempt, Config, Error, Event, EventType, Job, Kind, Record, Ref, Result,
    ids,
};
use accord_store::{ReadTx, WriteTx};
use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;

use crate::Inner;

/// The actor string of everything the engine authors itself.
pub(crate) const COORDINATOR: &str = "coordinator";

/// The reporting worker: its attempt, the attempt's job and the job's
/// assignment, re-validated inside the transaction.
#[derive(Debug, Clone)]
pub(crate) struct AgentCtx {
    pub(crate) assignment: Assignment,
    pub(crate) attempt: Attempt,
    pub(crate) job: Job,
}

/// Encodes `v` as JSON (record data, event payloads, job input).
pub(crate) fn to_value<T: Serialize + ?Sized>(v: &T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| Error::internal(format!("encode JSON: {e}")))
}

/// Builds a JSON object payload from `(key, value)` pairs.
#[macro_export]
#[doc(hidden)]
macro_rules! payload {
    ($($k:literal : $v:expr),* $(,)?) => {{
        let mut m = serde_json::Map::new();
        $( m.insert($k.to_owned(), $crate::wtx::to_value(&$v)?); )*
        serde_json::Value::Object(m)
    }};
}

/// One write transaction's shared state.
pub(crate) struct Wtx<'a, 't> {
    pub(crate) git: crate::effects::Git,
    pub(crate) eng: &'a Inner,
    pub(crate) tx: &'a mut WriteTx<'t>,
    pub(crate) req_id: String,
    pub(crate) actor: Actor,
    pub(crate) agent: Option<AgentCtx>,
    pub(crate) obj_id: String,
    derived: u64,
    pub(crate) refs: Vec<Ref>,
    ref_seen: HashMap<String, usize>,
    pub(crate) jobs: Vec<String>,
    /// Set by advance when a required assignment is impossible.
    pub(crate) blocked: String,
    /// Records created by the reporter's own changes (not derived ones).
    pub(crate) created: Vec<String>,
    /// Blocking findings the reporting attempt opened (this report or an
    /// earlier one): an approval in the same attempt is downgraded.
    pub(crate) opened_blocking: Vec<String>,
}

impl<'a, 't> Wtx<'a, 't> {
    pub(crate) fn new(
        eng: &'a Inner,
        tx: &'a mut WriteTx<'t>,
        req_id: impl Into<String>,
        actor: Actor,
    ) -> Self {
        Wtx {
            git: Default::default(),
            eng,
            tx,
            req_id: req_id.into(),
            actor,
            agent: None,
            obj_id: String::new(),
            derived: 0,
            refs: Vec::new(),
            ref_seen: HashMap::new(),
            jobs: Vec::new(),
            blocked: String::new(),
            created: Vec::new(),
            opened_blocking: Vec::new(),
        }
    }

    pub(crate) fn actor_string(&self) -> String {
        self.actor.to_string()
    }

    pub(crate) fn now(&self) -> OffsetDateTime {
        self.eng.clock.now()
    }

    /// The reporting assignment, if an agent reports.
    pub(crate) fn assignment(&self) -> Option<&Assignment> {
        self.agent.as_ref().map(|a| &a.assignment)
    }

    /// The candidate a reporting verify attempt is for (its job's subject).
    pub(crate) fn verify_subject(&self) -> Option<String> {
        self.agent
            .as_ref()
            .filter(|a| a.job.kind == accord_core::JobKind::Verify)
            .map(|a| a.job.subject_id.clone())
    }

    /// The deterministic ID of the `sub`-th record created by change `i`.
    pub(crate) fn change_id(&self, kind: Kind, i: usize, sub: usize) -> String {
        ids::change_id(kind, &self.req_id, i, sub)
    }

    /// The deterministic ID of the next engine-authored object.
    pub(crate) fn derived_id(&mut self, prefix: &str) -> String {
        self.derived += 1;
        ids::derived_id(prefix, &self.req_id, self.derived)
    }

    fn note_ref(&mut self, r: &Record) {
        if let Some(&i) = self.ref_seen.get(&r.id) {
            self.refs[i].rev = r.rev;
            return;
        }
        self.ref_seen.insert(r.id.clone(), self.refs.len());
        self.refs.push(r.to_ref());
    }

    pub(crate) fn note_job(&mut self, id: &str) {
        if !self.jobs.iter().any(|j| j == id) {
            self.jobs.push(id.to_owned());
        }
    }

    /// Inserts a record of the current objective.
    pub(crate) fn create<T: Serialize>(
        &mut self,
        id: &str,
        kind: Kind,
        key: &str,
        state: &str,
        data: &T,
        actor: &str,
    ) -> Result<Record> {
        let objective_id = if kind == Kind::Objective {
            id.to_owned()
        } else {
            self.obj_id.clone()
        };
        let rec = Record {
            id: id.to_owned(),
            kind,
            objective_id,
            key: key.to_owned(),
            rev: 0,
            state: state.to_owned(),
            data: to_value(data)?,
            created_at: GO_ZERO,
            updated_at: GO_ZERO,
            updated_by: String::new(),
        };
        let (r, _) = self.tx.create_record(rec, actor, &self.req_id)?;
        self.note_ref(&r);
        if self.agent.is_some() && actor == self.actor_string() {
            self.created.push(r.id.clone());
        }
        Ok(r)
    }

    /// Writes a new revision with a new state (data unchanged).
    pub(crate) fn set_state(&mut self, id: &str, state: &str, actor: &str) -> Result<Record> {
        let (r, _) = self
            .tx
            .update_record(id, None, state, None, actor, &self.req_id)?;
        self.note_ref(&r);
        Ok(r)
    }

    /// Writes a new revision with new data; an empty `state` keeps it.
    pub(crate) fn update<T: Serialize>(
        &mut self,
        id: &str,
        state: &str,
        data: &T,
        actor: &str,
    ) -> Result<Record> {
        let v = to_value(data)?;
        let (r, _) = self
            .tx
            .update_record(id, None, state, Some(&v), actor, &self.req_id)?;
        self.note_ref(&r);
        Ok(r)
    }

    /// Appends an application event for the current objective.
    pub(crate) fn event(
        &mut self,
        typ: EventType,
        record_id: &str,
        rev: i64,
        actor: &str,
        payload: Option<Value>,
    ) -> Result<()> {
        self.tx.append_event(&Event {
            seq: 0,
            objective_id: self.obj_id.clone(),
            event_type: typ.as_str().to_owned(),
            record_id: record_id.to_owned(),
            record_rev: rev,
            actor: actor.to_owned(),
            request_id: self.req_id.clone(),
            payload,
            at: GO_ZERO,
        })?;
        Ok(())
    }

    /// The read half of the transaction.
    pub(crate) fn rtx(&self) -> &ReadTx<'t> {
        self.tx
    }

    /// The current objective's board, from inside the transaction.
    pub(crate) fn board(&self) -> Result<Board> {
        load_board(self.rtx(), self.eng, &self.obj_id, false)
    }

    /// The objective record and its data.
    pub(crate) fn objective(&self) -> Result<(Record, Objective)> {
        let r = self.tx.get_record(&self.obj_id)?;
        let od = r.decode::<Objective>()?;
        Ok((r, od))
    }

    /// The service config with the objective's overrides.
    pub(crate) fn config(&self) -> Result<Config> {
        let (_, od) = self.objective()?;
        Ok(self.eng.cfg.resolve(od.overrides.as_ref()))
    }

    /// Writes the objective if its state or data changes, emitting
    /// `objective.phase` / `objective.status` on change only. `None` keeps
    /// the state.
    pub(crate) fn set_objective(
        &mut self,
        state: Option<ObjectiveState>,
        actor: &str,
        mutate: impl FnOnce(&mut Objective),
    ) -> Result<()> {
        let (cur, mut od) = self.objective()?;
        let old = od.clone();
        mutate(&mut od);
        let cur_state = cur.state.clone();
        let state = state.map_or(cur_state.clone(), |s| s.as_str().to_owned());
        if state == cur_state && od == old {
            return Ok(());
        }
        let obj = self.obj_id.clone();
        let r = self.update(&obj, &state, &od, actor)?;
        if old.phase != od.phase {
            let p = crate::payload! {"from": old.phase, "to": od.phase};
            self.event(EventType::PhaseChanged, &obj, r.rev, actor, Some(p))?;
        }
        if cur_state != state || old.status_reason != od.status_reason {
            let p = crate::payload! {"from": cur_state, "to": state, "reason": od.status_reason};
            self.event(EventType::StatusChanged, &obj, r.rev, actor, Some(p))?;
        }
        Ok(())
    }
}

/// Builds the board of `objective_id` from `tx`.
pub(crate) fn load_board(
    tx: &ReadTx<'_>,
    eng: &Inner,
    objective_id: &str,
    with_attempts: bool,
) -> Result<Board> {
    let obj = tx.get_record(objective_id)?;
    if obj.kind != Kind::Objective {
        return Err(Error::not_found(format!(
            "objective {objective_id} not found"
        )));
    }
    let records = tx.list_records(objective_id, &[])?;
    let assignments = tx.list_assignments(objective_id)?;
    let jobs = tx.list_jobs(objective_id)?;
    let mut attempts = Vec::new();
    if with_attempts {
        for j in &jobs {
            attempts.extend(tx.list_attempts_by_job(&j.id)?);
        }
    }
    let cursor = tx.max_seq()?;
    let od = obj.decode::<Objective>()?;
    let cfg = eng.cfg.resolve(od.overrides.as_ref());
    let families = crate::persona::assignment_families(tx, &cfg, objective_id, &assignments)?;
    let limits = cfg.limits;
    let plan = crate::plan::objective_plan(&od, &eng.legacy_plan)?;
    Board::load(State {
        objective: obj,
        records,
        assignments,
        jobs,
        attempts,
        cursor,
        verification_env: cfg
            .verification_envs
            .get(accord_core::config::verification_env_name(
                od.overrides.as_ref(),
            ))
            .cloned()
            .unwrap_or_default(),
        limits,
        plan,
    })
    .map(|b| b.with_assignment_families(families))
}
