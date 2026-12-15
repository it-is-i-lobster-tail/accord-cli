//! Validation of the data-flow and involvement settings of a plan: typed
//! `outputs` and `inputs`, `talk_to`, `on_no_accord` chains, `human` rules,
//! interface-request bounds and the `manager` block.

use std::collections::BTreeSet;

use crate::enums::{Handoff, HandoffItem, Questions};
use crate::error::Problem;
use crate::fields::{
    BuiltinOutputs, FieldSpec, builtin_outputs, custom_builtin_outputs, validate_value,
};
use crate::files;
use crate::human::{Approve, HumanCondition};
use crate::manager::Ability;
use crate::spec::{PhaseSpec, PlanSpec};
use crate::talk::{ConsultTarget, MANAGER, NoAccordChain, NoAccordStep, TalkTarget};

impl PlanSpec {
    /// The fields `phase` publishes itself (by its kind; empty for an
    /// undefined custom kind).
    pub fn builtin_outputs_of(&self, phase: &PhaseSpec) -> BuiltinOutputs {
        match phase.kind.builtin() {
            Some(k) => builtin_outputs(k),
            None => self
                .kind_of(phase)
                .map(|k| custom_builtin_outputs(k.produces))
                .unwrap_or_default(),
        }
    }

    /// A field `phase` publishes: declared in `outputs`, else built in.
    pub fn published_field(&self, phase: &PhaseSpec, name: &str) -> Option<FieldSpec> {
        phase
            .outputs
            .get(name)
            .cloned()
            .or_else(|| self.builtin_outputs_of(phase).fields.remove(name))
    }

    /// Every problem of the data-flow and involvement settings.
    pub(crate) fn check_flow(&self, out: &mut Vec<Problem>) {
        for (i, phase) in self.phases.iter().enumerate() {
            let base = format!("phases[{i}]");
            if phase.id == MANAGER {
                out.push(Problem::new(
                    format!("{base}.id"),
                    "phase id \"manager\" is reserved (it names the manager in {consult: manager})",
                ));
            }
            if phase.inputs.is_some() && phase.handoff.is_some() {
                out.push(Problem::new(
                    format!("{base}.inputs"),
                    "give inputs or handoff (its older name), not both",
                ));
            }
            if let Some(list) = &phase.inputs {
                self.check_inputs(i, &format!("{base}.inputs"), list, out);
            }
            if let Some(list) = &phase.handoff {
                self.check_inputs(i, &format!("{base}.handoff"), list, out);
            }
            if let Some(check) = &phase.check {
                let cbase = format!("{base}.check");
                if check.inputs.is_some() && check.handoff.is_some() {
                    out.push(Problem::new(
                        format!("{cbase}.inputs"),
                        "give inputs or handoff (its older name), not both",
                    ));
                }
                if let Some(list) = &check.inputs {
                    self.check_inputs(i, &format!("{cbase}.inputs"), list, out);
                }
                if let Some(list) = &check.handoff {
                    self.check_inputs(i, &format!("{cbase}.handoff"), list, out);
                }
                self.check_chain(
                    i,
                    &format!("{cbase}.on_no_accord"),
                    &check.on_no_accord,
                    out,
                );
            }
            if let Some(chain) = &phase.on_no_accord
                && phase.kind.has_correction_loop()
            {
                self.check_chain(i, &format!("{base}.on_no_accord"), chain, out);
            }
            self.check_outputs(phase, &base, out);
            self.check_talk_to(i, phase, &base, out);
            self.check_human(phase, &base, out);
        }
        self.check_manager(out);
    }

    /// `inputs` / `handoff` entries: no repeats; a phase id names an
    /// earlier phase; `<phase>.<field>` names a field that earlier phase
    /// publishes (declared or built in).
    fn check_inputs(&self, index: usize, path: &str, items: &[Handoff], out: &mut Vec<Problem>) {
        let mut seen = BTreeSet::new();
        for (i, h) in items.iter().enumerate() {
            let p = format!("{path}[{i}]");
            if !seen.insert(h) {
                out.push(Problem::new(p, format!("input {h} is listed twice")));
                continue;
            }
            let Some(id) = h.source_phase() else {
                continue;
            };
            let Some(source) = self.phases.iter().take(index).find(|q| q.id == id) else {
                let why = if self.phase_by_id(id).is_some() {
                    if self.phases.get(index).is_some_and(|q| q.id == id) {
                        format!("phase {id:?} cannot receive its own output")
                    } else {
                        format!("phase {id:?} comes later; only earlier phases can be inputs")
                    }
                } else if h.field().is_some() {
                    format!("unknown phase {id:?}")
                } else {
                    format!(
                        "unknown input {id:?}: not a built-in item ({}) nor an earlier phase",
                        HandoffItem::STRS.join(", ")
                    )
                };
                out.push(Problem::new(p, why));
                continue;
            };
            if let Some((_, field)) = h.field()
                && self.published_field(source, field).is_none()
            {
                let mut names: Vec<String> = source.outputs.keys().cloned().collect();
                names.extend(self.builtin_outputs_of(source).fields.into_keys());
                names.sort();
                out.push(Problem::new(
                    p,
                    format!(
                        "phase {id:?} publishes no field {field:?} (it publishes: {})",
                        if names.is_empty() {
                            "nothing".to_owned()
                        } else {
                            names.join(", ")
                        }
                    ),
                ));
            }
        }
    }

