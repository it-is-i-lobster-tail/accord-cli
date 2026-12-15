//! The selector (`selector.yaml`): which plan runs, at which difficulty,
//! with which phases skipped.

use std::collections::BTreeMap;
use std::path::Path;

use accord_core::json::null_default;
use serde::{Deserialize, Serialize};

use crate::enums::{Confirm, Difficulty, SelectionSource, SelectorMode};
use crate::error::{PlanError, Problem, Result};
use crate::files;
use crate::library::PlanLibrary;
use crate::resolve::{ResolvedProfile, Selection, skip_problems};
use crate::spec::ProfilePick;
use crate::validate::ValidationContext;

/// The selector file format version this crate understands.
pub const SELECTOR_VERSION: u32 = 1;

/// The plan used when nothing else chooses one.
pub const DEFAULT_PLAN: &str = "full";

/// The profile of the selector agent when `selector.yaml` names none. The
/// default configuration has no cheap/fast profile, so this is `claude`.
pub const DEFAULT_SELECTOR_PROFILE: &str = "claude";

/// The selector configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectorSpec {
    /// File format version; must be [`SELECTOR_VERSION`].
    pub version: u32,
    /// How the plan is chosen (default `fixed`).
    #[serde(default)]
    pub mode: SelectorMode,
    /// Plan used when no rule names one (default `full`).
    #[serde(default = "default_plan")]
    pub default_plan: String,
    /// Difficulty used when nobody reports one (default `medium`).
    #[serde(default)]
    pub default_difficulty: Difficulty,
    /// The selector agent (mode `agent`).
    #[serde(default)]
    pub agent: SelectorAgent,
    /// When the user confirms the selection (default `never`).
    #[serde(default)]
    pub confirm: Confirm,
    /// `false`: every agent uses its `default` profile (default `true`).
    #[serde(default = "yes")]
    pub agent_levels: bool,
    /// The selector agent may skip phases marked optional (default `true`).
    #[serde(default = "yes")]
    pub may_skip_optional: bool,
    /// Difficulty → plan and skips.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub rules: BTreeMap<Difficulty, SelectorRule>,
}

fn default_plan() -> String {
    DEFAULT_PLAN.to_owned()
}

fn yes() -> bool {
    true
}

/// The selector agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectorAgent {
    /// Its profile (a name, a list, or `ask`); default
    /// [`DEFAULT_SELECTOR_PROFILE`].
    #[serde(default = "default_selector_profile")]
    pub profile: ProfilePick,
    /// Appended to the built-in selector instructions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
}

fn default_selector_profile() -> ProfilePick {
    ProfilePick::Name(DEFAULT_SELECTOR_PROFILE.to_owned())
}

impl Default for SelectorAgent {
    fn default() -> Self {
        SelectorAgent {
            profile: default_selector_profile(),
            instructions: String::new(),
        }
    }
}

impl SelectorAgent {
    /// The agent's profile in resolved form.
    pub fn resolved_profile(&self) -> ResolvedProfile {
        ResolvedProfile::from_pick(&self.profile)
    }
}

/// What one difficulty maps to.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectorRule {
    /// The plan; `None` = the selector's `default_plan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Phase ids skipped (any phase of the plan, not only optional ones).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub skip: Vec<String>,
}

impl Default for SelectorSpec {
    /// The behaviour without `selector.yaml`: mode `fixed`, plan `full`,
    /// difficulty `medium`, no rules.
    fn default() -> Self {
        SelectorSpec {
            version: SELECTOR_VERSION,
            mode: SelectorMode::Fixed,
            default_plan: default_plan(),
            default_difficulty: Difficulty::Medium,
            agent: SelectorAgent::default(),
            confirm: Confirm::Never,
            agent_levels: true,
            may_skip_optional: true,
            rules: BTreeMap::new(),
        }
    }
}

/// A partial selector, as given per project in `projects.yaml`: every
/// field optional; `rules` are merged per difficulty (a project's rule for
/// a difficulty replaces the selector's rule for it).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectorOverride {
    /// Overrides `mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SelectorMode>,
    /// Overrides `default_plan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_plan: Option<String>,
    /// Overrides `default_difficulty`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_difficulty: Option<Difficulty>,
    /// Overrides fields of `agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<SelectorAgentOverride>,
    /// Overrides `confirm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<Confirm>,
    /// Overrides `agent_levels`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_levels: Option<bool>,
    /// Overrides `may_skip_optional`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub may_skip_optional: Option<bool>,
    /// Rules replacing the selector's rule for the same difficulty.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub rules: BTreeMap<Difficulty, SelectorRule>,
}

/// A partial selector agent.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectorAgentOverride {
    /// Overrides `agent.profile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfilePick>,
    /// Overrides `agent.instructions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

impl SelectorSpec {
    /// Parses `selector.yaml` (not validated; see [`SelectorSpec::validate`]).
    pub fn from_yaml(text: &str) -> Result<SelectorSpec> {
        crate::yaml::decode(text).map_err(|p| PlanError::invalid("selector", vec![p]))
    }

