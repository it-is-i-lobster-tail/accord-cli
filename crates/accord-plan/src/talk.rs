//! Who a phase may talk to (docs/PLANS.md, "Who a phase may talk to"):
//! `talk_to` entries and the `on_no_accord` escalation chain.

use std::fmt;

use accord_core::ParseEnumError;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::enums::OnNoAccord;

/// How deep a consultation chain may go (asker → consulted → consulted
/// onward …) before the user is asked instead.
pub const MAX_CONSULT_DEPTH: usize = 3;

/// The literal that names the manager in `{consult: manager}`. No phase
/// may use it as its id.
pub const MANAGER: &str = "manager";

plan_enum! {
    /// When a `talk_to` target may be consulted.
    pub enum TalkWhen("talk_to when") {
        /// Whenever the agent wants, while it works.
        Anytime = "anytime",
        /// Only as an escalation step when there is no accord.
        NoAccord = "no_accord",
    }
}

impl Default for TalkWhen {
    /// [`TalkWhen::Anytime`].
    fn default() -> Self {
        TalkWhen::Anytime
    }
}

/// A `talk_to` entry as written: `{phase: <id>, when, max}` or
/// `{human: true, when, max}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TalkToSpec {
    /// The phase whose author agent may be consulted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// `true`: the user may be asked.
    #[serde(default, skip_serializing_if = "accord_core::json::is_false")]
    pub human: bool,
    /// When (default `anytime`).
    #[serde(default)]
    pub when: TalkWhen,
    /// Consultations of this target per objective; `None` = no bound from
    /// the plan (consultation chains are still bounded, see
    /// [`MAX_CONSULT_DEPTH`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

impl TalkToSpec {
    /// The target, when exactly one of `phase` / `human: true` is given.
    pub fn target(&self) -> Option<TalkTarget> {
        match (&self.phase, self.human) {
            (Some(p), false) => Some(TalkTarget::Phase(p.clone())),
            (None, true) => Some(TalkTarget::Human),
            _ => None,
        }
    }
}

/// Who a `talk_to` entry reaches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TalkTarget {
    /// The author agent of this phase (by id).
    Phase(String),
    /// The user.
    Human,
}

impl fmt::Display for TalkTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TalkTarget::Phase(p) => write!(f, "phase {p}"),
            TalkTarget::Human => f.write_str("the user"),
        }
    }
}

/// A resolved `talk_to` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedTalkTo {
    /// Who may be consulted.
    pub target: TalkTarget,
    /// When.
    pub when: TalkWhen,
    /// Consultations of this target per objective (`None` = no bound from
    /// the plan).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// Who `{consult: …}` asks for a ruling.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ConsultTarget {
    /// The author agent of this phase.
    Phase(String),
    /// The objective's manager (needs the `rule_disputes` ability).
    Manager,
}

impl ConsultTarget {
    /// The phase id, if this names a phase.
    pub fn phase(&self) -> Option<&str> {
        match self {
            ConsultTarget::Phase(p) => Some(p),
            ConsultTarget::Manager => None,
        }
    }

    fn as_str(&self) -> &str {
        match self {
            ConsultTarget::Phase(p) => p,
            ConsultTarget::Manager => MANAGER,
        }
    }
}

impl From<&str> for ConsultTarget {
    fn from(s: &str) -> Self {
        if s == MANAGER {
            ConsultTarget::Manager
        } else {
            ConsultTarget::Phase(s.to_owned())
        }
    }
}

/// One step of an `on_no_accord` chain.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NoAccordStep {
    /// Ask a phase's author (or the manager) to rule; one more round runs.
    Consult(ConsultTarget),
    /// Ask the user (terminal).
    AskHuman,
    /// Accept the author's latest result (terminal).
    Accept,
    /// Fail the objective (terminal).
    Fail,
}

impl NoAccordStep {
    /// Whether the chain ends here.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, NoAccordStep::Consult(_))
    }

    /// The terminal step as the old single-value setting (`None` for a
    /// consult step).
    pub fn terminal(&self) -> Option<OnNoAccord> {
        match self {
            NoAccordStep::Consult(_) => None,
            NoAccordStep::AskHuman => Some(OnNoAccord::AskHuman),
            NoAccordStep::Accept => Some(OnNoAccord::Accept),
            NoAccordStep::Fail => Some(OnNoAccord::Fail),
        }
    }

    /// The phase a consult step names.
    pub fn consulted_phase(&self) -> Option<&str> {
        match self {
            NoAccordStep::Consult(t) => t.phase(),
            _ => None,
        }
    }
}

