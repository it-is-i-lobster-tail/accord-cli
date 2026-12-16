//! Render production resolver results for the plan editor.

use accord_plan::{Approve, Handoff, NoAccordChain, PhaseKind, ResolvedProfile, TalkTarget};
use serde_json::Value;

use crate::{
    Corrections, Difficulty, HumanRule, NoAccord, NoAccordStep, PhaseOutputs, Preview, Problem,
    ResolvedAgent, ResolvedCheck, ResolvedManager, ResolvedPhase, ResolvedPlan, TalkTo,
    validate::problems,
};

/// Use the worker's input resolver. Unlike check-in, a preview has no
/// published values yet, so list all fields that could be supplied.
fn input_fields(
    plan: &accord_plan::ResolvedPlan,
    phase: &accord_plan::ResolvedPhase,
    checker: bool,
) -> Vec<String> {
    let mut fields = std::collections::BTreeSet::new();
    for input in phase.typed_inputs(plan, checker) {
        match input {
            Handoff::Field(id, name) => {
                fields.insert(format!("{id}.{name}"));
            }
            Handoff::Phase(id) => {
                if let Some(source) = plan.phase_by_id(&id) {
                    let builtin = source.builtin_outputs();
                    for name in source.outputs.declared.keys().chain(builtin.fields.keys()) {
                        fields.insert(format!("{id}.{name}"));
                    }
                }
            }
            Handoff::Defaults | Handoff::Item(_) => {}
        }
    }
    fields.into_iter().collect()
}

fn difficulty(d: accord_plan::Difficulty) -> Difficulty {
    match d {
        accord_plan::Difficulty::Trivial => Difficulty::Trivial,
        accord_plan::Difficulty::Small => Difficulty::Small,
        accord_plan::Difficulty::Medium => Difficulty::Medium,
        accord_plan::Difficulty::Large => Difficulty::Large,
    }
}

/// A value in its JSON form (`Null` if it cannot be written, which plain
/// plan types never are).
macro_rules! json {
    ($v:expr) => {
        serde_json::to_value($v).unwrap_or(Value::Null)
    };
}

