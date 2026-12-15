//! Interface requests (docs/PLANS.md, "Asking for a new interface"): an
//! agent's request for data or for leave to consult, turned into a
//! concrete, validated plan amendment — for this objective (an amended
//! [`ResolvedPlan`]) and for the plan file (an amended [`PlanSpec`], its
//! YAML edited in place, and a unified diff to show the user).
//!
//! Pure: no I/O. Counting requests per objective and remembering declined
//! ones is the engine's job; [`ResolvedPhase::max_interface_requests`] is
//! the bound (`0` refuses every request here).

use serde::{Deserialize, Serialize};

use crate::enums::Handoff;
use crate::error::Problem;
use crate::fields::FieldSpec;
use crate::files;
use crate::resolve::{ResolvedPhase, ResolvedPlan};
use crate::spec::PlanSpec;
use crate::talk::{ResolvedTalkTo, TalkTarget, TalkToSpec, TalkWhen};
use crate::yaml_edit::{self, Insert, to_flow};

/// What an agent asks for with `accord_request_interface`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum InterfaceRequest {
    /// A typed field: `from_phase` (the supplier) should publish `name`
    /// as `field`, and `to_phase` (the asker) should receive it.
    Field {
        /// The phase that should supply the field.
        from_phase: String,
        /// The phase that asks for it.
        to_phase: String,
        /// Whether the receiving worker checks this phase.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        checker: bool,

        /// The field name.
        name: String,
        /// Its declaration.
        field: FieldSpec,
    },
    /// Leave for `from_phase` (the asker) to consult `target`.
    TalkTo {
        /// The phase that asks.
        from_phase: String,
        /// Who it wants to consult.
        target: TalkTarget,
        /// When.
        #[serde(default)]
        when: TalkWhen,
        /// Bound per objective.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<u32>,
    },
}

impl InterfaceRequest {
    /// The receiving role for a field request.
    pub fn field_checker(&self) -> Option<bool> {
        match self {
            Self::Field { checker, .. } => Some(*checker),
            Self::TalkTo { .. } => None,
        }
    }

    /// The asking phase (whose `max_interface_requests` applies).
    pub fn asker(&self) -> &str {
        match self {
            InterfaceRequest::Field { to_phase, .. } => to_phase,
            InterfaceRequest::TalkTo { from_phase, .. } => from_phase,
        }
    }
}

/// One concrete change of an amendment (also recorded in
/// [`ResolvedPlan::amendments`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "change")]
pub enum InterfaceChange {
    /// `phases.<phase>.outputs.<name>` added.
    Output {
        /// The supplying phase.
        phase: String,
        /// The field name.
        name: String,
        /// Its declaration.
        field: FieldSpec,
    },
    /// An entry appended to the phase's `inputs` (or `handoff`) list.
    Input {
        /// The asking phase.
        phase: String,
        /// The entry.
        input: Handoff,
        /// Whether the receiving worker checks this phase.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        checker: bool,
    },
    /// A `talk_to` entry added.
    TalkTo {
        /// The asking phase.
        phase: String,
        /// The entry.
        entry: ResolvedTalkTo,
    },
}

/// Whether the amendment changes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmendOutcome {
    /// The plan gains the interface.
    Added,
    /// The asker already has what it asked for; nothing changes and the
    /// user need not be asked.
    AlreadyAvailable,
}

/// The "save to plan" half of an amendment.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileAmendment {
    /// The amended plan (validates structurally).
    pub spec: PlanSpec,
    /// The amended file text: the original with targeted insertions, or —
    /// when the layout was not one the editor understands — the amended
    /// spec re-serialised.
    pub yaml: String,
    /// `true` when `yaml` was re-serialised, so the file's comments and
    /// formatting are lost.
    pub comments_lost: bool,
    /// Unified diff from the original text to `yaml` (empty when the file
    /// already has the interface).
    pub diff: String,
}

/// A validated plan amendment for one interface request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Amendment {
    /// Added or already available.
    pub outcome: AmendOutcome,
    /// The concrete changes (empty when already available).
    pub changes: Vec<InterfaceChange>,
    /// "Add for this objective": the objective's resolved plan with the
    /// changes applied and recorded in `amendments`.
    pub resolved: ResolvedPlan,
    /// "Add and save to the plan": present when a plan text was given and
    /// the changes apply to it cleanly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<FileAmendment>,
    /// Why there is no `file` (the file lacks a phase, the amended file
    /// does not validate, …); the amendment is still valid for the
    /// objective.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub file_problems: Vec<Problem>,
    /// The diff to show the user: the file diff, or — without a file — the
    /// change rendered as a diff of the affected phases.
    pub diff: String,
}

