//! The objective's manager (docs/PLANS.md, "Manager"): the `manager:`
//! block, its abilities and hard limits, and the built-in default agent.

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::resolve::{ResolvedAgent, ResolvedProfile};
use crate::spec::{AgentSpec, ProfileChoice, ProfilePick};

/// Manager model runs per objective when the plan does not say.
pub const DEFAULT_MANAGER_MAX_TURNS: u32 = 200;
/// The name the built-in default manager agent is resolved under.
pub const DEFAULT_MANAGER_AGENT: &str = "manager";
/// The profile of the built-in default manager agent (a profile of the
/// default `config.json`). Not checked against the configuration: a
/// manager that cannot run never blocks anything.
pub const DEFAULT_MANAGER_PROFILE: &str = "claude";

/// The instructions of the built-in default manager agent.
pub const DEFAULT_MANAGER_INSTRUCTIONS: &str = "You are the objective's manager: the single point of contact between the user and the working agents. Answer from the board (records, jobs, evidence, findings, open requests, history) and say what each answer is based on. Pass requests for the user on faithfully. Never approve, accept, change criteria or plans, record evidence or write to a repository.";

/// The built-in default manager agent: profile
/// [`DEFAULT_MANAGER_PROFILE`], instructions
/// [`DEFAULT_MANAGER_INSTRUCTIONS`], no extra tools, no network.
pub fn default_manager_agent() -> AgentSpec {
    AgentSpec {
        description: "Built-in manager: human-in-the-loop communication.".to_owned(),
        instructions: DEFAULT_MANAGER_INSTRUCTIONS.to_owned(),
        profile: ProfileChoice::Pick(ProfilePick::Name(DEFAULT_MANAGER_PROFILE.to_owned())),
        tools: Vec::new(),
        tools_deny: Vec::new(),
        skills: Vec::new(),
        skill_mode: None,
        network: false,
    }
}

/// What a plan may let the manager do beyond the thin default. The set is
/// closed: the hard limits (overriding a failing check, accepting an
/// exception or the objective, changing criteria or plans, re-planning,
/// recording evidence, standing in for a checker, writing to a repository)
/// cannot be written at all.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ability {
    /// Rewrite items for the user with context; merge and order them.
    AddContext,
    /// Answer an agent when the record already settles the question.
    AnswerFromRecord,
    /// Write a status report when each phase finishes.
    Digest,
    /// Send non-binding guidance to working agents.
    Guide,
    /// Be named in `on_no_accord` as `{consult: manager}`.
    RuleDisputes,
    /// Agree an interface request for the current objective.
    ApproveInterfaces,
    /// Give the approval `human` requires on these phases.
    ApprovePhases(Vec<String>),
}

impl Ability {
    /// The simple abilities' names, in declaration order.
    pub const NAMES: &'static [&'static str] = &[
        "add_context",
        "answer_from_record",
        "digest",
        "guide",
        "rule_disputes",
        "approve_interfaces",
    ];

    /// The ability's name (`approve_phases` for [`Ability::ApprovePhases`]).
    pub fn name(&self) -> &'static str {
        match self {
            Ability::AddContext => "add_context",
            Ability::AnswerFromRecord => "answer_from_record",
            Ability::Digest => "digest",
            Ability::Guide => "guide",
            Ability::RuleDisputes => "rule_disputes",
            Ability::ApproveInterfaces => "approve_interfaces",
            Ability::ApprovePhases(_) => "approve_phases",
        }
    }

    fn simple(name: &str) -> Option<Ability> {
        Some(match name {
            "add_context" => Ability::AddContext,
            "answer_from_record" => Ability::AnswerFromRecord,
            "digest" => Ability::Digest,
            "guide" => Ability::Guide,
            "rule_disputes" => Ability::RuleDisputes,
            "approve_interfaces" => Ability::ApproveInterfaces,
            _ => return None,
        })
    }
}

/// Requests a plan might make that are beyond the manager's hard limits,
/// with the message given when a plan asks for one.
pub const HARD_LIMITS: &[(&str, &str)] = &[
    ("override_checks", "override a failing check"),
    ("accept_exceptions", "accept an exception"),
    ("change_criteria", "add, change or remove a criterion"),
    ("accept_objective", "accept the objective"),
    ("change_plan", "change or save a plan"),
    ("save_plan", "change or save a plan"),
    ("replan", "re-plan"),
    ("record_evidence", "record evidence"),
    ("approve", "stand in for the checker a plan names"),
    ("check", "stand in for the checker a plan names"),
    ("write", "write to a repository"),
];

