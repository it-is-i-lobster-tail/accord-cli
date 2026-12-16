//! Accord's orchestration plans and selector (docs/PLANS.md).
//!
//! Everything that can be done without the engine:
//!
//! * the file types — [`PlanSpec`] (`config/plans/<name>.yaml`),
//!   [`SelectorSpec`] (`config/selector.yaml`), [`ProjectsSpec`]
//!   (`config/projects.yaml`) — with YAML parsing that rejects unknown
//!   fields and reports the field path plus line/column;
//! * validation returning every [`Problem`], with profiles and skills looked
//!   up through a [`ValidationContext`];
//! * the built-in plans ([`builtin`]) and the [`PlanLibrary`] (built-ins plus
//!   user files, invalid ones listed with their problems);
//! * pure path helpers for the configuration repository ([`files`]);
//! * resolution of a [`Selection`] to the [`ResolvedPlan`] stored on an
//!   objective ([`resolve`]), the precedence entry point ([`decide`]) and a
//!   per-difficulty [`preview`];
//! * JSON Schemas for the three files and an authoring [`GUIDE`].
//!
//! The crate performs no I/O except reading the configuration directory in
//! the `load` functions and writing in [`write_builtins`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod enums;

mod amend;
pub mod builtin;
mod error;
pub mod fields;
pub mod files;
mod human;
mod library;
mod manager;
mod projects;
mod resolve;
mod selector;
pub mod source;
mod spec;
mod talk;
mod validate;
mod validate_flow;
mod yaml;
mod yaml_edit;

pub use amend::{
    AmendOutcome, Amendment, FileAmendment, InterfaceChange, InterfaceRequest, propose_interface,
};
pub use enums::{
    Acceptance, Confirm, Difficulty, Handoff, HandoffItem, InputRef, OnAttemptsExhausted,
    OnNoAccord, PhaseKind, PhaseKindRef, Produces, Questions, SelectionSource, SelectorMode,
};
pub use error::{PlanError, Problem, Result};
pub use fields::{
    BuiltinOutputs, DeferredCheck, FieldSpec, FieldType, OutputScope, builtin_outputs,
    custom_builtin_outputs, deferred_checks, deferred_output_checks, validate_outputs,
    validate_value,
};
pub use human::{
    Approve, ApproveSetting, HumanCondition, HumanFacts, HumanSpec, ResolvedHuman, human_required,
};
pub use library::{
    InitAction, InitFile, PlanEntry, PlanLibrary, PlanOrigin, Validated, validate_plan_yaml,
    write_builtins,
};
pub use manager::{
    Ability, DEFAULT_MANAGER_AGENT, DEFAULT_MANAGER_MAX_TURNS, DEFAULT_MANAGER_PROFILE,
    ManagerSpec, ResolvedManager, default_manager_agent,
};
pub use projects::{PROJECTS_VERSION, ProjectSpec, ProjectsSpec, normalize_repo_path};
pub use resolve::{
    ExplicitSelection, FieldSource, PlanDecision, PreviewEntry, ResolvedAgent, ResolvedCheck,
    ResolvedKind, ResolvedOutputs, ResolvedPhase, ResolvedPlan, ResolvedProfile, Selection,
    SelectorReport, UserInput, decide, normalize_inputs, preview, resolve,
};
pub use selector::{
    DEFAULT_PLAN, DEFAULT_SELECTOR_PROFILE, SELECTOR_VERSION, SelectorAgent, SelectorAgentOverride,
    SelectorOverride, SelectorRule, SelectorSpec,
};
pub use spec::{
    AgentSpec, CheckSpec, DEFAULT_MAX_INTERFACE_REQUESTS, KindSpec, PLAN_VERSION, PROFILE_ASK,
    PhaseSpec, PlanDefaults, PlanSpec, ProfileByDifficulty, ProfileChoice, ProfilePick, SkillMode,
};
pub use talk::{
    ConsultTarget, MANAGER, MAX_CONSULT_DEPTH, NoAccordChain, NoAccordStep, ResolvedTalkTo,
    TalkTarget, TalkToSpec, TalkWhen,
};
pub use validate::{ConfigContext, FnContext, ValidationContext};
pub use yaml_edit::unified_diff;

/// The plan-authoring guide (fields, semantics, built-ins), Markdown.
pub const GUIDE: &str = include_str!("../GUIDE.md");

/// JSON Schema (draft 2020-12) of plan files.
pub const PLAN_SCHEMA: &str = include_str!("../schema/plan.schema.json");
/// JSON Schema (draft 2020-12) of `selector.yaml`.
pub const SELECTOR_SCHEMA: &str = include_str!("../schema/selector.schema.json");
/// JSON Schema (draft 2020-12) of `projects.yaml`.
pub const PROJECTS_SCHEMA: &str = include_str!("../schema/projects.schema.json");

/// [`GUIDE`] followed by every built-in plan as a YAML example (what
/// `accord_plan_guide` serves along with the schemas).
pub fn guide_with_examples() -> String {
    let mut out = String::from(GUIDE);
    out.push_str("\n## Built-in plan files\n");
    for (name, yaml) in builtin::BUILTIN_PLANS {
        out.push_str(&format!("\n### `{name}`\n\n```yaml\n{yaml}```\n"));
    }
    out
}

/// Validates selector YAML without saving it, against the plans of
/// `library` and the profiles of `ctx`.
pub fn validate_selector_yaml(
    text: &str,
    library: &PlanLibrary,
    ctx: &dyn ValidationContext,
) -> Validated<SelectorSpec> {
    match yaml::decode::<SelectorSpec>(text) {
        Err(p) => Validated {
            value: None,
            problems: vec![p],
        },
        Ok(s) => Validated {
            problems: s.validate(library, ctx),
            value: Some(s),
        },
    }
}

/// Validates `projects.yaml` text without saving it, against `library`,
/// the base `selector` and the profiles of `ctx`.
pub fn validate_projects_yaml(
    text: &str,
    library: &PlanLibrary,
    selector: &SelectorSpec,
    ctx: &dyn ValidationContext,
) -> Validated<ProjectsSpec> {
    match yaml::decode::<ProjectsSpec>(text) {
        Err(p) => Validated {
            value: None,
            problems: vec![p],
        },
        Ok(s) => Validated {
            problems: s.validate(library, selector, ctx),
            value: Some(s),
        },
    }
}

#[cfg(test)]
mod schema_tests;
