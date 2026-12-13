//! Resolution: from a selection (plan, difficulty, skips) to the
//! [`ResolvedPlan`] stored on an objective.
//!
//! What stays for the engine: the deterministic pick among a profile list
//! (it needs objective, subject and the provider-independence filter), and
//! defaults owned by the scheduler (round limits a plan leaves out, the
//! handoff set of a kind, the tools of a role); those are `None` here.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::enums::{
    Acceptance, Difficulty, Handoff, OnAttemptsExhausted, OnNoAccord, PhaseKind, PhaseKindRef,
    Produces, Questions, SelectionSource, SelectorMode,
};
use crate::error::{PlanError, Problem, Result};
use crate::library::PlanLibrary;
use crate::projects::ProjectsSpec;
use crate::selector::SelectorSpec;
use crate::spec::{AgentSpec, KindSpec, PlanSpec, ProfilePick};
use crate::validate::check_composition;

/// What to resolve. `None` fields come from the selector (its rules and
/// defaults).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Selection {
    /// The plan; `None` = the rule for the difficulty, else `default_plan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The difficulty; `None` = `default_difficulty`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<Difficulty>,
    /// Phase ids to skip; `None` = the rule's skips when the rule's plan is
    /// the selected plan, else none. `Some(vec![])` skips nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_phases: Option<Vec<String>>,
    /// Phase ids the selector agent asked to skip: only phases marked
    /// `optional`, and only when the selector's `may_skip_optional`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_skips: Vec<String>,
    /// Who made the selection.
    pub source: SelectionSource,
}

/// A profile choice reduced by difficulty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedProfile {
    /// This profile.
    Fixed(String),
    /// A deterministic pick among these (in the engine, seeded by objective
    /// and subject, filtered by provider independence).
    OneOf(Vec<String>),
    /// Ask the user.
    Ask,
}

impl ResolvedProfile {
    /// The resolved form of a pick; a one-element list is `Fixed`.
    pub fn from_pick(p: &ProfilePick) -> ResolvedProfile {
        match p {
            ProfilePick::Name(n) => ResolvedProfile::Fixed(n.clone()),
            ProfilePick::OneOf(v) => match v.as_slice() {
                [only] => ResolvedProfile::Fixed(only.clone()),
                _ => ResolvedProfile::OneOf(v.clone()),
            },
            ProfilePick::Ask => ResolvedProfile::Ask,
        }
    }

    /// The candidate profile names (empty for `Ask`).
    pub fn candidates(&self) -> &[String] {
        match self {
            ResolvedProfile::Fixed(n) => std::slice::from_ref(n),
            ResolvedProfile::OneOf(v) => v,
            ResolvedProfile::Ask => &[],
        }
    }
}

/// An agent as it runs in one role of one phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedAgent {
    /// The agent's name in the plan.
    pub name: String,
    /// Instructions appended to the role's built-in instructions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// The profile at the resolved difficulty.
    pub profile: ResolvedProfile,
    /// Provider tools added: agent-level, then phase- or check-level, without
    /// duplicates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Tools removed: agent-level, then phase- or check-level.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools_deny: Vec<String>,
    /// Skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Network access.
    #[serde(default)]
    pub network: bool,
}

/// A phase's check, resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCheck {
    /// The checker.
    pub agent: ResolvedAgent,
    /// The checker must be on a different provider from the author.
    pub independent_provider: bool,
    /// Rejections allowed; `None` = the scheduler's default for the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    /// What happens when the last round is rejected.
    pub on_no_accord: OnNoAccord,
    /// The checker's handoff; `None` = the kind's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Vec<Handoff>>,
}

/// The definition of a custom phase kind, carried by every phase of that
/// kind in a resolved plan (so the objective never re-reads the plan file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedKind {
    /// The kind's name.
    pub name: String,
    /// What it is for.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// What the author produces.
    pub produces: Produces,
    /// What the author must do.
    #[serde(default)]
    pub instructions: String,
    /// What the checker must judge.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub check_instructions: String,
    /// Kind-level network access.
    #[serde(default)]
    pub network: bool,
}

