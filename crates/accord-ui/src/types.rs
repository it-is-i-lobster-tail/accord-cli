//! JSON types exchanged between the web app, the router and a
//! [`ConfigBackend`](crate::ConfigBackend).
//!
//! Every `parsed` value is the document in the same shape as its YAML (same
//! field names, a plan's `profile` stays a string, a list or a map), so the
//! web app can fill its forms from it and write YAML back from it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The fixed, ordered difficulty levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Trivial,
    Small,
    Medium,
    Large,
}

impl Difficulty {
    /// All levels, in order.
    pub const ALL: [Difficulty; 4] = [
        Difficulty::Trivial,
        Difficulty::Small,
        Difficulty::Medium,
        Difficulty::Large,
    ];

    /// The YAML spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Difficulty::Trivial => "trivial",
            Difficulty::Small => "small",
            Difficulty::Medium => "medium",
            Difficulty::Large => "large",
        }
    }

    /// Parse the YAML spelling.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.as_str() == s)
    }
}

/// One validation problem. `path` uses the plan path syntax of the tools,
/// e.g. `phases[2].check.max_rounds`; the empty path means the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub path: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

impl Problem {
    /// A problem without a position.
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
            line: None,
            column: None,
        }
    }
}

/// Where a plan comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanSource {
    /// Compiled into the service, no user file.
    Builtin,
    /// A user file with no built-in of the same name.
    User,
    /// A user file replacing a built-in.
    Override,
}

/// A phase as listed in a [`PlanSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseSummary {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub optional: bool,
}

/// One entry of the plan list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSummary {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub use_when: String,
    /// The phases in order (empty when the file does not parse).
    pub phases: Vec<PhaseSummary>,
    pub source: PlanSource,
    pub valid: bool,
    pub problems: Vec<Problem>,
}

/// A stored document (plan, selector or projects file) with its
/// validation result. `parsed` is `null` when the YAML does not parse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    /// Revisions of individual entries when editing projects.yaml.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub project_revisions: std::collections::BTreeMap<String, String>,
    pub yaml: String,
    pub parsed: Option<Value>,
    pub problems: Vec<Problem>,
    /// `false` when the file does not exist yet and `yaml` is a template
    /// (selector and projects are optional files).
    #[serde(default = "yes")]
    pub exists: bool,
    /// For a plan: the names under `agents` in the order the YAML lists
    /// them. `parsed` is a JSON object whose keys are sorted, so this is
    /// the authority for agent order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_order: Option<Vec<String>>,
}

fn yes() -> bool {
    true
}

/// The result of validating YAML without saving it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Validation {
    pub parsed: Option<Value>,
    pub problems: Vec<Problem>,
    /// For a plan: agent names in YAML order (see [`Document::agent_order`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_order: Option<Vec<String>>,
}

impl Validation {
    /// No problems.
    pub fn is_valid(&self) -> bool {
        self.parsed.is_some() && self.problems.is_empty()
    }
}

/// What to preview: unsaved YAML or a stored plan by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yaml: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// One level, or every level when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<Difficulty>,
    /// Phase ids to skip.
    #[serde(default)]
    pub skips: Vec<String>,
}

/// The preview of a plan: one resolved plan per requested difficulty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    pub plan: String,
    pub resolved: Vec<ResolvedPlan>,
    /// Problems of the plan or of the requested skips; `resolved` is empty
    /// when the plan itself is invalid.
    pub problems: Vec<Problem>,
}

/// The plan as it would run at one difficulty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPlan {
    pub difficulty: Difficulty,
    pub acceptance: String,
    pub phases: Vec<ResolvedPhase>,
    /// Phase ids removed by the skips.
    pub skipped: Vec<String>,
    /// The objective's manager.
    #[serde(default)]
    pub manager: ResolvedManager,
}