/// A map of field declarations as a JSON object.
macro_rules! object {
    ($v:expr) => {
        match serde_json::to_value($v) {
            Ok(Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        }
    };
}

fn step(s: &accord_plan::NoAccordStep) -> NoAccordStep {
    match s {
        accord_plan::NoAccordStep::Consult(t) => {
            NoAccordStep::consult(t.phase().unwrap_or(accord_plan::MANAGER))
        }
        other => NoAccordStep::terminal(&other.to_string()),
    }
}

/// The effective chain, and the written steps it passes over.
fn no_accord(written: Option<&NoAccordChain>, effective: Option<NoAccordChain>) -> NoAccord {
    let effective = effective.unwrap_or_default();
    NoAccord {
        steps: effective.steps().iter().map(step).collect(),
        passed_over: written
            .map(|w| {
                w.steps()
                    .iter()
                    .filter(|s| !effective.steps().contains(s))
                    .map(step)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn agent(a: &accord_plan::ResolvedAgent) -> ResolvedAgent {
    let (selection, profiles) = match &a.profile {
        ResolvedProfile::Fixed(p) => ("fixed", vec![p.clone()]),
        ResolvedProfile::OneOf(v) => ("pick", v.clone()),
        ResolvedProfile::Ask => ("ask", Vec::new()),
    };
    ResolvedAgent {
        name: a.name.clone(),
        selection: selection.into(),
        profiles,
        tools: a.tools.clone(),
        skills: a.skills.clone(),
        skill_mode: a.skill_mode,
    }
}

/// Round limits used when the plan leaves a check or correction limit implicit.
#[derive(Debug, Clone, Copy)]
pub struct PreviewLimits {
    pub design: u32,
    pub breakdown: u32,
    pub review: u32,
    pub correction: u32,
}

impl PreviewLimits {
    /// The check's round limit: the plan's, else the configured limit of
    /// the phase's kind (custom documents count like design rounds, custom
    /// changes like review cycles).
    fn max_rounds(&self, phase: &accord_plan::ResolvedPhase, given: Option<u32>) -> u32 {
        given.unwrap_or(match phase.kind.builtin() {
            Some(PhaseKind::Design) => self.design,
            Some(PhaseKind::Breakdown) => self.breakdown,
            None if phase.is_document() => self.design,
            _ => self.review,
        })
    }

    fn resolved(&self, r: &accord_plan::ResolvedPlan) -> ResolvedPlan {
        ResolvedPlan {
            difficulty: difficulty(r.difficulty),
            acceptance: r.acceptance.to_string(),
            skipped: r.skipped.clone(),
            phases: r.phases.iter().map(|p| self.phase(r, p)).collect(),
            manager: ResolvedManager {
                enabled: r.manager.enabled,
                agent: r.manager.agent.as_ref().map(agent),
                default_agent: r.manager.default_agent,
                can: r.manager.can.iter().map(|v| json!(v)).collect(),
                max_turns: r.manager.max_turns,
            },
        }
    }

    fn phase(
        &self,
        r: &accord_plan::ResolvedPlan,
        p: &accord_plan::ResolvedPhase,
    ) -> ResolvedPhase {
        let approve = if p.human_approve && p.human.approve == Approve::Never {
            Approve::Always
        } else {
            p.human.approve
        };
        let builtin = p.builtin_outputs();
        let inputs: Option<Vec<String>> = p
            .handoff
            .as_ref()
            .map(|h| h.iter().map(ToString::to_string).collect());
        let corrections = (p.on_no_accord.is_some()
            || p.max_correction_rounds.is_some()
            || p.kind == PhaseKind::Verify)
            .then(|| Corrections {
                max_rounds: p.max_correction_rounds.unwrap_or(self.correction),
                no_accord: no_accord(p.on_no_accord.as_ref(), r.effective_no_accord(&p.id, true)),
            });
        ResolvedPhase {
            id: p.id.clone(),
            kind: p.kind.to_string(),
            produces: p.custom.as_ref().map(|k| k.produces.to_string()),
            agent: agent(&p.author),
            check: p.check.as_ref().map(|c| {
                let na = no_accord(Some(&c.on_no_accord), r.effective_no_accord(&p.id, false));
                ResolvedCheck {
                    agent: agent(&c.agent),
                    input_fields: input_fields(r, p, true),
                    independent_provider: c.independent_provider,
                    max_rounds: self.max_rounds(p, c.max_rounds),
                    on_no_accord: na
                        .steps
                        .iter()
                        .map(NoAccordStep::label)
                        .collect::<Vec<_>>()
                        .join(", "),
                    no_accord: na,
                }
            }),
            human_approve: approve == Approve::Always,
            human: HumanRule {
                approve: approve.to_string(),
                when: p.human.when.iter().map(|v| json!(v)).collect(),
                manager_approves: approve != Approve::Never && r.manager.may_approve_phase(&p.id),
            },
            handoff: inputs
                .clone()
                .unwrap_or_else(|| vec!["(default for the kind)".to_owned()]),
            inputs,
            input_fields: input_fields(r, p, false),
            outputs: PhaseOutputs {
                scope: p.outputs.scope.to_string(),
                declared: object!(&p.outputs.declared),
                builtin_scope: builtin.scope.to_string(),
                builtin: object!(&builtin.fields),
            },
            talk_to: p
                .talk_to
                .iter()
                .map(|t| TalkTo {
                    phase: match &t.target {
                        TalkTarget::Phase(id) => Some(id.clone()),
                        TalkTarget::Human => None,
                    },
                    human: t.target == TalkTarget::Human,
                    when: t.when.to_string(),
                    max: t.max,
                })
                .collect(),
            questions: p.questions.to_string(),
            corrections,
            max_interface_requests: p.max_interface_requests,
        }
    }

    /// Format the resolver entries for the requested difficulty.
    pub fn preview(
        &self,
        plan: String,
        entries: &[accord_plan::PreviewEntry],
        only: Option<Difficulty>,
    ) -> Preview {
        let mut probs: Vec<Problem> = Vec::new();
        let mut resolved = Vec::new();
        for e in entries {
            if only.is_some_and(|d| d != difficulty(e.difficulty)) {
                continue;
            }
            for p in problems(&e.problems, None) {
                if !probs.contains(&p) {
                    probs.push(p);
                }
            }
            if let Some(r) = &e.resolved {
                resolved.push(self.resolved(r));
            }
        }
        Preview {
            plan,
            resolved,
            problems: probs,
        }
    }
}
