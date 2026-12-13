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

pub mod builtin;
mod error;
pub mod files;
mod library;
mod projects;
mod resolve;
mod selector;
mod spec;
mod validate;
mod yaml;

pub use enums::{
    Acceptance, Confirm, Difficulty, Handoff, HandoffItem, OnAttemptsExhausted, OnNoAccord,
    PhaseKind, PhaseKindRef, Produces, Questions, SelectionSource, SelectorMode,
};
pub use error::{PlanError, Problem, Result};
pub use library::{
    InitAction, InitFile, PlanEntry, PlanLibrary, PlanOrigin, Validated, validate_plan_yaml,
    write_builtins,
};
pub use projects::{PROJECTS_VERSION, ProjectSpec, ProjectsSpec, normalize_repo_path};
pub use resolve::{
    ExplicitSelection, PlanDecision, PreviewEntry, ResolvedAgent, ResolvedCheck, ResolvedKind,
    ResolvedPhase, ResolvedPlan, ResolvedProfile, Selection, SelectorReport, UserInput, decide,
    preview, resolve,
};
pub use selector::{
    DEFAULT_PLAN, DEFAULT_SELECTOR_PROFILE, SELECTOR_VERSION, SelectorAgent, SelectorAgentOverride,
    SelectorOverride, SelectorRule, SelectorSpec,
};
pub use spec::{
    AgentSpec, CheckSpec, HumanSpec, KindSpec, PLAN_VERSION, PROFILE_ASK, PhaseSpec, PlanDefaults,
    PlanSpec, ProfileByDifficulty, ProfileChoice, ProfilePick,
};
pub use validate::{ConfigContext, FnContext, ValidationContext};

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