impl ResolvedKind {
    fn of(name: &str, k: &KindSpec) -> ResolvedKind {
        ResolvedKind {
            name: name.to_owned(),
            description: k.description.clone(),
            produces: k.produces,
            instructions: k.instructions.clone(),
            check_instructions: k.check_instructions.clone(),
            network: k.network,
        }
    }
}

/// A phase that runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPhase {
    /// The phase id.
    pub id: String,
    /// The kind: built in, or the name of a custom kind (then `custom`
    /// carries its definition).
    pub kind: PhaseKindRef,
    /// The custom kind's definition (custom kinds only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<ResolvedKind>,
    /// Whether the plan marks it optional.
    #[serde(default)]
    pub optional: bool,
    /// The author.
    pub author: ResolvedAgent,
    /// The check; `None` = the author's result is accepted as submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<ResolvedCheck>,
    /// The user approves the accepted result before the next phase.
    #[serde(default)]
    pub human_approve: bool,
    /// The author's handoff; `None` = the kind's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Vec<Handoff>>,
    /// Whether agents may ask the user.
    pub questions: Questions,
    /// What happens when a job's attempts run out.
    pub on_attempts_exhausted: OnAttemptsExhausted,
    /// Correction loops (phases with a correction loop only; `None` = the
    /// scheduler's default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_correction_rounds: Option<u32>,
    /// What happens when corrections run out (phases with a correction
    /// loop only; there it defaults to `ask_human`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_no_accord: Option<OnNoAccord>,
}

impl ResolvedPhase {
    /// Whether this phase is of a custom kind producing `what`.
    pub fn produces(&self, what: Produces) -> bool {
        self.custom.as_ref().is_some_and(|k| k.produces == what)
    }

    /// Whether this phase is of a custom kind producing a document.
    pub fn is_document(&self) -> bool {
        self.produces(Produces::Document)
    }

    /// Whether this phase is of a custom kind producing changes.
    pub fn is_changes(&self) -> bool {
        self.produces(Produces::Changes)
    }

    /// Whether this phase produces code: implement, or a custom kind that
    /// produces changes.
    pub fn produces_code(&self) -> bool {
        self.kind == PhaseKind::Implement || self.is_changes()
    }
}

/// The outcome of selection, stored on the objective (as JSON) and
/// immutable until the next re-plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPlan {
    /// The plan name.
    pub plan: String,
    /// The plan's content hash ([`PlanSpec::content_hash`]).
    pub hash: String,
    /// The difficulty.
    pub difficulty: Difficulty,
    /// Who made the selection.
    pub source: SelectionSource,
    /// The project whose defaults applied, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// How the objective completes.
    pub acceptance: Acceptance,
    /// Ids of the plan's phases that were skipped, in plan order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// The phases that run, in order.
    pub phases: Vec<ResolvedPhase>,
}

impl ResolvedPlan {
    /// The phase of built-in `kind`, if present.
    pub fn phase(&self, kind: PhaseKind) -> Option<&ResolvedPhase> {
        self.phases.iter().find(|p| p.kind == kind)
    }

    /// The phase with `id`, if present.
    pub fn phase_by_id(&self, id: &str) -> Option<&ResolvedPhase> {
        self.phases.iter().find(|p| p.id == id)
    }

    /// Whether a phase of `kind` is present.
    pub fn has(&self, kind: PhaseKind) -> bool {
        self.phase(kind).is_some()
    }

    /// The first phase.
    pub fn first_phase(&self) -> Option<&ResolvedPhase> {
        self.phases.first()
    }