    /// Reads `<config>/selector.yaml`, or [`SelectorSpec::default`] when it
    /// does not exist.
    pub fn load(config_dir: &Path) -> Result<SelectorSpec> {
        let path = files::selector_path(config_dir);
        match files::read_optional(&path)? {
            None => Ok(SelectorSpec::default()),
            Some(text) => crate::yaml::decode(&text)
                .map_err(|p| PlanError::invalid(path.display().to_string(), vec![p])),
        }
    }

    /// This selector with `ov` applied.
    #[must_use]
    pub fn merged(&self, ov: &SelectorOverride) -> SelectorSpec {
        let mut s = self.clone();
        if let Some(m) = ov.mode {
            s.mode = m;
        }
        if let Some(p) = &ov.default_plan {
            s.default_plan = p.clone();
        }
        if let Some(d) = ov.default_difficulty {
            s.default_difficulty = d;
        }
        if let Some(a) = &ov.agent {
            if let Some(p) = &a.profile {
                s.agent.profile = p.clone();
            }
            if let Some(i) = &a.instructions {
                s.agent.instructions = i.clone();
            }
        }
        if let Some(c) = ov.confirm {
            s.confirm = c;
        }
        if let Some(b) = ov.agent_levels {
            s.agent_levels = b;
        }
        if let Some(b) = ov.may_skip_optional {
            s.may_skip_optional = b;
        }
        for (d, r) in &ov.rules {
            s.rules.insert(*d, r.clone());
        }
        s
    }

    /// The plan and skips the rules give for `difficulty`.
    pub fn rule_for(&self, difficulty: Difficulty) -> (&str, &[String]) {
        match self.rules.get(&difficulty) {
            Some(r) => (
                r.plan.as_deref().unwrap_or(&self.default_plan),
                r.skip.as_slice(),
            ),
            None => (self.default_plan.as_str(), &[]),
        }
    }

    /// Maps a difficulty (the selector agent's report, or `None` for the
    /// default difficulty) and the optional phases the agent asked to skip
    /// to a [`Selection`]: the rules give plan and skips. Whether the agent
    /// skips are allowed (`may_skip_optional`, phases marked `optional`) is
    /// checked by [`crate::resolve`].
    ///
    /// The source is `selector_agent` when a difficulty is given, else
    /// `rule` when a rule exists for the default difficulty, else
    /// `default`.
    pub fn apply(&self, difficulty: Option<Difficulty>, agent_skips: &[String]) -> Selection {
        let d = difficulty.unwrap_or(self.default_difficulty);
        let (plan, skip) = self.rule_for(d);
        let source = if difficulty.is_some() {
            SelectionSource::SelectorAgent
        } else if self.rules.contains_key(&d) {
            SelectionSource::Rule
        } else {
            SelectionSource::Default
        };
        Selection {
            plan: Some(plan.to_owned()),
            difficulty: Some(d),
            skip_phases: Some(skip.to_vec()),
            agent_skips: agent_skips.to_vec(),
            source,
        }
    }

    /// Every problem of the selector against the plans of `library` and
    /// the profiles of `ctx`.
    pub fn validate(&self, library: &PlanLibrary, ctx: &dyn ValidationContext) -> Vec<Problem> {
        let mut out = Vec::new();
        if self.version != SELECTOR_VERSION {
            out.push(Problem::new(
                "version",
                format!(
                    "unknown version {} (supported: {SELECTOR_VERSION})",
                    self.version
                ),
            ));
        }
        if let Err(p) = library.lookup(&self.default_plan) {
            out.push(Problem::new("default_plan", p.to_string()));
        }
        for (d, rule) in &self.rules {
            let base = format!("rules.{d}");
            let plan = rule.plan.as_deref().unwrap_or(&self.default_plan);
            match library.lookup(plan) {
                Ok(spec) => out.extend(skip_problems(spec, &rule.skip, &format!("{base}.skip"))),
                Err(e) => {
                    if rule.plan.is_some() {
                        out.push(Problem::new(format!("{base}.plan"), e.to_string()));
                    }
                }
            }
        }
        check_selector_profile(&self.agent.profile, ctx, "agent.profile", &mut out);
        out
    }
}