impl From<OnNoAccord> for NoAccordStep {
    fn from(v: OnNoAccord) -> Self {
        match v {
            OnNoAccord::AskHuman => NoAccordStep::AskHuman,
            OnNoAccord::Accept => NoAccordStep::Accept,
            OnNoAccord::Fail => NoAccordStep::Fail,
        }
    }
}

impl fmt::Display for NoAccordStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoAccordStep::Consult(t) => write!(f, "consult {}", t.as_str()),
            other => f.write_str(other.terminal().map_or("", OnNoAccord::as_str)),
        }
    }
}

impl Serialize for NoAccordStep {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            NoAccordStep::Consult(t) => {
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry("consult", t.as_str())?;
                m.end()
            }
            other => s.serialize_str(other.terminal().map_or("", OnNoAccord::as_str)),
        }
    }
}

struct StepVisitor;

impl<'de> Visitor<'de> for StepVisitor {
    type Value = NoAccordStep;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ask_human, accept, fail or {consult: <phase id>|manager}")
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        v.parse::<OnNoAccord>()
            .map(NoAccordStep::from)
            .map_err(|e| E::custom(format!("{e}, or {{consult: <phase id>|manager}}")))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let Some(key) = map.next_key::<String>()? else {
            return Err(de::Error::custom(
                "empty step; expected {consult: <phase id>|manager}",
            ));
        };
        if key != "consult" {
            return Err(de::Error::unknown_field(&key, &["consult"]));
        }
        let target: String = map.next_value()?;
        if let Some(extra) = map.next_key::<String>()? {
            return Err(de::Error::unknown_field(&extra, &["consult"]));
        }
        Ok(NoAccordStep::Consult(ConsultTarget::from(target.as_str())))
    }
}

impl<'de> Deserialize<'de> for NoAccordStep {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StepVisitor)
    }
}

/// An `on_no_accord` setting: an ordered list of steps. A single value
/// (`ask_human`, `{consult: design}`) is a one-step list. Serialised as the
/// single value when it is one terminal step (so plans and stored resolved
/// plans written before chains read and hash as before), else as a list.
///
/// As written a chain may lack a terminal step; [`NoAccordChain::normalized`]
/// appends the implicit final `ask_human`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NoAccordChain(pub Vec<NoAccordStep>);

impl Default for NoAccordChain {
    /// `[ask_human]`.
    fn default() -> Self {
        NoAccordChain(vec![NoAccordStep::AskHuman])
    }
}

impl From<OnNoAccord> for NoAccordChain {
    fn from(v: OnNoAccord) -> Self {
        NoAccordChain(vec![v.into()])
    }
}

impl NoAccordChain {
    /// The steps.
    pub fn steps(&self) -> &[NoAccordStep] {
        &self.0
    }

    /// The chain with the implicit final `ask_human` when it does not end
    /// in a terminal step (an empty chain becomes `[ask_human]`).
    #[must_use]
    pub fn normalized(&self) -> NoAccordChain {
        let mut v = self.0.clone();
        if v.last().is_none_or(|s| !s.is_terminal()) {
            v.push(NoAccordStep::AskHuman);
        }
        NoAccordChain(v)
    }

    /// The terminal step as the old single-value setting: the first
    /// terminal step (`ask_human` when there is none). What an engine that
    /// does not run consultations does.
    pub fn terminal(&self) -> OnNoAccord {
        self.0
            .iter()
            .find_map(NoAccordStep::terminal)
            .unwrap_or(OnNoAccord::AskHuman)
    }

    /// The phases consulted, in order.
    pub fn consulted_phases(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter_map(NoAccordStep::consulted_phase)
    }

    /// Whether a step consults the manager.
    pub fn consults_manager(&self) -> bool {
        self.0
            .contains(&NoAccordStep::Consult(ConsultTarget::Manager))
    }