    /// The earliest present built-in phase whose kind is `kind` or later:
    /// where a blocking finding affecting `kind` is routed (custom phases
    /// are routed to by id: [`ResolvedPlan::phase_by_id`]).
    pub fn next_present_at_or_after(&self, kind: PhaseKind) -> Option<&ResolvedPhase> {
        self.phases
            .iter()
            .find(|p| p.kind.builtin().is_some_and(|k| k >= kind))
    }

    /// The earliest present built-in phase whose kind is after `kind`
    /// (whether or not `kind` itself is present).
    pub fn phase_after(&self, kind: PhaseKind) -> Option<&ResolvedPhase> {
        self.phases
            .iter()
            .find(|p| p.kind.builtin().is_some_and(|k| k > kind))
    }

    /// The built-in kinds present, in order (custom phases are left out).
    pub fn kinds(&self) -> Vec<PhaseKind> {
        self.phases
            .iter()
            .filter_map(|p| p.kind.builtin())
            .collect()
    }

    /// The position of the phase with `id` in the resolved order.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.phases.iter().position(|p| p.id == id)
    }

    /// The phases before the phase with `id` (empty when unknown).
    pub fn phases_before(&self, id: &str) -> &[ResolvedPhase] {
        match self.index_of(id) {
            Some(i) => &self.phases[..i],
            None => &[],
        }
    }

    /// The phase right after the phase with `id`: what runs when it is
    /// done.
    pub fn phase_after_id(&self, id: &str) -> Option<&ResolvedPhase> {
        self.phases.get(self.index_of(id)? + 1)
    }

    /// The present phases of custom kinds, in order.
    pub fn custom_phases(&self) -> impl Iterator<Item = &ResolvedPhase> {
        self.phases.iter().filter(|p| p.custom.is_some())
    }

    /// Whether the plan produces code (implement, or a custom kind that
    /// produces changes): then the result is an integration candidate.
    pub fn produces_code(&self) -> bool {
        self.phases.iter().any(ResolvedPhase::produces_code)
    }

    /// The last phase that produces code, if any: without an integrate
    /// phase the service merges once it is done.
    pub fn last_code_phase(&self) -> Option<&ResolvedPhase> {
        self.phases.iter().rev().find(|p| p.produces_code())
    }
}

/// Problems of skipping `skips` (phase ids) in `spec`: unknown ids
/// (`<path>[i]`) and a result that is not a valid plan (`<path>`).
pub(crate) fn skip_problems(spec: &PlanSpec, skips: &[String], path: &str) -> Vec<Problem> {
    let mut out = Vec::new();
    for (i, id) in skips.iter().enumerate() {
        if spec.phase_by_id(id).is_none() {
            out.push(Problem::new(
                format!("{path}[{i}]"),
                format!("plan {:?} has no phase {id:?}", spec.name),
            ));
        }
    }
    let remaining = spec
        .phases
        .iter()
        .filter(|p| !skips.contains(&p.id))
        .map(|p| {
            (
                format!("phases.{}", p.id),
                p.kind.clone(),
                spec.kind_of(p).map(|k| k.produces),
            )
        });
    for p in check_composition(spec.acceptance, remaining, "phases") {
        out.push(Problem::new(
            path,
            format!("skipping leaves an invalid plan: {}", p.message),
        ));
    }
    out
}

/// The agent `name` of a (validated) plan.
fn defined_agent<'a>(spec: &'a PlanSpec, name: &str) -> Result<&'a AgentSpec> {
    spec.agents.get(name).ok_or_else(|| {
        PlanError::invalid(
            format!("plan {:?}", spec.name),
            vec![Problem::new(
                "agents",
                format!("agent {name:?} is not defined in agents"),
            )],
        )
    })
}

fn merge_unique(a: &[String], b: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    a.iter()
        .chain(b)
        .filter(|t| seen.insert(t.as_str()))
        .cloned()
        .collect()
}

