//! Plan file types (`plans/<name>.yaml`), exactly as written by users.
//!
//! Every struct denies unknown fields. Optional lists accept `null` as
//! empty. Defaults that belong to the scheduler (round limits when a plan
//! omits them, the handoff set of a kind, the tools of a role) are left as
//! `None` here and filled in by the engine.

use std::collections::BTreeMap;
use std::fmt;

use accord_core::json::{is_false, null_default};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::enums::{
    Acceptance, Difficulty, Handoff, OnAttemptsExhausted, PhaseKindRef, Produces, Questions,
};
use crate::error::{PlanError, Result};
use crate::fields::FieldSpec;
use crate::human::HumanSpec;
use crate::manager::ManagerSpec;
use crate::talk::{NoAccordChain, TalkToSpec};

/// Interface requests per phase and objective when neither the phase nor
/// the plan's `defaults` say.
pub const DEFAULT_MAX_INTERFACE_REQUESTS: u32 = 3;

/// The plan file format version this crate understands.
pub const PLAN_VERSION: u32 = 1;

/// An orchestration plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanSpec {
    /// File format version; must be [`PLAN_VERSION`].
    pub version: u32,
    /// Plan name; equals the file stem.
    pub name: String,
    /// One-line description, shown to apps.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// When to use this plan, shown to apps and the selector agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_when: Option<String>,
    /// How the objective completes.
    pub acceptance: Acceptance,
    /// Settings applied to every phase unless the phase overrides them.
    #[serde(default)]
    pub defaults: PlanDefaults,
    /// Phase kinds this plan defines in addition to the built-in ones;
    /// phases refer to them by name.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub kinds: BTreeMap<String, KindSpec>,
    /// Named agents; phases refer to them by name.
    #[serde(default, deserialize_with = "null_default")]
    pub agents: BTreeMap<String, AgentSpec>,
    /// Phases, in order (built-in kinds in kind order).
    #[serde(default, deserialize_with = "null_default")]
    pub phases: Vec<PhaseSpec>,
    /// The objective's manager; `None` = the thin default manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<ManagerSpec>,
}

/// Plan-wide phase defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PlanDefaults {
    /// Whether agents may ask the user (default `allowed`).
    pub questions: Questions,
    /// What happens when a job's attempts run out (default `ask_human`).
    pub on_attempts_exhausted: OnAttemptsExhausted,
    /// Interface requests per phase and objective (default
    /// [`DEFAULT_MAX_INTERFACE_REQUESTS`]; 0 turns the tool off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_interface_requests: Option<u32>,
}

/// A custom phase kind (`kinds.<name>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KindSpec {
    /// What the kind is for (shown to agents and in the editor).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// What the author produces: a document or changes (a commit).
    pub produces: Produces,
    /// What the author must do (placed in the author's prompt).
    #[serde(default)]
    pub instructions: String,
    /// What the checker must judge, when the phase has a check.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub check_instructions: String,
    /// Network access for the phase's agents (in addition to the agent's
    /// own setting).
    #[serde(default, skip_serializing_if = "is_false")]
    pub network: bool,
}

/// How the manager may supplement a phase agent's skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillMode {
    /// The manager selects skills per job.
    Auto,
    /// Use exactly the declared list, even if empty.
    #[default]
    Only,
    /// Always load the declared list and let the manager supplement it.
    Always,
}

/// A named agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    /// What the agent is for (documentation only).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Appended to the built-in instructions of the phase role.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    /// Which model profile the agent runs on.
    pub profile: ProfileChoice,
    /// Provider tools added to what the role already gets.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub tools: Vec<String>,
    /// Tools removed from what the role would otherwise get.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub tools_deny: Vec<String>,
    /// Optional override for per-job skill selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_mode: Option<SkillMode>,
    /// Accord and installed skill names.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub skills: Vec<String>,
    /// Network access (Codex sandbox setting; default off).
    #[serde(default, skip_serializing_if = "is_false")]
    pub network: bool,
}