/// Turns `request` into a validated amendment of `resolved` (the
/// objective's plan) and, when `plan_yaml` (the plan file's current text)
/// is given, of the plan file.
///
/// Refused, with the reason (the user is then not asked), when: a phase is
/// unknown or skipped for this objective; the asker's
/// `max_interface_requests` is 0; a phase would supply itself or an
/// earlier phase; the field name breaks the name rule or the declaration
/// is invalid; the name is taken in the supplier with another type; a
/// `talk_to` target is the asker itself or a later phase, or already
/// listed with another `when`; `max` is 0. A request for something the
/// asker already has is [`AmendOutcome::AlreadyAvailable`].
pub fn propose_interface(
    resolved: &ResolvedPlan,
    plan_yaml: Option<&str>,
    request: &InterfaceRequest,
) -> Result<Amendment, Vec<Problem>> {
    let changes = plan_changes(resolved, request)?;
    let mut amended = resolved.clone();
    for c in &changes {
        apply_resolved(&mut amended, c);
    }
    amended.amendments.extend(changes.iter().cloned());
    let outcome = if changes.is_empty() {
        AmendOutcome::AlreadyAvailable
    } else {
        AmendOutcome::Added
    };
    let (file, file_problems) = match plan_yaml {
        None => (None, Vec::new()),
        Some(text) => match amend_file(text, &resolved.plan, &changes) {
            Ok(f) => (Some(f), Vec::new()),
            Err(ps) => (None, ps),
        },
    };
    let diff = match &file {
        Some(f) if !f.diff.is_empty() || changes.is_empty() => f.diff.clone(),
        _ => fragment_diff(&resolved.plan, &changes),
    };
    Ok(Amendment {
        outcome,
        changes,
        resolved: amended,
        file,
        file_problems,
        diff,
    })
}

fn refuse<T>(message: impl Into<String>) -> Result<T, Vec<Problem>> {
    Err(vec![Problem::new("", message)])
}

fn present<'a>(
    plan: &'a ResolvedPlan,
    id: &str,
    role: &str,
) -> Result<&'a ResolvedPhase, Vec<Problem>> {
    if let Some(p) = plan.phase_by_id(id) {
        return Ok(p);
    }
    if plan.skipped.iter().any(|s| s == id) {
        refuse(format!(
            "the {role} phase {id:?} is skipped for this objective"
        ))
    } else {
        refuse(format!("unknown {role} phase {id:?}"))
    }
}