fn resolve_agent(
    name: &str,
    agent: &AgentSpec,
    difficulty: Difficulty,
    agent_levels: bool,
    extra_tools: &[String],
    extra_deny: &[String],
) -> ResolvedAgent {
    ResolvedAgent {
        name: name.to_owned(),
        instructions: agent.instructions.clone(),
        profile: ResolvedProfile::from_pick(agent.profile.for_difficulty(difficulty, agent_levels)),
        tools: merge_unique(&agent.tools, extra_tools),
        tools_deny: merge_unique(&agent.tools_deny, extra_deny),
        skills: agent.skills.clone(),
        network: agent.network,
    }
}

/// Resolves `selection` against `library` and `selector`.
///
/// Fills missing fields from the selector, checks the skips (they must
/// name phases of the plan; agent skips must be `optional` phases and the
/// selector must allow them), removes skipped phases, re-checks the
/// result (e.g. implement cannot be skipped while verify remains) and
/// reduces every agent's profile by difficulty (`agent_levels: false` →
/// the `default` entry).
///
/// The plan must be valid in the library; profile existence is the
/// library's concern (it validates with a context).
pub fn resolve(
    library: &PlanLibrary,
    selector: &SelectorSpec,
    selection: &Selection,
) -> Result<ResolvedPlan> {
    let difficulty = selection.difficulty.unwrap_or(selector.default_difficulty);
    let (rule_plan, rule_skips) = selector.rule_for(difficulty);
    let plan_name = selection.plan.as_deref().unwrap_or(rule_plan);
    let spec = library.lookup(plan_name)?;

    let mut problems = Vec::new();
    let skips: Vec<String> = match &selection.skip_phases {
        Some(s) => s.clone(),
        None if rule_plan == plan_name => rule_skips.to_vec(),
        None => Vec::new(),
    };
    if !selection.agent_skips.is_empty() && !selector.may_skip_optional {
        problems.push(Problem::new(
            "agent_skips",
            "the selector may not skip phases (may_skip_optional is false)",
        ));
    }
    for (i, id) in selection.agent_skips.iter().enumerate() {
        if let Some(p) = spec.phase_by_id(id)
            && !p.optional
        {
            problems.push(Problem::new(
                format!("agent_skips[{i}]"),
                format!("phase {id:?} is not optional"),
            ));
        }
    }
    let all_skips = merge_unique(&skips, &selection.agent_skips);
    problems.extend(skip_problems(spec, &skips, "skip_phases"));
    for (i, id) in selection.agent_skips.iter().enumerate() {
        if spec.phase_by_id(id).is_none() {
            problems.push(Problem::new(
                format!("agent_skips[{i}]"),
                format!("plan {:?} has no phase {id:?}", spec.name),
            ));
        }
    }
    if problems.is_empty() && !selection.agent_skips.is_empty() {
        problems.extend(skip_problems(spec, &all_skips, "agent_skips"));
    }
    if !problems.is_empty() {
        return Err(PlanError::invalid(
            format!("selection of plan {plan_name:?}"),
            problems,
        ));
    }

    let levels = selector.agent_levels;
    let mut phases = Vec::new();
    let mut skipped = Vec::new();
    for p in &spec.phases {
        if all_skips.contains(&p.id) {
            skipped.push(p.id.clone());
            continue;
        }
        let custom = match &p.kind {
            PhaseKindRef::Builtin(_) => None,
            PhaseKindRef::Custom(name) => {
                let k = spec.kinds.get(name).ok_or_else(|| {
                    PlanError::invalid(
                        format!("plan {:?}", spec.name),
                        vec![Problem::new(
                            "kinds",
                            format!("kind {name:?} is not defined in kinds"),
                        )],
                    )
                })?;
                Some(ResolvedKind::of(name, k))
            }
        };
        let kind_network = custom.as_ref().is_some_and(|k| k.network);
        let agent = defined_agent(spec, &p.agent)?;
        let mut author =
            resolve_agent(&p.agent, agent, difficulty, levels, &p.tools, &p.tools_deny);
        author.network |= kind_network;
        let check = match &p.check {
            None => None,
            Some(c) => {
                let ca = defined_agent(spec, &c.agent)?;
                let mut checker =
                    resolve_agent(&c.agent, ca, difficulty, levels, &c.tools, &c.tools_deny);
                checker.network |= kind_network;
                Some(ResolvedCheck {
                    agent: checker,
                    independent_provider: c.independent_provider,
                    max_rounds: c.max_rounds,
                    on_no_accord: c.on_no_accord,
                    handoff: c.handoff.clone(),
                })
            }
        };
        let loop_ = p.kind.has_correction_loop();
        phases.push(ResolvedPhase {
            id: p.id.clone(),
            kind: p.kind.clone(),
            custom,
            optional: p.optional,
            author,
            check,
            human_approve: p.human.is_some_and(|h| h.approve),
            handoff: p.handoff.clone(),
            questions: p.questions.unwrap_or(spec.defaults.questions),
            on_attempts_exhausted: p
                .on_attempts_exhausted
                .unwrap_or(spec.defaults.on_attempts_exhausted),
            max_correction_rounds: if loop_ { p.max_correction_rounds } else { None },
            on_no_accord: if loop_ {
                Some(p.on_no_accord.unwrap_or_default())
            } else {
                None
            },
        });
    }
    Ok(ResolvedPlan {
        plan: spec.name.clone(),
        hash: spec.content_hash(),
        difficulty,
        source: selection.source,
        project: None,
        acceptance: spec.acceptance,
        skipped,
        phases,
    })
}