pub(crate) fn check_selector_profile(
    pick: &ProfilePick,
    ctx: &dyn ValidationContext,
    path: &str,
    out: &mut Vec<Problem>,
) {
    let names = pick.names();
    if matches!(pick, ProfilePick::OneOf(v) if v.is_empty()) {
        out.push(Problem::new(path, "empty profile list"));
    }
    for (i, n) in names.iter().enumerate() {
        if ctx.profile_exists(n).is_none() {
            let p = if matches!(pick, ProfilePick::OneOf(_)) {
                format!("{path}[{i}]")
            } else {
                path.to_owned()
            };
            out.push(Problem::new(
                p,
                format!("profile {n:?} does not exist in config.json"),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::tests::ctx;

    #[test]
    fn defaults() {
        let s = SelectorSpec::from_yaml("version: 1\n").unwrap();
        assert_eq!(s, SelectorSpec::default());
        assert_eq!(s.mode, SelectorMode::Fixed);
        assert_eq!(s.default_plan, "full");
        assert_eq!(s.default_difficulty, Difficulty::Medium);
        assert_eq!(
            s.agent.resolved_profile(),
            ResolvedProfile::Fixed("claude".into())
        );
    }

    #[test]
    fn missing_file_is_default() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            SelectorSpec::load(d.path()).unwrap(),
            SelectorSpec::default()
        );
        std::fs::write(d.path().join("selector.yaml"), "version: 1\nmode: ask\n").unwrap();
        assert_eq!(
            SelectorSpec::load(d.path()).unwrap().mode,
            SelectorMode::Ask
        );
        std::fs::write(d.path().join("selector.yaml"), "version: 1\nmood: ask\n").unwrap();
        let e = SelectorSpec::load(d.path()).unwrap_err();
        assert_eq!(e.problems()[0].path, "mood");
    }

    #[test]
    fn unknown_fields_in_rules() {
        let e = SelectorSpec::from_yaml("version: 1\nrules:\n  small: {plan: quick, skp: [x]}\n")
            .unwrap_err();
        assert_eq!(e.problems()[0].path, "rules.small.skp");
        let e = SelectorSpec::from_yaml("version: 1\nrules:\n  huge: {plan: quick}\n").unwrap_err();
        assert!(e.problems()[0].message.contains("difficulty"), "{e}");
    }

    #[test]
    fn apply_uses_rules() {
        let s = SelectorSpec::from_yaml(crate::builtin::SELECTOR_EXAMPLE).unwrap();
        let sel = s.apply(Some(Difficulty::Trivial), &[]);
        assert_eq!(sel.plan.as_deref(), Some("quick"));
        assert_eq!(sel.source, SelectionSource::SelectorAgent);
        let sel = s.apply(None, &[]);
        assert_eq!(sel.plan.as_deref(), Some("full"));
        assert_eq!(sel.difficulty, Some(Difficulty::Medium));
        // The example keeps today's behaviour: full, nothing skipped.
        assert_eq!(sel.skip_phases, Some(vec![]));
        assert_eq!(sel.source, SelectionSource::Rule);
        let sel = SelectorSpec::default().apply(None, &[]);
        assert_eq!(sel.source, SelectionSource::Default);
        assert_eq!(sel.skip_phases, Some(vec![]));
    }

    #[test]
    fn merge() {
        let base = SelectorSpec::from_yaml(crate::builtin::SELECTOR_EXAMPLE).unwrap();
        let ov = SelectorOverride {
            mode: Some(SelectorMode::Agent),
            agent: Some(SelectorAgentOverride {
                instructions: Some("x".into()),
                profile: None,
            }),
            rules: BTreeMap::from([(
                Difficulty::Large,
                SelectorRule {
                    plan: Some("standard".into()),
                    skip: vec![],
                },
            )]),
            ..Default::default()
        };
        let m = base.merged(&ov);
        assert_eq!(m.mode, SelectorMode::Agent);
        assert_eq!(m.agent.instructions, "x");
        assert_eq!(m.agent.profile, base.agent.profile);
        assert_eq!(m.rule_for(Difficulty::Large).0, "standard");
        assert_eq!(m.rule_for(Difficulty::Trivial).0, "quick");
        assert_eq!(m.default_plan, base.default_plan);
    }

    #[test]
    fn validation() {
        let lib = PlanLibrary::builtin(&ctx());
        let s = SelectorSpec::from_yaml(crate::builtin::SELECTOR_EXAMPLE).unwrap();
        assert_eq!(s.validate(&lib, &ctx()), vec![]);
        let s = SelectorSpec::from_yaml(
            "version: 2\ndefault_plan: nope\nagent: {profile: claude-fast}\nrules:\n  trivial: {plan: gone}\n  small: {plan: quick, skip: [design]}\n  medium: {plan: standard, skip: [implement]}\n  large: {skip: [research]}\n",
        )
        .unwrap();
        let ps = s.validate(&lib, &ctx());
        let paths: Vec<&str> = ps.iter().map(|p| p.path.as_str()).collect();
        assert!(paths.contains(&"version"), "{ps:?}");
        assert!(paths.contains(&"default_plan"), "{ps:?}");
        assert!(paths.contains(&"agent.profile"), "{ps:?}");
        assert!(paths.contains(&"rules.trivial.plan"), "{ps:?}");
        assert!(paths.contains(&"rules.small.skip[0]"), "{ps:?}");
        assert!(paths.contains(&"rules.medium.skip"), "{ps:?}");
        // A rule without a plan uses default_plan, already reported.
        assert!(
            !paths.iter().any(|p| p.starts_with("rules.large")),
            "{ps:?}"
        );
    }
}