/// The concrete changes `request` needs in `plan` (empty: already there).
fn plan_changes(
    plan: &ResolvedPlan,
    request: &InterfaceRequest,
) -> Result<Vec<InterfaceChange>, Vec<Problem>> {
    let asker = present(plan, request.asker(), "asking")?;
    if asker.max_interface_requests == 0 {
        return refuse(format!(
            "interface requests are turned off for phase {:?} (max_interface_requests: 0)",
            asker.id
        ));
    }
    let ai = plan.index_of(&asker.id).unwrap_or(0);
    match request {
        InterfaceRequest::Field {
            from_phase,
            name,
            field,
            checker,
            ..
        } => {
            let supplier = present(plan, from_phase, "supplying")?;
            let si = plan.index_of(&supplier.id).unwrap_or(0);
            if si == ai {
                return refuse(format!("phase {from_phase:?} cannot supply itself"));
            }
            if si > ai {
                return refuse(format!(
                    "phase {from_phase:?} comes after {:?}; a later phase cannot supply an earlier one",
                    asker.id
                ));
            }
            if !files::is_valid_name(name) {
                return refuse(format!("field name {name:?} {}", files::NAME_RULE));
            }
            if let Some(message) = supplier.service_scope().group_conflict(name) {
                return refuse(message);
            }
            let ps = field.check(&format!("field.{name}"));
            if !ps.is_empty() {
                return Err(ps);
            }
            let mut changes = Vec::new();
            match supplier.published_field(name) {
                Some((existing, _)) if !existing.same_type(field) => {
                    return refuse(format!(
                        "phase {from_phase:?} already publishes {name:?} as {}, not {}",
                        existing.type_label(),
                        field.type_label()
                    ));
                }
                Some(_) => {}
                None => changes.push(InterfaceChange::Output {
                    phase: supplier.id.clone(),
                    name: name.clone(),
                    field: field.clone(),
                }),
            }
            if *checker && asker.check.is_none() {
                return refuse("the receiving phase has no checker");
            }
            {
                let list = asker.typed_inputs(plan, *checker);
                let covered = list.iter().any(|h| {
                    h.phase() == Some(supplier.id.as_str())
                        || h.field() == Some((supplier.id.as_str(), name.as_str()))
                });
                if !covered {
                    changes.push(InterfaceChange::Input {
                        phase: asker.id.clone(),
                        checker: *checker,
                        input: Handoff::Field(supplier.id.clone(), name.clone()),
                    });
                }
            }
            Ok(changes)
        }
        InterfaceRequest::TalkTo {
            target, when, max, ..
        } => {
            if *max == Some(0) {
                return refuse("max must be at least 1");
            }
            if let TalkTarget::Phase(id) = target {
                let t = present(plan, id, "consulted")?;
                let ti = plan.index_of(&t.id).unwrap_or(0);
                if ti == ai {
                    return refuse(format!("phase {id:?} cannot consult itself"));
                }
                if ti > ai {
                    return refuse(format!(
                        "phase {id:?} comes after {:?}; only earlier phases can be consulted",
                        asker.id
                    ));
                }
            }
            let existing = match target {
                TalkTarget::Human => asker.human_access(),
                TalkTarget::Phase(id) => asker.talk_to_phase(id).cloned(),
            };
            match existing {
                Some(e) if e.when == *when || e.when == TalkWhen::Anytime => Ok(Vec::new()),
                Some(e) => refuse(format!(
                    "phase {:?} already may consult {target} with when: {}; change that in the plan",
                    asker.id, e.when
                )),
                None => Ok(vec![InterfaceChange::TalkTo {
                    phase: asker.id.clone(),
                    entry: ResolvedTalkTo {
                        target: target.clone(),
                        when: *when,
                        max: *max,
                    },
                }]),
            }
        }
    }
}

fn apply_resolved(plan: &mut ResolvedPlan, change: &InterfaceChange) {
    match change {
        InterfaceChange::Output { phase, name, field } => {
            if let Some(p) = plan.phases.iter_mut().find(|p| p.id == *phase) {
                p.outputs.declared.insert(name.clone(), field.clone());
            }
        }
        InterfaceChange::Input {
            phase,
            input,
            checker,
        } => {
            if let Some(p) = plan.phases.iter_mut().find(|p| p.id == *phase)
                && let Some(list) = if *checker {
                    p.check.as_mut().map(|c| &mut c.handoff)
                } else {
                    Some(&mut p.handoff)
                }
            {
                list.get_or_insert_with(|| vec![Handoff::Defaults])
                    .push(input.clone());
            }
        }
        InterfaceChange::TalkTo { phase, entry } => {
            if let Some(p) = plan.phases.iter_mut().find(|p| p.id == *phase) {
                if entry.target == TalkTarget::Human && entry.when == TalkWhen::Anytime {
                    p.questions = crate::enums::Questions::Allowed;
                }
                p.talk_to.push(entry.clone());
            }
        }
    }
}

