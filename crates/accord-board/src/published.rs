//! Published data: what each phase of the objective's plan has published —
//! the fields the service fills itself (`accord_plan::builtin_outputs`),
//! the declared outputs its author submitted with the accepted result, and
//! fields supplied later on interface requests — and what a job receives
//! of it as its `inputs`.
//!
//! Shapes (decisions recorded in docs/ARCHITECTURE.md, "Published data"):
//!
//! * a phase-scoped phase publishes one object: built-in fields, declared
//!   fields, supplied fields;
//! * a task-scoped phase (implement, custom `changes`) publishes
//!   `{"tasks": {<task id>: {built-in + declared}}, …supplied}` over its
//!   approved tasks;
//! * verify publishes `{"criteria": {<criterion id>: {result, command,
//!   exit_code}}, …declared, …supplied}` over the current candidate's
//!   current evidence, with null for an unknown command or exit code;
//! * `<phase>.<field>` is that top-level field, or, for a per-task /
//!   per-criterion field, `{<id>: value}`.
//!
//! Nothing is published before the phase's result is accepted; missing
//! optional values are omitted.

use accord_core::record::{Escalation, QuestionState};
use accord_plan::{
    Handoff, HumanFacts, OutputScope, PhaseKind, ResolvedPhase, ResolvedPlan, human_required,
};
use serde_json::{Map, Value, json};

use crate::board::{Board, Published, Task};
use crate::interface::{InterfaceAsk, OPT_ANSWER};

/// Key of the per-task objects in a task-scoped phase's published data.
pub const TASKS_KEY: &str = "tasks";
/// Key of the per-criterion objects in verify's published data.
pub const CRITERIA_KEY: &str = "criteria";

/// What a job receives: the JSON object of typed inputs and one-line notes
/// about inputs that are not there.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Inputs {
    /// `{<phase id>: {...}}`: everything (or the named fields) each source
    /// phase published.
    pub value: Value,
    /// One line per omitted input (a phase skipped for this objective).
    pub notes: Vec<String>,
}

impl Inputs {
    /// Paths in this job's inputs for a field requested by its worker.
    pub fn request_paths(&self, plan: &ResolvedPlan, request: &InterfaceAsk) -> Vec<String> {
        let Some((phase, name)) = request.field_target() else {
            return Vec::new();
        };
        plan.phase_by_id(phase)
            .map(|p| self.field_paths(p, name))
            .unwrap_or_default()
    }

    /// Concrete check-in paths to a published field, including one path per
    /// task or criterion when the worker receives a whole scoped phase.
    pub fn field_paths(&self, source: &ResolvedPhase, name: &str) -> Vec<String> {
        let phase = &self.value[&source.id];
        if phase.get(name).is_some() {
            return vec![format!("inputs.{}.{name}", source.id)];
        }
        let builtin = source.builtin_outputs();
        let scope = if builtin.fields.contains_key(name) {
            builtin.scope
        } else {
            source.outputs.scope
        };
        let group = match scope {
            OutputScope::Task => TASKS_KEY,
            OutputScope::Criterion => CRITERIA_KEY,
            OutputScope::Phase => return Vec::new(),
        };
        phase[group]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, fields)| fields.get(name).is_some())
            .map(|(id, _)| format!("inputs.{}.{group}.{id}.{name}", source.id))
            .collect()
    }
}

fn obj() -> Map<String, Value> {
    Map::new()
}

fn merge(into: &mut Map<String, Value>, from: Option<&Value>) {
    if let Some(Value::Object(m)) = from {
        for (k, v) in m {
            into.insert(k.clone(), v.clone());
        }
    }
}

/// The worktree name of a task (the last component of its worktree path,
/// else `task-<id>`).
fn worktree_name(t: &Task) -> String {
    let w = t.data.worktree.trim_end_matches(['/', '\\']);
    w.rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("task-{}", t.rec.id), str::to_owned)
}