    fn check_outputs(&self, phase: &PhaseSpec, base: &str, out: &mut Vec<Problem>) {
        let builtin = self.builtin_outputs_of(phase);
        for (name, field) in &phase.outputs {
            let path = format!("{base}.outputs.{name}");
            if let Some(message) = builtin.scope.group_conflict(name) {
                out.push(Problem::new(path.clone(), message));
            }
            if !files::is_valid_name(name) {
                out.push(Problem::new(
                    path.clone(),
                    format!("field name {name:?} {}", files::NAME_RULE),
                ));
            }
            if builtin.fields.contains_key(name) {
                out.push(Problem::new(
                    path.clone(),
                    format!(
                        "{name:?} is a built-in field of a {} phase (filled in by the service); outputs cannot redefine it",
                        phase.kind
                    ),
                ));
            }
            out.extend(field.check(&path));
        }
    }

    fn check_talk_to(&self, index: usize, phase: &PhaseSpec, base: &str, out: &mut Vec<Problem>) {
        let mut seen = BTreeSet::new();
        for (j, t) in phase.talk_to.iter().enumerate() {
            let path = format!("{base}.talk_to[{j}]");
            let Some(target) = t.target() else {
                out.push(Problem::new(
                    path,
                    "a talk_to entry names exactly one of phase: <id> or human: true",
                ));
                continue;
            };
            if t.max == Some(0) {
                out.push(Problem::new(
                    format!("{path}.max"),
                    "max must be at least 1",
                ));
            }
            if !seen.insert(target.clone()) {
                out.push(Problem::new(
                    path.clone(),
                    format!("{target} is listed twice"),
                ));
                continue;
            }
            match &target {
                TalkTarget::Human => {
                    if phase.questions == Some(Questions::Forbidden) {
                        out.push(Problem::new(
                            path,
                            "questions: forbidden contradicts a human entry in talk_to; remove one",
                        ));
                    }
                }
                TalkTarget::Phase(id) => {
                    if let Some(why) = self.reach_problem(index, id) {
                        out.push(Problem::new(format!("{path}.phase"), why));
                    }
                }
            }
        }
    }

    /// Why phase `index` cannot consult phase `id`: it is unknown, itself,
    /// or later (only earlier phases have a session and a result to
    /// answer from).
    fn reach_problem(&self, index: usize, id: &str) -> Option<String> {
        match self.index_of(id) {
            None => Some(format!("unknown phase {id:?}")),
            Some(j) if j == index => Some(format!("phase {id:?} cannot consult itself")),
            Some(j) if j > index => Some(format!(
                "phase {id:?} comes later; only earlier phases can be consulted"
            )),
            Some(_) => None,
        }
    }

    fn check_chain(&self, index: usize, path: &str, chain: &NoAccordChain, out: &mut Vec<Problem>) {
        let steps = chain.steps();
        if steps.is_empty() {
            out.push(Problem::new(path, "on_no_accord needs at least one step"));
            return;
        }
        let at = |k: usize| {
            if steps.len() == 1 {
                path.to_owned()
            } else {
                format!("{path}[{k}]")
            }
        };
        let mut terminal: Option<&NoAccordStep> = None;
        let mut seen = BTreeSet::new();
        for (k, step) in steps.iter().enumerate() {
            if let Some(t) = terminal {
                out.push(Problem::new(
                    at(k),
                    format!("nothing may follow {t}: it ends the chain"),
                ));
                continue;
            }
            match step {
                NoAccordStep::Consult(target) => {
                    let key = match target {
                        ConsultTarget::Phase(p) => p.clone(),
                        ConsultTarget::Manager => MANAGER.to_owned(),
                    };
                    if !seen.insert(key) {
                        out.push(Problem::new(at(k), format!("{step} is listed twice")));
                        continue;
                    }
                    match target {
                        ConsultTarget::Phase(id) => {
                            if let Some(why) = self.reach_problem(index, id) {
                                out.push(Problem::new(at(k), why));
                            }
                        }
                        ConsultTarget::Manager => {
                            let m = self.manager_or_default();
                            if !m.has("rule_disputes") {
                                out.push(Problem::new(
                                    at(k),
                                    if m.enabled {
                                        "{consult: manager} needs manager.can to include rule_disputes"
                                    } else {
                                        "{consult: manager} needs a manager (manager.enabled is false)"
                                    },
                                ));
                            }
                        }
                    }
                }
                t => terminal = Some(t),
            }
        }
    }