/// Applies `changes` to the plan file `text`: the amended spec, the YAML
/// edited in place (or re-serialised), and the diff.
fn amend_file(
    text: &str,
    plan_name: &str,
    changes: &[InterfaceChange],
) -> Result<FileAmendment, Vec<Problem>> {
    let original = PlanSpec::from_yaml(text).map_err(|e| e.problems().to_vec())?;
    let mut spec = original.clone();
    let mut edits: Vec<(String, Insert)> = Vec::new();
    let mut problems = Vec::new();
    for c in changes {
        let id = match c {
            InterfaceChange::Output { phase, .. }
            | InterfaceChange::Input { phase, .. }
            | InterfaceChange::TalkTo { phase, .. } => phase,
        };
        let Some(phase) = spec.phases.iter_mut().find(|p| p.id == *id) else {
            problems.push(Problem::new(
                "phases",
                format!(
                    "the plan file has no phase {id:?} (it changed since the objective started)"
                ),
            ));
            continue;
        };
        match c {
            InterfaceChange::Output { name, field, .. } => match phase.outputs.get(name) {
                Some(f) if f.same_type(field) => {}
                Some(f) => problems.push(Problem::new(
                    format!("phases.{id}.outputs.{name}"),
                    format!("the plan file declares {name:?} as {}", f.type_label()),
                )),
                None => {
                    phase.outputs.insert(name.clone(), field.clone());
                    let value = to_flow(&serde_json::to_value(field).unwrap_or_default());
                    edits.push((
                        id.clone(),
                        Insert::MapEntry {
                            key: "outputs".into(),
                            name: name.clone(),
                            value,
                        },
                    ));
                }
            },
            InterfaceChange::Input { input, checker, .. } => {
                let (inputs, handoff) = if *checker {
                    let Some(check) = &mut phase.check else {
                        problems.push(Problem::new(
                            format!("phases.{id}.check"),
                            "the receiving phase has no checker",
                        ));
                        continue;
                    };
                    (&mut check.inputs, &mut check.handoff)
                } else {
                    (&mut phase.inputs, &mut phase.handoff)
                };
                let (key, list) = if handoff.is_some() {
                    ("handoff", handoff)
                } else {
                    ("inputs", inputs)
                };
                let list = list.get_or_insert_with(|| vec![Handoff::Defaults]);
                if !list.iter().any(|h| {
                    h == input
                        || (input.source_phase().is_some() && h.phase() == input.source_phase())
                }) {
                    list.push(input.clone());
                    edits.push((
                        id.clone(),
                        Insert::ListItem {
                            key: key.into(),
                            item: to_flow(&serde_json::Value::String(input.to_string())),
                        },
                    ));
                }
            }
            InterfaceChange::TalkTo { entry, .. } => {
                let same = phase
                    .talk_to
                    .iter()
                    .any(|t| t.target().as_ref() == Some(&entry.target));
                if !same {
                    let t = TalkToSpec {
                        phase: match &entry.target {
                            TalkTarget::Phase(p) => Some(p.clone()),
                            TalkTarget::Human => None,
                        },
                        human: entry.target == TalkTarget::Human,
                        when: entry.when,
                        max: entry.max,
                    };
                    phase.talk_to.push(t);
                    edits.push((
                        id.clone(),
                        Insert::ListItem {
                            key: "talk_to".into(),
                            item: talk_flow(entry),
                        },
                    ));
                }
            }
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let ps = spec.validate_structure();
    if !ps.is_empty() {
        return Err(ps);
    }
    let file = format!("plans/{plan_name}.yaml");
    let (yaml, comments_lost) = match yaml_edit::apply(text, &edits)
        .filter(|t| PlanSpec::from_yaml(t).is_ok_and(|s| s == spec))
    {
        Some(t) => (t, false),
        None => match serde_saphyr::to_string(&spec) {
            Ok(t) => (t, true),
            Err(e) => {
                return Err(vec![Problem::new(
                    "",
                    format!("the amended plan could not be written: {e}"),
                )]);
            }
        },
    };
    let diff = yaml_edit::unified_diff(text, &yaml, &format!("a/{file}"), &format!("b/{file}"));
    Ok(FileAmendment {
        spec,
        yaml,
        comments_lost,
        diff,
    })
}

fn talk_flow(e: &ResolvedTalkTo) -> String {
    let mut parts = vec![match &e.target {
        TalkTarget::Phase(p) => {
            format!("phase: {}", to_flow(&serde_json::Value::String(p.clone())))
        }
        TalkTarget::Human => "human: true".to_owned(),
    }];
    parts.push(format!("when: {}", e.when));
    if let Some(m) = e.max {
        parts.push(format!("max: {m}"));
    }
    format!("{{{}}}", parts.join(", "))
}

/// The changes as a diff of the affected phases (when there is no file).
fn fragment_diff(plan: &str, changes: &[InterfaceChange]) -> String {
    if changes.is_empty() {
        return String::new();
    }
    let mut out = format!("--- plan {plan} (this objective)\n+++ plan {plan} (amended)\n");
    for c in changes {
        let (id, line) = match c {
            InterfaceChange::Output { phase, name, field } => (
                phase,
                format!(
                    "+    outputs.{name}: {}",
                    to_flow(&serde_json::to_value(field).unwrap_or_default())
                ),
            ),
            InterfaceChange::Input {
                phase,
                input,
                checker,
            } => (
                phase,
                format!(
                    "+    {}inputs: + {input}",
                    if *checker { "check." } else { "" }
                ),
            ),
            InterfaceChange::TalkTo { phase, entry } => {
                (phase, format!("+    talk_to: + {}", talk_flow(entry)))
            }
        };
        out.push_str(&format!("@@ phase {id} @@\n   - id: {id}\n{line}\n"));
    }
    out
}

#[cfg(test)]
#[path = "amend_tests.rs"]
mod tests;