/// Plan, difficulty and skips given when an objective is started or
/// re-planned. Any of them given means no selector job runs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExplicitSelection {
    /// The plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The difficulty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<Difficulty>,
    /// Phase ids to skip (`Some(vec![])`: skip nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_phases: Option<Vec<String>>,
}

impl ExplicitSelection {
    /// Whether anything was given.
    pub fn is_empty(&self) -> bool {
        self.plan.is_none() && self.difficulty.is_none() && self.skip_phases.is_none()
    }
}

/// What the selector agent reported with `accord_select_plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectorReport {
    /// The difficulty.
    pub difficulty: Difficulty,
    /// Optional phases to skip.
    #[serde(default)]
    pub skip_phases: Vec<String>,
}

/// Why the user must be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserInput {
    /// The selector's mode is `ask`: the user chooses plan and difficulty.
    Choose,
    /// `confirm` applies: the user accepts the proposal or changes it.
    Confirm,
}

/// The outcome of [`decide`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum PlanDecision {
    /// The plan is chosen.
    Resolved {
        /// The resolved plan.
        plan: ResolvedPlan,
    },
    /// Run a `select` job with this (project-merged) selector, then call
    /// [`decide`] again with its report.
    NeedsSelectorJob {
        /// The effective selector (its `agent` runs the job).
        selector: SelectorSpec,
        /// The matching project.
        project: Option<String>,
    },
    /// Ask the user, then call [`decide`] again with their answer as an
    /// explicit selection (or store `proposal` when they accept it).
    NeedsUser {
        /// Why.
        reason: UserInput,
        /// What the selector would run.
        proposal: ResolvedPlan,
        /// The matching project.
        project: Option<String>,
    },
}