fn unknown_ability(name: &str) -> String {
    match HARD_LIMITS.iter().find(|(n, _)| *n == name) {
        Some((_, what)) => {
            format!(
                "manager ability {name:?} is refused: the manager can never {what}, whatever the plan says (hard limit)"
            )
        }
        None => format!(
            "unknown manager ability {name:?}; expected one of {}, or {{approve_phases: [ids]}}",
            Ability::NAMES.join(", ")
        ),
    }
}

impl fmt::Display for Ability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ability::ApprovePhases(ids) => write!(f, "approve_phases [{}]", ids.join(", ")),
            other => f.write_str(other.name()),
        }
    }
}

impl Serialize for Ability {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Ability::ApprovePhases(ids) => {
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry("approve_phases", ids)?;
                m.end()
            }
            other => s.serialize_str(other.name()),
        }
    }
}

impl<'de> Deserialize<'de> for Ability {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ability;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an ability name or {approve_phases: [ids]}")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v == "approve_phases" {
                    return Err(E::custom(
                        "approve_phases needs the phases: {approve_phases: [ids]}",
                    ));
                }
                Ability::simple(v).ok_or_else(|| E::custom(unknown_ability(v)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(de::Error::custom("empty ability"));
                };
                if key != "approve_phases" {
                    return Err(de::Error::custom(if Ability::simple(&key).is_some() {
                        format!("{key} takes no value; write it as a plain name")
                    } else {
                        unknown_ability(&key)
                    }));
                }
                let ids: Vec<String> = map.next_value()?;
                if let Some(extra) = map.next_key::<String>()? {
                    return Err(de::Error::unknown_field(&extra, &["approve_phases"]));
                }
                Ok(Ability::ApprovePhases(ids))
            }
        }
        d.deserialize_any(V)
    }
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

/// The `manager:` block as written. Absent = the thin default manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerSpec {
    /// `false`: no manager; requests go straight to the user.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// An entry of `agents`; `None` = [`default_manager_agent`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Abilities beyond the thin default.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "accord_core::json::null_default"
    )]
    pub can: Vec<Ability>,
    /// Manager model runs per objective (default
    /// [`DEFAULT_MANAGER_MAX_TURNS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
}

impl Default for ManagerSpec {
    fn default() -> Self {
        ManagerSpec {
            enabled: true,
            agent: None,
            can: Vec::new(),
            max_turns: None,
        }
    }
}

impl ManagerSpec {
    /// Whether the (enabled) manager has `ability` (for `approve_phases`,
    /// any phase list).
    pub fn has(&self, name: &str) -> bool {
        self.enabled && self.can.iter().any(|a| a.name() == name)
    }
}

/// The manager of a resolved plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedManager {
    /// Whether there is a manager.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The agent it runs as when it uses a model (`None` when disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<ResolvedAgent>,
    /// Whether `agent` is the built-in default.
    #[serde(default)]
    pub default_agent: bool,
    /// Abilities beyond the thin default (empty = thin).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub can: Vec<Ability>,
    /// Manager model runs per objective.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
}

fn default_max_turns() -> u32 {
    DEFAULT_MANAGER_MAX_TURNS
}

impl Default for ResolvedManager {
    /// The thin manager with the built-in default agent (what plans that
    /// say nothing, and plans stored before managers, get).
    fn default() -> Self {
        let a = default_manager_agent();
        ResolvedManager {
            enabled: true,
            agent: Some(ResolvedAgent {
                name: DEFAULT_MANAGER_AGENT.to_owned(),
                instructions: a.instructions,
                profile: ResolvedProfile::Fixed(DEFAULT_MANAGER_PROFILE.to_owned()),
                tools: Vec::new(),
                tools_deny: Vec::new(),
                skill_mode: crate::SkillMode::Only,
                skills: Vec::new(),
                network: false,
            }),
            default_agent: true,
            can: Vec::new(),
            max_turns: DEFAULT_MANAGER_MAX_TURNS,
        }
    }
}

impl ResolvedManager {
    /// The disabled manager.
    pub fn disabled() -> ResolvedManager {
        ResolvedManager {
            enabled: false,
            agent: None,
            default_agent: false,
            can: Vec::new(),
            max_turns: 0,
        }
    }

    /// Whether the manager is enabled and has the simple ability `name`
    /// (`approve_phases` checks for any list; see
    /// [`ResolvedManager::may_approve_phase`]).
    pub fn can(&self, name: &str) -> bool {
        self.enabled && self.can.iter().any(|a| a.name() == name)
    }

    /// Whether the manager may give the approval `human` requires on phase
    /// `id`.
    pub fn may_approve_phase(&self, id: &str) -> bool {
        self.enabled
            && self.can.iter().any(|a| match a {
                Ability::ApprovePhases(ids) => ids.iter().any(|i| i == id),
                _ => false,
            })
    }

    /// Whether the thin default (no abilities).
    pub fn is_thin(&self) -> bool {
        self.can.is_empty()
    }
}