impl Board {
    /// The published record of phase `phase_id`, if any.
    pub fn published_for(&self, phase_id: &str) -> Option<&Published> {
        self.published.iter().find(|p| p.rec.key == phase_id)
    }

    /// The tasks a task-scoped phase owns.
    fn scoped_tasks(&self, phase: &ResolvedPhase) -> Vec<&Task> {
        if phase.kind.builtin() == Some(PhaseKind::Implement) {
            self.work_tasks()
        } else {
            self.phase_tasks(&phase.id)
        }
    }

    /// The submission subject of a phase-scoped phase's accepted result (a
    /// record id), if it has one.
    fn accepted_subject(&self, phase: &ResolvedPhase) -> Option<String> {
        if !self.phase_result_done(phase) {
            return None;
        }
        match phase.kind.builtin() {
            Some(PhaseKind::Research) => self.brief().map(|b| b.rec.id.clone()),
            Some(PhaseKind::Design) => self.approved_baseline().map(|b| b.rec.id.clone()),
            Some(PhaseKind::Breakdown) => self.approved_plan().map(|p| p.rec.id.clone()),
            Some(PhaseKind::Integrate | PhaseKind::Verify) => {
                self.current_candidate().map(|c| c.rec.id.clone())
            }
            Some(PhaseKind::Implement) => None,
            None => self.output_for_phase(&phase.id).map(|o| o.rec.id.clone()),
        }
    }

    /// The declared outputs `phase`'s author submitted with its accepted
    /// result: one object (phase scope; `{}` when none), or an array of
    /// objects, one per approved task (task scope). `Null` while the phase
    /// has no accepted result.
    pub fn declared_outputs(&self, phase: &ResolvedPhase) -> Value {
        let p = self.published_for(&phase.id);
        if phase.outputs.scope == OutputScope::Task {
            let tasks: Vec<Value> = self
                .scoped_tasks(phase)
                .into_iter()
                .filter(|t| self.task_approved(t))
                .map(|t| {
                    p.and_then(|p| p.data.submitted.get(&t.rec.id))
                        .cloned()
                        .unwrap_or_else(|| json!({}))
                })
                .collect();
            if tasks.is_empty() {
                return Value::Null;
            }
            return Value::Array(tasks);
        }
        let Some(subject) = self.accepted_subject(phase) else {
            return Value::Null;
        };
        if phase.is_document() {
            return self
                .output_for_phase(&phase.id)
                .and_then(|o| o.data.custom_data())
                .unwrap_or_else(|| json!({}));
        }
        p.and_then(|p| p.data.submitted.get(&subject))
            .cloned()
            .unwrap_or_else(|| json!({}))
    }