/// One phase of a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseSpec {
    /// Unique id; used to skip the phase.
    pub id: String,
    /// What the phase produces: a built-in kind or a kind of `kinds`.
    pub kind: PhaseKindRef,
    /// The author agent.
    pub agent: String,
    /// The selector or the user may skip it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    /// What the author receives (the older name of `inputs`, still read;
    /// giving both is an error). `None` = the kind's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Vec<Handoff>>,
    /// What the author receives: built-in items, earlier phase ids and
    /// `<phase id>.<field>`. `None` = the kind's default set plus everything
    /// earlier custom phases published plus the declared outputs of earlier
    /// built-in phases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<Handoff>>,
    /// Typed fields the author must submit besides what the kind produces.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub outputs: BTreeMap<String, FieldSpec>,
    /// Phase-level provider tools for the author.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub tools: Vec<String>,
    /// Phase-level tool removals for the author.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub tools_deny: Vec<String>,
    /// The checker; absent = the author's result is accepted as submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckSpec>,
    /// Human involvement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human: Option<HumanSpec>,
    /// Which other phases (and whether the user) its agents may consult.
    /// Empty = the user if `questions` allows it, nobody else.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub talk_to: Vec<TalkToSpec>,
    /// Overrides `defaults.questions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Questions>,
    /// Overrides `defaults.on_attempts_exhausted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_attempts_exhausted: Option<OnAttemptsExhausted>,
    /// Verify only: verify → correct → verify loops; `None` = the
    /// scheduler's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_correction_rounds: Option<u32>,
    /// Verify only: what happens when corrections run out (default
    /// `ask_human`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_no_accord: Option<NoAccordChain>,
    /// Interface requests per objective; overrides
    /// `defaults.max_interface_requests` (0 turns the tool off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_interface_requests: Option<u32>,
}

/// A phase's check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    /// The checker agent.
    pub agent: String,
    /// The checker's profile must be on a different provider from the
    /// author's.
    #[serde(default, skip_serializing_if = "is_false")]
    pub independent_provider: bool,
    /// Author submissions the checker may reject; `None` = the scheduler's
    /// default for the kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    /// What happens when round `max_rounds` is rejected: a step or an
    /// ordered list of steps (default `ask_human`).
    #[serde(default)]
    pub on_no_accord: NoAccordChain,
    /// Check-level provider tools for the checker.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub tools: Vec<String>,
    /// Check-level tool removals for the checker.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub tools_deny: Vec<String>,
    /// What the checker receives (older name of `inputs`); `None` = the
    /// kind's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Vec<Handoff>>,
    /// What the checker receives; `None` = the kind's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<Handoff>>,
}

/// A profile choice that does not depend on difficulty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfilePick {
    /// One profile (`claude`).
    Name(String),
    /// A deterministic pick among these (`[codex, claude]`).
    OneOf(Vec<String>),
    /// Ask the user (`ask`).
    Ask,
}

impl ProfilePick {
    /// The profile names mentioned (empty for `Ask`).
    pub fn names(&self) -> Vec<&str> {
        match self {
            ProfilePick::Name(n) => vec![n.as_str()],
            ProfilePick::OneOf(v) => v.iter().map(String::as_str).collect(),
            ProfilePick::Ask => Vec::new(),
        }
    }
}

/// The literal that means "ask the user".
pub const PROFILE_ASK: &str = "ask";

/// An agent's `profile`: a name, a list, `ask`, or a map by difficulty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileChoice {
    /// The same choice at every difficulty.
    Pick(ProfilePick),
    /// A choice per difficulty with `default` as fallback.
    ByDifficulty(ProfileByDifficulty),
}

/// A profile map by difficulty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileByDifficulty {
    /// Used for any difficulty without an entry, and for every difficulty
    /// when the selector's `agent_levels` is false.
    pub default: ProfilePick,
    /// For `trivial` objectives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trivial: Option<ProfilePick>,
    /// For `small` objectives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub small: Option<ProfilePick>,
    /// For `medium` objectives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium: Option<ProfilePick>,
    /// For `large` objectives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub large: Option<ProfilePick>,
}

impl ProfileByDifficulty {
    /// The explicit entry for `d`, if any.
    pub fn entry(&self, d: Difficulty) -> Option<&ProfilePick> {
        match d {
            Difficulty::Trivial => self.trivial.as_ref(),
            Difficulty::Small => self.small.as_ref(),
            Difficulty::Medium => self.medium.as_ref(),
            Difficulty::Large => self.large.as_ref(),
        }
    }

