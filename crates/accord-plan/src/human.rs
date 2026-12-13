//! When a human is needed (docs/PLANS.md, "When a human is needed"):
//! `human.approve` with `when` conditions, and the pure evaluator
//! [`human_required`].

use std::collections::BTreeMap;
use std::fmt;

use accord_core::ParseEnumError;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::enums::Difficulty;
use crate::resolve::ResolvedPhase;

plan_enum! {
    /// Whether the user must approve a phase's accepted result.
    pub enum Approve("human.approve") {
        /// Never.
        Never = "never",
        /// Always.
        Always = "always",
        /// When any of the `when` conditions matches.
        When = "when",
    }
}

impl Default for Approve {
    /// [`Approve::Never`].
    fn default() -> Self {
        Approve::Never
    }
}

/// `human.approve` as written: `never | always | when`, or the boolean
/// spelling of files written before conditions (`true` = `always`, `false`
/// = `never`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApproveSetting(pub Approve);

impl Serialize for ApproveSetting {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de> Deserialize<'de> for ApproveSetting {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = ApproveSetting;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("never, always, when, or a boolean")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(ApproveSetting(if v {
                    Approve::Always
                } else {
                    Approve::Never
                }))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                v.parse().map(ApproveSetting).map_err(E::custom)
            }
        }
        d.deserialize_any(V)
    }
}

/// One `human.when` condition; the user is needed when any matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HumanCondition {
    /// The objective's difficulty is one of these.
    Difficulty(Vec<Difficulty>),
    /// Every listed output field of this phase has the given value (or
    /// one of the given values, when a list is written). Fields must be
    /// declared scalar outputs of the phase.
    Output(BTreeMap<String, Value>),
    /// The check (or verify's correction loop) needed more than this many
    /// rounds.
    RoundsOver(u32),
    /// The phase needed a consultation or a ruling (`true` only).
    Consulted(bool),
}

/// Human involvement in a phase, as written.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HumanSpec {
    /// Whether the user must approve the accepted result before the next
    /// phase.
    pub approve: ApproveSetting,
    /// `approve: when` only: the conditions, any of which requires the
    /// approval.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<HumanCondition>,
}

/// The human rule of a resolved phase.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResolvedHuman {
    /// Whether approval is required.
    #[serde(default)]
    pub approve: Approve,
    /// The conditions (`approve: when`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<HumanCondition>,
}

/// What [`human_required`] needs to know about a phase's accepted result.
#[derive(Debug, Clone, Copy)]
pub struct HumanFacts<'a> {
    /// The objective's difficulty.
    pub difficulty: Difficulty,
    /// The phase's declared outputs as submitted: one object, or an array
    /// of objects (one per task) — a condition then matches when it matches
    /// any element.
    pub outputs: &'a Value,
    /// Rounds the check (or correction loop) needed.
    pub rounds: u32,
    /// Whether the phase needed a consultation or a ruling.
    pub consulted: bool,
}

/// Whether the user must approve `phase`'s accepted result, given `facts`.
///
/// `always` → true; `never` → false; `when` → any condition matches. A
/// plan stored before conditions existed (`human_approve: true`, no
/// `human` rule) counts as `always`.
pub fn human_required(phase: &ResolvedPhase, facts: &HumanFacts<'_>) -> bool {
    if phase.human_approve {
        return true;
    }
    match phase.human.approve {
        Approve::Never => false,
        Approve::Always => true,
        Approve::When => phase.human.when.iter().any(|c| matches(c, facts)),
    }
}

fn matches(c: &HumanCondition, facts: &HumanFacts<'_>) -> bool {
    match c {
        HumanCondition::Difficulty(ds) => ds.contains(&facts.difficulty),
        HumanCondition::RoundsOver(n) => facts.rounds > *n,
        HumanCondition::Consulted(want) => *want && facts.consulted,
        HumanCondition::Output(map) => match facts.outputs {
            Value::Array(items) => items.iter().any(|o| output_matches(map, o)),
            o => output_matches(map, o),
        },
    }
}

fn output_matches(map: &BTreeMap<String, Value>, outputs: &Value) -> bool {
    map.iter().all(|(field, want)| {
        let Some(got) = outputs.get(field) else {
            return false;
        };
        match want {
            Value::Array(options) => options.iter().any(|w| same_value(w, got)),
            w => same_value(w, got),
        }
    })
}