/// One phase of a [`ResolvedPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPhase {
    pub id: String,
    pub kind: String,
    /// For a phase of a custom kind: what it produces (`document` or
    /// `changes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub produces: Option<String>,
    pub agent: ResolvedAgent,
    pub check: Option<ResolvedCheck>,
    /// The user approves the accepted result every time (`approve:
    /// always`); see [`ResolvedPhase::human`] for the full rule.
    pub human_approve: bool,
    /// What the author receives, for display: the normalised `inputs`, or
    /// one entry `(default for the kind)`.
    pub handoff: Vec<String>,
    /// The normalised `inputs` (entries naming skipped phases dropped);
    /// `None` = the default set for the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<String>>,
    /// Typed input paths granted to the author at this difficulty.
    #[serde(default)]
    pub input_fields: Vec<String>,
    /// The typed fields the phase publishes.
    #[serde(default)]
    pub outputs: PhaseOutputs,
    /// Who its agents may consult (present phases only), and the user when
    /// written.
    #[serde(default)]
    pub talk_to: Vec<TalkTo>,
    /// Whether agents may ask the user while they work (`allowed` or
    /// `forbidden`, after `talk_to` and `questions`).
    #[serde(default)]
    pub questions: String,
    /// When the user must approve.
    #[serde(default)]
    pub human: HumanRule,
    /// Phases with a correction loop (verify): its round limit and what
    /// happens when corrections run out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrections: Option<Corrections>,
    /// Interface requests per objective (0 = off).
    #[serde(default)]
    pub max_interface_requests: u32,
}

/// The typed fields a resolved phase publishes. Field declarations are
/// JSON in the plan's own shape (`{type, required?, values?, of?, …}`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PhaseOutputs {
    /// What one set of declared values belongs to: `phase` or `task`.
    #[serde(default)]
    pub scope: String,
    /// The declared `outputs` (the author submits them).
    #[serde(default)]
    pub declared: serde_json::Map<String, Value>,
    /// What one set of built-in values belongs to: `phase`, `task` or
    /// `criterion`.
    #[serde(default)]
    pub builtin_scope: String,
    /// The fields the service fills in itself.
    #[serde(default)]
    pub builtin: serde_json::Map<String, Value>,
}

/// A resolved `talk_to` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TalkTo {
    /// The phase id, or `None` for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// `true`: the user.
    #[serde(default)]
    pub human: bool,
    /// `anytime` or `no_accord`.
    pub when: String,
    /// Consultations per objective; `None` = no bound from the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// One step of an `on_no_accord` chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoAccordStep {
    /// `consult`, `ask_human`, `accept` or `fail`.
    pub step: String,
    /// For `consult`: a phase id or `manager`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

impl NoAccordStep {
    /// A terminal step (`ask_human`, `accept`, `fail`).
    pub fn terminal(step: &str) -> Self {
        Self {
            step: step.to_owned(),
            target: None,
        }
    }

    /// A consult step.
    pub fn consult(target: &str) -> Self {
        Self {
            step: "consult".to_owned(),
            target: Some(target.to_owned()),
        }
    }

    /// `consult design`, `ask_human`.
    pub fn label(&self) -> String {
        match &self.target {
            Some(t) => format!("{} {t}", self.step),
            None => self.step.clone(),
        }
    }
}

/// What happens when there is no accord, as the objective would run it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NoAccord {
    /// The effective chain: steps naming skipped phases (or a manager that
    /// cannot rule) passed over, ending in a terminal step.
    pub steps: Vec<NoAccordStep>,
    /// The steps of the written chain that were passed over.
    #[serde(default)]
    pub passed_over: Vec<NoAccordStep>,
}

/// A correction loop (verify).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Corrections {
    pub max_rounds: u32,
    pub no_accord: NoAccord,
}

/// The `human` rule of a resolved phase.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HumanRule {
    /// `never`, `always` or `when`.
    pub approve: String,
    /// The conditions (`approve: when`), in the plan's own shape.
    #[serde(default)]
    pub when: Vec<Value>,
    /// The manager may give this approval (`approve_phases`).
    #[serde(default)]
    pub manager_approves: bool,
}