    /// Every entry with its key (`default` first, then by difficulty).
    pub fn entries(&self) -> Vec<(&'static str, &ProfilePick)> {
        let mut out = vec![("default", &self.default)];
        for d in Difficulty::ALL {
            if let Some(p) = self.entry(*d) {
                out.push((d.as_str(), p));
            }
        }
        out
    }
}

impl ProfileChoice {
    /// The pick for `difficulty`; with `agent_levels` false, always the
    /// default.
    pub fn for_difficulty(&self, difficulty: Difficulty, agent_levels: bool) -> &ProfilePick {
        match self {
            ProfileChoice::Pick(p) => p,
            ProfileChoice::ByDifficulty(m) => {
                if agent_levels {
                    m.entry(difficulty).unwrap_or(&m.default)
                } else {
                    &m.default
                }
            }
        }
    }

    /// Every pick with the path suffix that locates it (`""`, `.large`).
    pub fn picks(&self) -> Vec<(String, &ProfilePick)> {
        match self {
            ProfileChoice::Pick(p) => vec![(String::new(), p)],
            ProfileChoice::ByDifficulty(m) => m
                .entries()
                .into_iter()
                .map(|(k, p)| (format!(".{k}"), p))
                .collect(),
        }
    }
}

impl From<&str> for ProfilePick {
    fn from(s: &str) -> Self {
        if s == PROFILE_ASK {
            ProfilePick::Ask
        } else {
            ProfilePick::Name(s.to_owned())
        }
    }
}

impl Serialize for ProfilePick {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            ProfilePick::Name(n) => s.serialize_str(n),
            ProfilePick::OneOf(v) => v.serialize(s),
            ProfilePick::Ask => s.serialize_str(PROFILE_ASK),
        }
    }
}

impl Serialize for ProfileChoice {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            ProfileChoice::Pick(p) => p.serialize(s),
            ProfileChoice::ByDifficulty(m) => m.serialize(s),
        }
    }
}

struct PickVisitor {
    allow_map: bool,
}

impl<'de> Visitor<'de> for PickVisitor {
    type Value = ProfileChoice;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.allow_map {
            f.write_str("a profile name, a list of profile names, \"ask\", or a map by difficulty")
        } else {
            f.write_str("a profile name, a list of profile names, or \"ask\"")
        }
    }

    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
        Ok(ProfileChoice::Pick(ProfilePick::from(v)))
    }

    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut names = Vec::new();
        while let Some(n) = seq.next_element::<String>()? {
            names.push(n);
        }
        Ok(ProfileChoice::Pick(ProfilePick::OneOf(names)))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> {
        if !self.allow_map {
            return Err(de::Error::invalid_type(de::Unexpected::Map, &self));
        }
        ProfileByDifficulty::deserialize(de::value::MapAccessDeserializer::new(map))
            .map(ProfileChoice::ByDifficulty)
    }
}

impl<'de> Deserialize<'de> for ProfilePick {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        match d.deserialize_any(PickVisitor { allow_map: false })? {
            ProfileChoice::Pick(p) => Ok(p),
            ProfileChoice::ByDifficulty(_) => Err(de::Error::custom("unexpected map")),
        }
    }
}

impl<'de> Deserialize<'de> for ProfileChoice {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(PickVisitor { allow_map: true })
    }
}

impl PlanSpec {
    /// Parses a plan file. Unknown fields, duplicate keys and type errors
    /// are reported with the field's path and the line/column. The result
    /// is not validated; call [`PlanSpec::validate`].
    pub fn from_yaml(text: &str) -> Result<PlanSpec> {
        crate::yaml::decode(text).map_err(|p| PlanError::invalid("plan", vec![p]))
    }

    /// The canonical form of the spec: its JSON serialisation (agents are
    /// sorted by name; defaults are explicit, so a field written with its
    /// default value hashes like an omitted one).
    pub fn canonical_json(&self) -> String {
        // Serialising plain structs, strings, numbers and string-keyed maps
        // cannot fail.
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The content hash: lowercase hex SHA-256 of [`PlanSpec::canonical_json`].
    pub fn content_hash(&self) -> String {
        hex::encode(Sha256::digest(self.canonical_json().as_bytes()))
    }

    /// The phase with `id`.
    pub fn phase_by_id(&self, id: &str) -> Option<&PhaseSpec> {
        self.phases.iter().find(|p| p.id == id)
    }

    /// The definition of a phase's custom kind (`None` for built-in kinds
    /// and undefined names).
    pub fn kind_of(&self, phase: &PhaseSpec) -> Option<&KindSpec> {
        phase.kind.custom().and_then(|n| self.kinds.get(n))
    }

    /// The position of the phase with `id`.
    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.phases.iter().position(|p| p.id == id)
    }