    fn check_human(&self, phase: &PhaseSpec, base: &str, out: &mut Vec<Problem>) {
        let Some(h) = &phase.human else { return };
        let path = format!("{base}.human");
        match (h.approve.0, h.when.is_empty()) {
            (Approve::When, true) => out.push(Problem::new(
                format!("{path}.when"),
                "approve: when needs at least one condition",
            )),
            (Approve::Never | Approve::Always, false) => out.push(Problem::new(
                format!("{path}.when"),
                format!(
                    "conditions apply only with approve: when (approve is {})",
                    h.approve.0
                ),
            )),
            _ => {}
        }
        for (k, c) in h.when.iter().enumerate() {
            let cp = format!("{path}.when[{k}]");
            match c {
                HumanCondition::Difficulty(ds) => {
                    if ds.is_empty() {
                        out.push(Problem::new(
                            format!("{cp}.difficulty"),
                            "list at least one difficulty",
                        ));
                    }
                }
                HumanCondition::RoundsOver(_) => {
                    if phase.check.is_none() && !phase.kind.has_correction_loop() {
                        out.push(Problem::new(
                            format!("{cp}.rounds_over"),
                            format!("phase {:?} has no check and no correction loop, so it has no rounds", phase.id),
                        ));
                    }
                }
                HumanCondition::Consulted(want) => {
                    if !want {
                        out.push(Problem::new(
                            format!("{cp}.consulted"),
                            "write consulted: true, or leave the condition out",
                        ));
                    }
                }
                HumanCondition::Output(map) => {
                    if map.is_empty() {
                        out.push(Problem::new(
                            format!("{cp}.output"),
                            "name at least one output field",
                        ));
                    }
                    for (field, want) in map {
                        let fp = format!("{cp}.output.{field}");
                        let Some(spec) = phase.outputs.get(field) else {
                            out.push(Problem::new(
                                fp,
                                format!(
                                    "{field:?} is not a declared output of phase {:?}",
                                    phase.id
                                ),
                            ));
                            continue;
                        };
                        if !spec.ty.is_scalar() {
                            out.push(Problem::new(
                                fp,
                                format!("a condition cannot test a {} field", spec.ty),
                            ));
                            continue;
                        }
                        match want {
                            serde_json::Value::Array(options) => {
                                if options.is_empty() {
                                    out.push(Problem::new(fp.clone(), "list at least one value"));
                                }
                                for (n, v) in options.iter().enumerate() {
                                    out.extend(validate_value(spec, v, &format!("{fp}[{n}]")));
                                }
                            }
                            v => out.extend(validate_value(spec, v, &fp)),
                        }
                    }
                }
            }
        }
    }

    fn check_manager(&self, out: &mut Vec<Problem>) {
        let Some(m) = &self.manager else { return };
        if !m.enabled && (m.agent.is_some() || !m.can.is_empty() || m.max_turns.is_some()) {
            out.push(Problem::new(
                "manager.enabled",
                "a disabled manager takes no agent, abilities or max_turns",
            ));
        }
        if let Some(a) = &m.agent
            && !self.agents.contains_key(a)
        {
            out.push(Problem::new(
                "manager.agent",
                format!("agent {a:?} is not defined in agents"),
            ));
        }
        if m.max_turns == Some(0) {
            out.push(Problem::new(
                "manager.max_turns",
                "max_turns must be at least 1",
            ));
        }
        let mut seen = BTreeSet::new();
        for (k, a) in m.can.iter().enumerate() {
            let path = format!("manager.can[{k}]");
            if !seen.insert(a.name()) {
                out.push(Problem::new(
                    path,
                    format!("ability {} is listed twice", a.name()),
                ));
                continue;
            }
            if let Ability::ApprovePhases(ids) = a {
                if ids.is_empty() {
                    out.push(Problem::new(
                        format!("{path}.approve_phases"),
                        "list at least one phase id",
                    ));
                }
                let mut seen_ids = BTreeSet::new();
                for (n, id) in ids.iter().enumerate() {
                    let ip = format!("{path}.approve_phases[{n}]");
                    if self.phase_by_id(id).is_none() {
                        out.push(Problem::new(ip, format!("unknown phase {id:?}")));
                    } else if !seen_ids.insert(id) {
                        out.push(Problem::new(ip, format!("phase {id:?} is listed twice")));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "validate_flow_tests.rs"]
mod tests;