/// One entry point for choosing an objective's plan, with the precedence
/// of docs/PLANS.md ("Projects"): explicit selection > the project's entry
/// in `projects` (matched by `repo`) > `selector` > built-in default.
///
/// * `explicit` non-empty → resolved, source `user`; missing fields come
///   from the project's `plan` and the (project-merged) selector's rules.
/// * The project has a `plan` → resolved, source `project_default`.
/// * Otherwise by the effective selector's mode: `fixed` → its defaults
///   and rule; `agent` → [`PlanDecision::NeedsSelectorJob`] until `report`
///   is given, then the rules map its difficulty; `ask` →
///   [`PlanDecision::NeedsUser`] with the fixed-mode proposal. Selector
///   choices are subject to `confirm`.
pub fn decide(
    library: &PlanLibrary,
    selector: &SelectorSpec,
    projects: Option<&ProjectsSpec>,
    repo: Option<&Path>,
    explicit: &ExplicitSelection,
    report: Option<&SelectorReport>,
) -> Result<PlanDecision> {
    let project = match (projects, repo) {
        (Some(ps), Some(r)) => ps.find(r),
        _ => None,
    };
    let project_name = project.map(|p| p.name.clone());
    let eff = match project {
        Some(p) => p.selector(selector),
        None => selector.clone(),
    };
    let finish = |selection: Selection| -> Result<ResolvedPlan> {
        let mut plan = resolve(library, &eff, &selection)?;
        plan.project = project_name.clone();
        Ok(plan)
    };

    if !explicit.is_empty() {
        let plan = finish(Selection {
            plan: explicit
                .plan
                .clone()
                .or_else(|| project.and_then(|p| p.plan.clone())),
            difficulty: explicit.difficulty,
            skip_phases: explicit.skip_phases.clone(),
            agent_skips: Vec::new(),
            source: SelectionSource::User,
        })?;
        return Ok(PlanDecision::Resolved { plan });
    }
    if let Some(plan) = project.and_then(|p| p.plan.clone()) {
        let plan = finish(Selection {
            plan: Some(plan),
            source: SelectionSource::ProjectDefault,
            ..Selection::default()
        })?;
        return Ok(PlanDecision::Resolved { plan });
    }
    let selection = match (report, eff.mode) {
        (Some(r), _) => eff.apply(Some(r.difficulty), &r.skip_phases),
        (None, SelectorMode::Agent) => {
            return Ok(PlanDecision::NeedsSelectorJob {
                selector: eff,
                project: project_name,
            });
        }
        (None, SelectorMode::Ask) => {
            return Ok(PlanDecision::NeedsUser {
                reason: UserInput::Choose,
                proposal: finish(eff.apply(None, &[]))?,
                project: project_name,
            });
        }
        (None, SelectorMode::Fixed) => eff.apply(None, &[]),
    };
    let plan = finish(selection)?;
    if eff.confirm.applies(plan.difficulty) {
        return Ok(PlanDecision::NeedsUser {
            reason: UserInput::Confirm,
            proposal: plan,
            project: project_name,
        });
    }
    Ok(PlanDecision::Resolved { plan })
}

/// One row of [`preview`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PreviewEntry {
    /// The difficulty.
    pub difficulty: Difficulty,
    /// The resolved plan at that difficulty, when it resolves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedPlan>,
    /// Why it does not resolve.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<Problem>,
}

/// The resolved plan `plan` at every difficulty (for the editor and
/// `accord_preview_plan`), with `skip_phases` as in [`Selection`]. Fails
/// only when the plan is unknown or invalid; a difficulty whose selection
/// does not resolve carries its problems.
pub fn preview(
    library: &PlanLibrary,
    selector: &SelectorSpec,
    plan: &str,
    skip_phases: Option<&[String]>,
) -> Result<Vec<PreviewEntry>> {
    library.lookup(plan)?;
    Ok(Difficulty::ALL
        .iter()
        .map(|d| {
            let sel = Selection {
                plan: Some(plan.to_owned()),
                difficulty: Some(*d),
                skip_phases: skip_phases.map(<[String]>::to_vec),
                agent_skips: Vec::new(),
                source: SelectionSource::User,
            };
            match resolve(library, selector, &sel) {
                Ok(r) => PreviewEntry {
                    difficulty: *d,
                    resolved: Some(r),
                    problems: Vec::new(),
                },
                Err(e) => PreviewEntry {
                    difficulty: *d,
                    resolved: None,
                    problems: match e {
                        PlanError::Invalid { problems, .. } => problems,
                        other => vec![Problem::new("", other.to_string())],
                    },
                },
            }
        })
        .collect())
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