    /// The manager block in effect (the thin default when absent).
    pub fn manager_or_default(&self) -> ManagerSpec {
        self.manager.clone().unwrap_or_default()
    }

    /// The interface-request bound of `phase`: its own, else the plan
    /// default, else [`DEFAULT_MAX_INTERFACE_REQUESTS`].
    pub fn max_interface_requests(&self, phase: &PhaseSpec) -> u32 {
        phase
            .max_interface_requests
            .or(self.defaults.max_interface_requests)
            .unwrap_or(DEFAULT_MAX_INTERFACE_REQUESTS)
    }
}

impl PhaseSpec {
    /// What the author receives as written: `inputs`, else `handoff`.
    pub fn input_list(&self) -> Option<&[Handoff]> {
        self.inputs.as_deref().or(self.handoff.as_deref())
    }
}

impl CheckSpec {
    /// What the checker receives as written: `inputs`, else `handoff`.
    pub fn input_list(&self) -> Option<&[Handoff]> {
        self.inputs.as_deref().or(self.handoff.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(yaml: &str) -> std::result::Result<AgentSpec, crate::Problem> {
        crate::yaml::decode(yaml)
    }

    #[test]
    fn profile_forms() {
        let a = agent("profile: claude\n").unwrap();
        assert_eq!(
            a.profile,
            ProfileChoice::Pick(ProfilePick::Name("claude".into()))
        );
        let a = agent("profile: ask\n").unwrap();
        assert_eq!(a.profile, ProfileChoice::Pick(ProfilePick::Ask));
        let a = agent("profile: [codex, claude]\n").unwrap();
        assert_eq!(
            a.profile,
            ProfileChoice::Pick(ProfilePick::OneOf(vec!["codex".into(), "claude".into()]))
        );
        let a = agent("profile:\n  default: claude\n  large: [codex, claude]\n  trivial: ask\n")
            .unwrap();
        let ProfileChoice::ByDifficulty(m) = &a.profile else {
            panic!("want map")
        };
        assert_eq!(m.default, ProfilePick::Name("claude".into()));
        assert_eq!(m.trivial, Some(ProfilePick::Ask));
        assert_eq!(
            a.profile.for_difficulty(Difficulty::Large, true),
            &ProfilePick::OneOf(vec!["codex".into(), "claude".into()])
        );
        assert_eq!(
            a.profile.for_difficulty(Difficulty::Large, false),
            &ProfilePick::Name("claude".into())
        );
        assert_eq!(
            a.profile.for_difficulty(Difficulty::Small, true),
            &ProfilePick::Name("claude".into())
        );
    }

    #[test]
    fn profile_map_errors_have_paths() {
        let p = agent("profile:\n  default: claude\n  huge: codex\n").unwrap_err();
        assert_eq!(p.path, "profile.huge");
        assert_eq!(p.line, Some(3));
        let p = agent("profile:\n  large: codex\n").unwrap_err();
        assert!(p.message.contains("default"), "{}", p.message);
        let p = agent("profile:\n  default:\n    nested: x\n").unwrap_err();
        assert!(p.path.starts_with("profile.default"), "{}", p.path);
        let p = agent("profile: 3\n").unwrap_err();
        assert_eq!(p.path, "profile");
    }

    #[test]
    fn profile_serialises_back_to_the_same_shape() {
        for y in [
            "profile: claude\n",
            "profile: ask\n",
            "profile: [a, b]\n",
            "profile: {default: a, large: [b, c]}\n",
        ] {
            let a = agent(y).unwrap();
            let json = serde_json::to_value(&a).unwrap();
            let back: AgentSpec = serde_json::from_value(json).unwrap();
            assert_eq!(a, back, "{y}");
        }
        let a = agent("profile: ask\n").unwrap();
        assert_eq!(serde_json::to_value(&a).unwrap()["profile"], "ask");
    }

    #[test]
    fn null_lists_are_empty() {
        let a = agent("profile: claude\ntools:\nskills: ~\n").unwrap();
        assert!(a.tools.is_empty() && a.skills.is_empty());
    }
}