/// Equality that treats `2` and `2.0` as the same number.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::resolve::ResolvedPlan;
    use crate::validate::tests::ctx;
    use crate::{PlanEntry, PlanLibrary, PlanOrigin, Selection, SelectionSource, SelectorSpec};

    fn plan(human: &str) -> ResolvedPlan {
        let yaml = format!(
            "version: 1\nname: h\nacceptance: none\nagents: {{a: {{profile: claude}}}}\nphases:\n  - id: implement\n    kind: implement\n    agent: a\n    check: {{agent: a}}\n    outputs:\n      risk: {{type: enum, values: [low, high, critical]}}\n      breaking: {{type: bool}}\n      score: {{type: float}}\n    human:\n{human}"
        );
        let mut lib = PlanLibrary::builtin(&ctx());
        let e = PlanEntry::from_yaml("h", PlanOrigin::Builtin, yaml, &ctx());
        assert!(e.is_valid(), "{:?}", e.problems);
        lib.insert(e);
        crate::resolve(
            &lib,
            &SelectorSpec::default(),
            &Selection {
                plan: Some("h".into()),
                source: SelectionSource::User,
                ..Selection::default()
            },
        )
        .unwrap()
    }

    fn facts(outputs: &Value) -> HumanFacts<'_> {
        HumanFacts {
            difficulty: Difficulty::Medium,
            outputs,
            rounds: 1,
            consulted: false,
        }
    }

    #[test]
    fn never_and_always() {
        let none = json!({});
        for (h, want) in [
            ("      approve: never\n", false),
            ("      approve: false\n", false),
            ("      approve: always\n", true),
            ("      approve: true\n", true),
        ] {
            let p = plan(h);
            assert_eq!(human_required(&p.phases[0], &facts(&none)), want, "{h}");
            assert_eq!(p.phases[0].human_approve, want, "{h}");
        }
    }

    #[test]
    fn when_conditions() {
        let p = plan(
            "      approve: when\n      when:\n        - difficulty: [large]\n        - output: {risk: [high, critical]}\n        - output: {breaking: true, score: 2}\n        - rounds_over: 2\n        - consulted: true\n",
        );
        let ph = &p.phases[0];
        assert!(!ph.human_approve);
        let calm = json!({"risk": "low", "breaking": false, "score": 1.0});
        let f = facts(&calm);
        assert!(!human_required(ph, &f));
        assert!(human_required(
            ph,
            &HumanFacts {
                difficulty: Difficulty::Large,
                ..f
            }
        ));
        assert!(!human_required(ph, &HumanFacts { rounds: 2, ..f }));
        assert!(human_required(ph, &HumanFacts { rounds: 3, ..f }));
        assert!(human_required(
            ph,
            &HumanFacts {
                consulted: true,
                ..f
            }
        ));
        assert!(human_required(ph, &facts(&json!({"risk": "critical"}))));
        // Every field of one output condition must match; 2 equals 2.0.
        assert!(!human_required(
            ph,
            &facts(&json!({"breaking": true, "score": 1}))
        ));
        assert!(human_required(
            ph,
            &facts(&json!({"breaking": true, "score": 2.0}))
        ));
        // Per-task outputs: any task matching is enough.
        assert!(human_required(
            ph,
            &facts(&json!([{"risk": "low"}, {"risk": "high"}]))
        ));
        assert!(!human_required(ph, &facts(&json!([{"risk": "low"}]))));
        assert!(!human_required(ph, &facts(&Value::Null)));
    }

    #[test]
    fn spec_round_trip() {
        let h: HumanSpec = crate::yaml::decode("approve: true\n").unwrap();
        assert_eq!(h.approve.0, Approve::Always);
        assert_eq!(
            serde_json::to_value(&h).unwrap(),
            json!({"approve": "always"})
        );
        let h: HumanSpec = crate::yaml::decode(
            "approve: when\nwhen:\n  - difficulty: [small, large]\n  - output: {risk: high}\n  - rounds_over: 1\n",
        )
        .unwrap();
        let j = serde_json::to_value(&h).unwrap();
        assert_eq!(j["when"][1], json!({"output": {"risk": "high"}}));
        assert_eq!(serde_json::from_value::<HumanSpec>(j).unwrap(), h);
    }
}