    /// The chain an objective actually runs: steps that consult a phase
    /// for which `present` is false (skipped for this objective), or the
    /// manager when `manager` is false (disabled or without
    /// `rule_disputes`), are passed over; the result is normalised.
    #[must_use]
    pub fn effective(&self, present: impl Fn(&str) -> bool, manager: bool) -> NoAccordChain {
        NoAccordChain(
            self.0
                .iter()
                .filter(|s| match s {
                    NoAccordStep::Consult(ConsultTarget::Phase(p)) => present(p),
                    NoAccordStep::Consult(ConsultTarget::Manager) => manager,
                    _ => true,
                })
                .cloned()
                .collect(),
        )
        .normalized()
    }
}

impl fmt::Display for NoAccordChain {
    /// The steps joined with `, ` (`consult design, ask_human`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        f.write_str(&parts.join(", "))
    }
}

impl Serialize for NoAccordChain {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0.as_slice() {
            [one] if one.is_terminal() => one.serialize(s),
            steps => steps.serialize(s),
        }
    }
}

struct ChainVisitor;

impl<'de> Visitor<'de> for ChainVisitor {
    type Value = NoAccordChain;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "ask_human, accept, fail, {consult: <phase id>|manager}, or a list of those steps",
        )
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        StepVisitor.visit_str(v).map(|s| NoAccordChain(vec![s]))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        StepVisitor.visit_map(map).map(|s| NoAccordChain(vec![s]))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut v = Vec::new();
        while let Some(s) = seq.next_element::<NoAccordStep>()? {
            v.push(s);
        }
        Ok(NoAccordChain(v))
    }
}

impl<'de> Deserialize<'de> for NoAccordChain {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(ChainVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_forms_round_trip() {
        let c: NoAccordChain = serde_json::from_str("\"fail\"").unwrap();
        assert_eq!(c, NoAccordChain(vec![NoAccordStep::Fail]));
        assert_eq!(serde_json::to_string(&c).unwrap(), "\"fail\"");
        let c: NoAccordChain =
            serde_json::from_str(r#"[{"consult":"design"},{"consult":"manager"},"ask_human"]"#)
                .unwrap();
        assert_eq!(
            c.0,
            vec![
                NoAccordStep::Consult(ConsultTarget::Phase("design".into())),
                NoAccordStep::Consult(ConsultTarget::Manager),
                NoAccordStep::AskHuman
            ]
        );
        assert_eq!(
            serde_json::to_string(&c).unwrap(),
            r#"[{"consult":"design"},{"consult":"manager"},"ask_human"]"#
        );
        assert_eq!(c.to_string(), "consult design, consult manager, ask_human");
        let c: NoAccordChain = serde_json::from_str(r#"{"consult":"design"}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&c).unwrap(),
            r#"[{"consult":"design"}]"#
        );
        assert!(serde_json::from_str::<NoAccordChain>("\"maybe\"").is_err());
        assert!(serde_json::from_str::<NoAccordChain>(r#"{"ask":"x"}"#).is_err());
        assert!(serde_json::from_str::<NoAccordChain>(r#"{"consult":"x","y":1}"#).is_err());
    }

    #[test]
    fn normalisation_terminal_and_effective() {
        let design = NoAccordStep::Consult(ConsultTarget::Phase("design".into()));
        let c = NoAccordChain(vec![design.clone()]);
        assert_eq!(
            c.normalized().0,
            vec![design.clone(), NoAccordStep::AskHuman]
        );
        assert_eq!(NoAccordChain(vec![]).normalized(), NoAccordChain::default());
        assert_eq!(c.terminal(), OnNoAccord::AskHuman);
        let c = NoAccordChain(vec![design.clone(), NoAccordStep::Accept]);
        assert_eq!(c.terminal(), OnNoAccord::Accept);
        assert_eq!(c.normalized(), c);
        let c = NoAccordChain(vec![
            design.clone(),
            NoAccordStep::Consult(ConsultTarget::Manager),
            NoAccordStep::Fail,
        ]);
        assert_eq!(
            c.effective(|p| p != "design", false).0,
            vec![NoAccordStep::Fail]
        );
        assert_eq!(c.effective(|_| true, true), c);
        assert_eq!(c.consulted_phases().collect::<Vec<_>>(), ["design"]);
        assert!(c.consults_manager());
    }
}
