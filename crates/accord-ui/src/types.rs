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
    pub human_approve: bool,
    pub handoff: Vec<String>,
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
}

/// The check of a [`ResolvedPhase`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCheck {
    pub agent: ResolvedAgent,
    pub independent_provider: bool,
    pub max_rounds: u32,
    pub on_no_accord: String,
}

/// The result of a save, delete or rollback: the commit it made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub commit: String,
}

/// Who changes the configuration and why; becomes the commit message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeNote {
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