    /// Everything `phase` has published (built-in, declared and supplied
    /// fields), as JSON; `{}` before anything is published.
    pub fn phase_published(&self, phase: &ResolvedPhase) -> Value {
        let mut out = obj();
        let p = self.published_for(&phase.id);
        let declared = self.declared_outputs(phase);
        let done = self.phase_result_done(phase);
        match phase.kind.builtin() {
            Some(PhaseKind::Research) if done => {
                if let Some(b) = self.brief() {
                    out.insert(
                        "brief".into(),
                        json!({"summary": b.data.summary, "body": b.data.body}),
                    );
                }
            }
            Some(PhaseKind::Design) if done => {
                if let Some(bl) = self.approved_baseline() {
                    let keys: Vec<String> = bl
                        .data
                        .sections
                        .iter()
                        .filter_map(|r| self.section_by_id(&r.id).map(|s| s.rec.key.clone()))
                        .collect();
                    out.insert(
                        "baseline".into(),
                        json!({"round": bl.data.round, "sections": keys}),
                    );
                }
            }
            Some(PhaseKind::Breakdown) if done => {
                if let Some(pl) = self.approved_plan() {
                    let tasks: Vec<Value> = pl
                        .data
                        .tasks
                        .iter()
                        .filter_map(|r| self.task_by_id(&r.id))
                        .map(|t| {
                            json!({
                                "id": t.rec.id,
                                "title": t.data.title,
                                "criteria": t.data.criteria,
                                "deps": t.data.deps,
                            })
                        })
                        .collect();
                    out.insert("tasks".into(), Value::Array(tasks));
                }
            }
            Some(PhaseKind::Integrate) if done => {
                if let Some(c) = self.current_candidate() {
                    out.insert("branch".into(), json!(c.data.branch));
                    out.insert("head".into(), json!(c.data.commit));
                    let merged: Vec<&str> =
                        c.data.tasks.iter().map(|t| t.commit.as_str()).collect();
                    out.insert("merged".into(), json!(merged));
                }
                merge(&mut out, Some(&declared));
            }
            Some(PhaseKind::Verify) if done => {
                let mut crits = obj();
                if let Some(c) = self.current_candidate() {
                    for cr in self.active_criteria() {
                        let ev = self
                            .evidence_for(&cr.rec.id)
                            .into_iter()
                            .rev()
                            .find(|e| self.evidence_current_for(e, c));
                        if let Some(e) = ev {
                            crits.insert(
                                cr.rec.id.clone(),
                                json!({
                                    "result": e.data.result,
                                    "command": e.data.command,
                                    "exit_code": e.data.exit_code,
                                }),
                            );
                        }
                    }
                }
                out.insert(CRITERIA_KEY.into(), Value::Object(crits));
            }
            _ => {}
        }
        if phase.outputs.scope == OutputScope::Task {
            let mut tasks = obj();
            for t in self
                .scoped_tasks(phase)
                .into_iter()
                .filter(|t| self.task_approved(t))
            {
                let mut m = obj();
                m.insert("branch".into(), json!(t.data.branch));
                m.insert("worktree".into(), json!(worktree_name(t)));
                m.insert("base".into(), json!(t.data.base_commit));
                m.insert("head".into(), json!(t.data.candidate_commit));
                let files = p
                    .and_then(|p| p.data.service.get(&t.rec.id))
                    .and_then(|s| s.get("files"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                m.insert("files".into(), files);
                merge(&mut m, p.and_then(|p| p.data.submitted.get(&t.rec.id)));
                tasks.insert(t.rec.id.clone(), Value::Object(m));
            }
            if !tasks.is_empty() {
                out.insert(TASKS_KEY.into(), Value::Object(tasks));
            }
        } else if phase.kind.builtin() != Some(PhaseKind::Integrate) {
            merge(&mut out, Some(&declared));
        }
        if let Some(p) = p
            && done
            && !p.data.supplied_revision.is_empty()
            && p.data.supplied_revision == self.supply_revision(phase)
        {
            for (k, v) in &p.data.supplied {
                let nested = [TASKS_KEY, CRITERIA_KEY].iter().any(|key| {
                    out.get(*key)
                        .and_then(Value::as_object)
                        .is_some_and(|items| items.values().any(|item| item.get(k).is_some()))
                });
                if !nested
                    && matches!(
                        phase.published_field(k),
                        Some((_, accord_plan::FieldSource::Agent))
                    )
                {
                    out.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        if phase.is_document()
            && done
            && let Some(o) = self.output_for_phase(&phase.id)
        {
            out.insert("title".into(), json!(o.data.title));
            out.insert("summary".into(), json!(o.data.summary));
            out.insert("body".into(), json!(o.data.body));
        }
        Value::Object(out)
    }

    /// Version-one verification handoff, captured when the job is queued.
    /// Criterion bodies remain in check-in records, addressed by id and revision.
    pub fn verification_handoff(
        &self,
        phase: &ResolvedPhase,
        candidate: &crate::Candidate,
        revision: &str,
    ) -> Value {
        let criteria: Vec<_> = self
            .active_criteria()
            .into_iter()
            .map(|criterion| {
                json!({
                    "source": criterion.rec.to_ref(),
                    "fields": {"required": criterion.data.required, "check": criterion.data.check},
                    "body_field": "text"
                })
            })
            .collect();
        json!({
            "version": 1,
            "phase": phase.id,
            "revision": revision,
            "candidate": {
                "source": candidate.rec.to_ref(),
                "fields": {"commit": candidate.data.commit}
            },
            "criteria": criteria,
            "environment_key": self.verification_env_key()
        })
    }

    /// Identity of the accepted result against which a field can be supplied.
    pub fn supply_revision(&self, phase: &ResolvedPhase) -> Vec<String> {
        if phase.outputs.scope == OutputScope::Task {
            return self
                .scoped_tasks(phase)
                .into_iter()
                .filter(|task| self.task_approved(task))
                .map(|task| {
                    format!(
                        "{}:{}@{}:{}",
                        phase.id, task.rec.id, task.rec.rev, task.data.candidate_commit
                    )
                })
                .collect();
        }
        self.approval_subjects(phase)
    }

    /// Whether a missing author-owned field may supplement this accepted result.
    pub fn can_supply(&self, phase: &ResolvedPhase, name: &str) -> bool {
        self.phase_result_done(phase)
            && matches!(
                phase.published_field(name),
                Some((_, accord_plan::FieldSource::Agent))
            )
            && self.published_field(phase, name).is_none()
    }

    /// One field `phase` published: the top-level value, or `{<id>: value}`
    /// for a per-task / per-criterion field. `None` when not published.
    pub fn published_field(&self, phase: &ResolvedPhase, field: &str) -> Option<Value> {
        let all = self.phase_published(phase);
        if let Some(v) = all.get(field) {
            return Some(v.clone());
        }
        for key in [TASKS_KEY, CRITERIA_KEY] {
            if let Some(Value::Object(per)) = all.get(key) {
                let m: Map<String, Value> = per
                    .iter()
                    .filter_map(|(id, o)| o.get(field).map(|v| (id.clone(), v.clone())))
                    .collect();
                if !m.is_empty() {
                    return Some(Value::Object(m));
                }
            }
        }
        None
    }

    /// The rounds `phase`'s check (or correction loop) needed for its
    /// accepted result.
    pub fn phase_rounds(&self, phase: &ResolvedPhase) -> u32 {
        let n: i64 = match phase.kind.builtin() {
            Some(PhaseKind::Design) => self.approved_baseline().map_or(0, |b| b.data.round),
            Some(PhaseKind::Breakdown) => self.approved_plan().map_or(0, |p| p.data.round),
            Some(PhaseKind::Verify) => {
                i64::try_from(
                    self.tasks()
                        .iter()
                        .filter(|t| !t.data.corrects_finding.is_empty())
                        .count(),
                )
                .unwrap_or(0)
                    + 1
            }
            Some(PhaseKind::Research | PhaseKind::Integrate) => 1,
            Some(PhaseKind::Implement) | None if phase.outputs.scope == OutputScope::Task => self
                .scoped_tasks(phase)
                .iter()
                .map(|t| t.data.review_cycles + 1)
                .max()
                .unwrap_or(0),
            _ => self.output_for_phase(&phase.id).map_or(0, |o| o.data.round),
        };
        u32::try_from(n.max(0)).unwrap_or(u32::MAX)
    }

    /// Whether the user must approve `phase`'s accepted result
    /// ([`accord_plan::human_required`] over the objective's difficulty, the
    /// phase's declared outputs, its rounds and whether it was consulted).
    pub fn human_needed(&self, phase: &ResolvedPhase) -> bool {
        let Some(plan) = self.plan() else {
            return false;
        };
        let outputs = self.declared_outputs(phase);
        let facts = HumanFacts {
            difficulty: plan.difficulty,
            outputs: &outputs,
            rounds: self.phase_rounds(phase),
            consulted: self.phase_consulted(phase),
        };
        human_required(phase, &facts)
    }

    /// The typed inputs of a job of `phase` (`checker`: the check's
    /// handoff): every phase or field its inputs name, or, without an
    /// explicit list, everything every earlier phase published; plus the
    /// values the user answered directly to this phase's interface
    /// requests. Missing values are omitted; inputs from phases skipped for
    /// this objective are noted.
    pub fn job_inputs(&self, phase: Option<&ResolvedPhase>, checker: bool) -> Inputs {
        let mut out = Inputs {
            value: json!({}),
            notes: Vec::new(),
        };
        let (Some(plan), Some(phase)) = (self.plan(), phase) else {
            return out;
        };
        let mut m = obj();
        for h in &phase.typed_inputs(plan, checker) {
            match h {
                Handoff::Defaults | Handoff::Item(_) => {}
                Handoff::Phase(id) => {
                    if let Some(p) = plan.phase_by_id(id) {
                        put_phase(&mut m, id, self.phase_published(p));
                    }
                }
                Handoff::Field(id, f) => {
                    if let Some(v) = plan
                        .phase_by_id(id)
                        .and_then(|p| self.published_field(p, f))
                    {
                        put_field(&mut m, id, f, v);
                    }
                }
            }
        }
        for s in &plan.skipped {
            out.notes.push(format!(
                "Phase {s} was skipped for this objective: nothing it would publish is available."
            ));
        }
        for (ask, value) in self.direct_answers(&phase.id, checker) {
            if let Some((from, name)) = ask.field_target() {
                put_field(&mut m, from, name, value);
            }
        }
        out.value = Value::Object(m);
        out
    }

    /// The interface requests of `phase` answered directly by the user,
    /// with the value given.
    fn direct_answers(&self, phase_id: &str, checker: bool) -> Vec<(InterfaceAsk, Value)> {
        self.interface_asks()
            .into_iter()
            .filter(|(q, a)| {
                a.for_role(phase_id, checker)
                    && q.state == QuestionState::Answered
                    && q.data
                        .answer
                        .as_ref()
                        .is_some_and(|x| x.option_key == OPT_ANSWER)
            })
            .filter_map(|(q, a)| {
                let ans = q.data.answer.as_ref()?;
                let v = ans
                    .value
                    .clone()
                    .unwrap_or_else(|| Value::String(ans.text.clone()));
                Some((a, v))
            })
            .collect()
    }

    /// Every `interface_request` question with its decoded request.
    pub fn interface_asks(&self) -> Vec<(&crate::board::Question, InterfaceAsk)> {
        self.questions()
            .iter()
            .filter(|q| q.data.escalation == Some(Escalation::InterfaceRequest))
            .filter_map(|q| {
                let a: InterfaceAsk = serde_json::from_value(q.data.interface.clone()?).ok()?;
                Some((q, a))
            })
            .collect()
    }

    /// Everything every present phase published, by phase id (phases that
    /// published nothing are left out).
    pub fn all_published(&self) -> Value {
        let mut m = obj();
        if let Some(plan) = self.plan() {
            for p in &plan.phases {
                put_phase(&mut m, &p.id, self.phase_published(p));
            }
        }
        Value::Object(m)
    }
}

fn put_phase(m: &mut Map<String, Value>, id: &str, v: Value) {
    if v.as_object().is_some_and(|o| !o.is_empty()) {
        m.insert(id.to_owned(), v);
    }
}

fn put_field(m: &mut Map<String, Value>, id: &str, field: &str, v: Value) {
    let e = m.entry(id.to_owned()).or_insert_with(|| json!({}));
    if let Value::Object(o) = e {
        o.insert(field.to_owned(), v);
    }
}

/// The phases of `plan` a job of `phase` could name as inputs (earlier
/// phases), for messages.
pub fn earlier_phase_ids(plan: &ResolvedPlan, phase: &str) -> Vec<String> {
    plan.phases_before(phase)
        .iter()
        .map(|p| p.id.clone())
        .collect()
}