/// The objective's manager.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedManager {
    pub enabled: bool,
    /// The agent it runs as (`None` when disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<ResolvedAgent>,
    /// Whether `agent` is the built-in default.
    #[serde(default)]
    pub default_agent: bool,
    /// Abilities beyond the thin default, in the plan's own shape
    /// (`"digest"`, `{"approve_phases": ["design"]}`).
    #[serde(default)]
    pub can: Vec<Value>,
    pub max_turns: u32,
}

impl Default for ResolvedManager {
    fn default() -> Self {
        Self {
            enabled: true,
            agent: None,
            default_agent: true,
            can: Vec::new(),
            max_turns: 200,
        }
    }
}

/// An agent with its profile chosen for the difficulty.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedAgent {
    pub name: String,
    /// How the profile is chosen: `fixed`, `pick` (deterministic pick from
    /// `profiles` at run time) or `ask`.
    pub selection: String,
    /// The profile(s): one for `fixed`, the candidates for `pick`, none for
    /// `ask`.
    pub profiles: Vec<String>,
    pub tools: Vec<String>,
    pub skills: Vec<String>,
    /// Skill selection for the resolved role.
    #[serde(default)]
    pub skill_mode: accord_plan::SkillMode,
}

/// The check of a [`ResolvedPhase`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCheck {
    pub agent: ResolvedAgent,
    /// Typed input paths granted to the checker, independent of the author.
    #[serde(default)]
    pub input_fields: Vec<String>,
    pub independent_provider: bool,
    pub max_rounds: u32,
    /// The effective chain, for display (`consult design, ask_human`).
    pub on_no_accord: String,
    /// The effective chain and what was passed over.
    #[serde(default)]
    pub no_accord: NoAccord,
}

/// The result of a save, delete or rollback: the commit it made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub commit: String,
}

/// Who changes the configuration and why; becomes the commit message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeNote {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    /// The authenticated principal (from the token verifier).
    pub author: String,
    /// Through what: always `web editor` from this crate's router.
    pub via: String,
    /// The user's message, if any.
    pub message: Option<String>,
}

/// One skill of the skill list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    /// For read-only skills discovered in a local application's skill library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub name: String,
    /// The first heading or line of `SKILL.md`.
    pub title: String,
    pub bytes: u64,
    /// Plans that reference the skill.
    pub used_by: Vec<String>,
}

/// A skill's `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub markdown: String,
}

/// A profile of `config.json`, for dropdowns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub name: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// JSON Schemas of the three document kinds and the authoring guide.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schemas {
    pub plan: Value,
    pub selector: Value,
    pub projects: Value,
    /// Markdown.
    pub guide: String,
    /// The fields each kind publishes itself (filled in by the service):
    /// `{"kinds": {"<built-in kind>": {"scope", "fields"}}, "produces":
    /// {"document"|"changes": {"scope", "fields"}}}`, field declarations
    /// in the plan's own shape.
    #[serde(default)]
    pub builtin_outputs: Value,
}

/// One commit of the configuration repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    /// Full commit id (hex).
    pub id: String,
    /// RFC 3339.
    pub time: String,
    pub author: String,
    pub message: String,
    /// Paths changed by the commit, relative to the repository root.
    pub files: Vec<String>,
}

/// A commit's diff against its parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDiff {
    pub commit: String,
    pub file: Option<String>,
    /// Unified diff text (`diff --git` style headers, `@@` hunks).
    pub diff: String,
}

/// Problems of one file of the configuration repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileProblems {
    /// Repository-relative path.
    pub file: String,
    pub problems: Vec<Problem>,
}

/// Edits made outside Accord (by hand, with git or another tool) that the
/// backend found and committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutsideEdit {
    /// The commit recording them.
    pub commit: String,
    /// The files added, changed or removed.
    pub files: Vec<String>,
    /// Problems of those files and of the files depending on them.
    pub problems: Vec<FileProblems>,
}

/// The repository as a whole, for the "problems elsewhere" banner.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConfigStatus {
    /// Every file with problems (invalid plans are not selectable).
    pub problems: Vec<FileProblems>,
    /// Outside edits committed recently (newest last).
    pub outside_edits: Vec<OutsideEdit>,
}
