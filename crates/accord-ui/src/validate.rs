//! Plan engine validation with the raw document and source positions required by the editor.

use std::collections::{BTreeMap, BTreeSet};

use crate::{Problem, Validation};
use accord_plan::{PlanLibrary, SelectorSpec, ValidationContext};
use serde_json::Value;

pub use accord_plan::source::locate;

pub const KINDS: &[&str] = accord_plan::PhaseKind::STRS;
pub const HANDOFF: &[&str] = accord_plan::HandoffItem::STRS;
pub const PRODUCES: &[&str] = accord_plan::Produces::STRS;
pub const ABILITIES: &[&str] = accord_plan::Ability::NAMES;

/// The profiles, skills and plan library available in the demo repository.
#[derive(Debug, Default, Clone)]
pub struct Context {
    pub profiles: BTreeMap<String, String>,
    pub skills: BTreeSet<String>,
    pub plans: PlanLibrary,
    pub selector: SelectorSpec,
}

impl ValidationContext for Context {
    fn profile_exists(&self, name: &str) -> Option<String> {
        self.profiles.get(name).cloned()
    }

    fn skill_exists(&self, name: &str) -> bool {
        self.skills.contains(name)
    }
}

/// Parse the document as written, including fields a typed decoder may reject.
pub fn parse(yaml: &str) -> Result<Value, Problem> {
    accord_plan::source::parse(yaml).map_err(|p| problem(&p, None))
}

fn problem(p: &accord_plan::Problem, yaml: Option<&str>) -> Problem {
    let mut out = Problem::new(p.path.clone(), p.message.clone());
    out.line = p.line.and_then(|l| u32::try_from(l).ok());
    out.column = p.column.and_then(|c| u32::try_from(c).ok());
    if out.line.is_none()
        && !p.path.is_empty()
        && let Some((l, c)) = yaml.and_then(|y| locate(y, &p.path))
    {
        out.line = Some(l);
        out.column = Some(c);
    }
    out
}

/// Map engine diagnostics to the wire format, adding source positions when available.
pub fn problems(ps: &[accord_plan::Problem], yaml: Option<&str>) -> Vec<Problem> {
    ps.iter().map(|p| problem(p, yaml)).collect()
}

/// Preserve editable YAML and agent order even when its typed spec is invalid.
pub fn validation(yaml: &str, ps: &[accord_plan::Problem], plan: bool) -> Validation {
    let parsed = parse(yaml).ok();
    Validation {
        agent_order: if plan && parsed.is_some() {
            agent_order(yaml)
        } else {
            None
        },
        parsed,
        problems: problems(ps, Some(yaml)),
    }
}

/// The keys of a plan's `agents` mapping in document order (`None` when
/// the YAML does not parse or `agents` is not a mapping). JSON objects in
/// this crate sort their keys, so this is how the YAML order is kept.
pub fn agent_order(yaml: &str) -> Option<Vec<String>> {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};

    struct Keys(Vec<String>);
    impl<'de> serde::Deserialize<'de> for Keys {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Keys;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a mapping")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Keys, A::Error> {
                    let mut out = Vec::new();
                    while let Some(k) = m.next_key::<String>()? {
                        m.next_value::<IgnoredAny>()?;
                        out.push(k);
                    }
                    Ok(Keys(out))
                }
            }
            d.deserialize_map(V)
        }
    }

    #[derive(serde::Deserialize)]
    struct Top {
        #[serde(default)]
        agents: Option<Keys>,
    }
    serde_saphyr::from_str::<Top>(yaml)
        .ok()?
        .agents
        .map(|k| k.0)
}

/// Validate an unsaved plan.
pub fn validate_plan(yaml: &str, ctx: &Context) -> Validation {
    validate_plan_named(yaml, ctx, None)
}

pub(crate) fn validate_plan_named(yaml: &str, ctx: &Context, name: Option<&str>) -> Validation {
    validation(
        yaml,
        &accord_plan::validate_plan_yaml(yaml, name, ctx).problems,
        true,
    )
}

/// Validate selector YAML against the current plan library.
pub fn validate_selector(yaml: &str, ctx: &Context) -> Validation {
    validation(
        yaml,
        &accord_plan::validate_selector_yaml(yaml, &ctx.plans, ctx).problems,
        false,
    )
}

/// Validate projects and their overrides against the current selector and library.
pub fn validate_projects(yaml: &str, ctx: &Context) -> Validation {
    validation(
        yaml,
        &accord_plan::validate_projects_yaml(yaml, &ctx.plans, &ctx.selector, ctx).problems,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Difficulty, PreviewLimits};

    const PLAN: &str = "version: 1\nname: x\nagents:\n  a:\n    profile: p\nphases:\n  - id: one\n    kind: implement\n    agent: a\n  - id: two\n    kind: verify\n    agent: a\n    check:\n      agent: a\n      max_rounds: 0\nacceptance: evidence\n";

    #[test]
    fn locates_paths() {
        assert_eq!(locate(PLAN, "name"), Some((2, 1)));
        assert_eq!(locate(PLAN, "agents.a.profile"), Some((5, 5)));
        assert_eq!(locate(PLAN, "phases[0]"), Some((7, 3)));
        assert_eq!(locate(PLAN, "phases[0].id"), Some((7, 5)));
        assert_eq!(locate(PLAN, "phases[1].kind"), Some((11, 5)));
        assert_eq!(locate(PLAN, "phases[1].check.max_rounds"), Some((15, 7)));
        assert_eq!(locate(PLAN, "phases[1].nope"), Some((10, 3)));
    }

    fn ctx() -> Context {
        Context {
            profiles: [("p".to_owned(), "demo".to_owned())].into(),
            ..Context::default()
        }
    }

    #[test]
    fn plan_rules() {
        let v = validate_plan(PLAN, &ctx());
        let paths: Vec<_> = v.problems.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["phases[1].check", "phases[1].check.max_rounds"]);
        assert_eq!(v.problems[0].line, Some(13));
        assert_eq!(v.problems[1].line, Some(15));
        let bad = PLAN.replace("kind: implement", "kind: research");
        let v = validate_plan(&bad, &ctx());
        assert!(
            v.problems
                .iter()
                .any(|p| p.message.contains("requires an implement phase"))
        );
    }

    #[test]
    fn agent_order_follows_the_yaml() {
        let y = "version: 1\nagents:\n  zed: {profile: p}\n  alpha:\n    profile: p\n  mid: {}\nphases: []\n";
        assert_eq!(
            agent_order(y),
            Some(vec!["zed".to_owned(), "alpha".to_owned(), "mid".to_owned()])
        );
        assert_eq!(agent_order("version: 1\n"), None);
        assert_eq!(agent_order("a: [1,\n"), None);
    }

    #[test]
    fn syntax_error_has_position() {
        let v = validate_plan("a: [1,\n", &ctx());
        assert!(v.parsed.is_none());
        assert!(v.problems[0].line.is_some());
    }

    const KINDS_PLAN: &str = "version: 1\nname: x\nacceptance: user\nkinds:\n  threats:\n    produces: document\n    instructions: list threats\n  docs:\n    produces: changes\n    instructions: write docs\nagents:\n  a:\n    profile: p\nphases:\n  - id: t\n    kind: threats\n    agent: a\n  - id: implement\n    kind: implement\n    agent: a\n    handoff: [task, t]\n  - id: d\n    kind: docs\n    agent: a\n  - id: verify\n    kind: verify\n    agent: a\n";

    fn paths(yaml: &str) -> Vec<String> {
        validate_plan(yaml, &ctx())
            .problems
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    fn resolve(yaml: &str, difficulty: Difficulty, skips: &[String]) -> crate::ResolvedPlan {
        let mut ctx = ctx();
        ctx.plans.insert(accord_plan::PlanEntry::from_yaml(
            "x",
            accord_plan::PlanOrigin::Builtin,
            yaml.to_owned(),
            &ctx,
        ));
        let entries = accord_plan::preview(&ctx.plans, &ctx.selector, "x", Some(skips)).unwrap();
        let preview = PreviewLimits {
            design: 3,
            breakdown: 3,
            review: 3,
            correction: 3,
        }
        .preview("x".to_owned(), &entries, Some(difficulty));
        assert!(preview.problems.is_empty(), "{:?}", preview.problems);
        preview.resolved.into_iter().next().unwrap()
    }

    #[test]
    fn custom_kinds() {
        assert!(paths(KINDS_PLAN).is_empty(), "{:?}", paths(KINDS_PLAN));
        // Undefined kind; built-in name; missing produces and instructions.
        // (Any earlier phase may be an input, whatever its kind.)
        let p = paths(&KINDS_PLAN.replace("kind: threats", "kind: threat"));
        assert_eq!(p, ["phases[0].kind"]);
        let p = paths(
            &KINDS_PLAN
                .replace("  docs:\n", "  verify:\n")
                .replace("kind: docs", "kind: verify"),
        );
        assert!(p.contains(&"kinds.verify".to_owned()), "{p:?}");
        let p = paths(&KINDS_PLAN.replace("    instructions: write docs\n", ""));
        assert_eq!(p, ["kinds.docs.instructions"]);
        let v = validate_plan(&KINDS_PLAN.replace("    produces: changes\n", ""), &ctx());
        assert_eq!(v.problems.len(), 1);
        assert_eq!(v.problems[0].path, "kinds.docs");
        assert!(v.problems[0].message.contains("produces"));
        // A commit must come before verify.
        let late = KINDS_PLAN.replace(
            "  - id: d\n    kind: docs\n    agent: a\n  - id: verify\n    kind: verify\n    agent: a\n",
            "  - id: verify\n    kind: verify\n    agent: a\n  - id: d\n    kind: docs\n    agent: a\n",
        );
        assert_eq!(paths(&late), ["phases[3].kind"]);
        // Handoff: earlier documents only.
        let p = paths(&KINDS_PLAN.replace("handoff: [task, t]", "handoff: [task, d]"));
        assert_eq!(p, ["phases[1].handoff[1]"]);
        let v = validate_plan(
            &KINDS_PLAN.replace("handoff: [task, t]", "handoff: [task, d]"),
            &ctx(),
        );
        assert!(
            v.problems[0].message.contains("comes later"),
            "{:?}",
            v.problems
        );
        // A changes kind alone builds what verify checks.
        let alone = KINDS_PLAN.replace(
            "  - id: implement\n    kind: implement\n    agent: a\n    handoff: [task, t]\n",
            "",
        );
        assert!(paths(&alone).is_empty(), "{:?}", paths(&alone));
        // Custom kinds may repeat; the preview says what each produces.
        let r = resolve(KINDS_PLAN, Difficulty::Medium, &[]);
        let produces: Vec<_> = r.phases.iter().map(|p| p.produces.as_deref()).collect();
        assert_eq!(produces, [Some("document"), None, Some("changes"), None]);
    }

    const FLOW: &str = "version: 1\nname: x\nacceptance: user\nagents:\n  a:\n    profile: p\n  b:\n    profile: p\nphases:\n  - id: design\n    kind: design\n    agent: a\n    outputs:\n      risk: {type: enum, values: [low, high]}\n      breaking: {type: bool}\n  - id: implement\n    kind: implement\n    agent: b\n    inputs: [objective, design.risk, design.baseline]\n    talk_to:\n      - {phase: design, when: anytime, max: 3}\n      - {human: true, when: no_accord}\n    check:\n      agent: a\n      on_no_accord: [{consult: design}, {consult: manager}, ask_human]\n    human:\n      approve: when\n      when:\n        - difficulty: [large]\n        - output: {migration: true}\n        - rounds_over: 2\n        - consulted: true\n    outputs:\n      migration: {type: bool}\n    max_interface_requests: 0\nmanager:\n  can: [digest, rule_disputes, {approve_phases: [implement]}]\n  max_turns: 50\n";

    #[test]
    fn preview_resolves_inputs_for_each_role_including_verifier_exclusions() {
        let yaml = FLOW.replace(
            "manager:\n",
            "  - id: verify\n    kind: verify\n    agent: a\nmanager:\n",
        );
        let r = resolve(&yaml, Difficulty::Medium, &[]);
        let implement = &r.phases[1];
        assert_eq!(implement.input_fields, ["design.baseline", "design.risk"]);
        let checker = &implement.check.as_ref().unwrap().input_fields;
        assert!(checker.iter().any(|field| field == "design.breaking"));
        let verify = &r.phases[2];
        assert_eq!(&verify.input_fields, checker);
        assert!(
            !verify
                .input_fields
                .iter()
                .any(|field| field.starts_with("implement."))
        );
        let with_inputs = |inputs: &str| {
            let plan = yaml.replace(
                "    kind: verify\n",
                &format!("    kind: verify\n    inputs: {inputs}\n"),
            );
            resolve(&plan, Difficulty::Medium, &[])
                .phases
                .remove(2)
                .input_fields
        };
        assert!(with_inputs("[]").is_empty());
        assert_eq!(with_inputs("[implement.head]"), ["implement.head"]);
        assert_eq!(
            with_inputs("[$defaults, implement.head]"),
            [checker.clone(), vec!["implement.head".into()]].concat()
        );
    }

    #[test]
    fn typed_data_talk_human_manager() {
        assert!(paths(FLOW).is_empty(), "{:?}", paths(FLOW));
        // A field a phase does not publish; a later phase; both spellings.
        assert_eq!(
            paths(&FLOW.replace("design.risk,", "design.nope,")),
            ["phases[1].inputs[1]"]
        );
        assert_eq!(
            paths(&FLOW.replace(
                "    inputs: [objective, design.risk, design.baseline]\n",
                "    inputs: [objective]\n    handoff: [objective]\n"
            )),
            ["phases[1].inputs"]
        );
        // Declarations.
        assert_eq!(
            paths(&FLOW.replace("{type: enum, values: [low, high]}", "{type: enum}")),
            ["phases[0].outputs.risk.values"]
        );
        assert_eq!(
            paths(&FLOW.replace("breaking: {type: bool}", "baseline: {type: bool}")),
            ["phases[0].outputs.baseline"]
        );
        assert_eq!(
            paths(&FLOW.replace(
                "migration: {type: bool}",
                "migration: {type: bool}\n      tasks: {type: text}"
            )),
            ["phases[1].outputs.tasks"]
        );
        // talk_to: itself, twice.
        assert_eq!(
            paths(&FLOW.replace(
                "{phase: design, when: anytime, max: 3}",
                "{phase: implement}"
            )),
            ["phases[1].talk_to[0].phase"]
        );
        // Chains: nothing after a terminal step; consult manager needs
        // rule_disputes.
        assert_eq!(
            paths(&FLOW.replace("{consult: manager}, ask_human]", "ask_human, fail]")),
            ["phases[1].check.on_no_accord[2]"]
        );
        assert_eq!(
            paths(&FLOW.replace("[digest, rule_disputes,", "[digest,")),
            ["phases[1].check.on_no_accord[1]"]
        );
        // human.when: undeclared output, wrong value type, conditions
        // without `when`.
        assert_eq!(
            paths(&FLOW.replace("output: {migration: true}", "output: {risk: high}")),
            ["phases[1].human.when[1].output.risk"]
        );
        assert_eq!(
            paths(&FLOW.replace("output: {migration: true}", "output: {migration: maybe}")),
            ["phases[1].human.when[1].output.migration"]
        );
        assert_eq!(
            paths(&FLOW.replace("approve: when", "approve: always")),
            ["phases[1].human.when"]
        );
        // Manager: hard limits, unknown phase, disabled with settings.
        assert_eq!(
            paths(&FLOW.replace("[digest,", "[record_evidence,")),
            ["manager.can[0]"]
        );
        assert_eq!(
            paths(&FLOW.replace("approve_phases: [implement]", "approve_phases: [ship]")),
            ["manager.can[2].approve_phases[0]"]
        );
        assert_eq!(
            paths(&FLOW.replace("manager:\n", "manager:\n  enabled: false\n")),
            ["phases[1].check.on_no_accord[1]", "manager.enabled"]
        );
        // The preview: effective chain after a skip, inputs normalised.
        let r = resolve(FLOW, Difficulty::Large, &["design".to_owned()]);
        let imp = &r.phases[0];
        let check = imp.check.as_ref().unwrap();
        assert_eq!(check.on_no_accord, "consult manager, ask_human");
        assert_eq!(check.no_accord.passed_over[0].label(), "consult design");
        assert_eq!(imp.inputs.as_deref(), Some(&["objective".to_owned()][..]));
        assert_eq!(imp.talk_to.len(), 1);
        assert_eq!(imp.questions, "forbidden");
        assert_eq!(imp.human.approve, "when");
        assert!(imp.human.manager_approves);
        assert_eq!(imp.max_interface_requests, 0);
        assert_eq!(imp.outputs.scope, "task");
        assert!(imp.outputs.builtin.contains_key("head"));
        assert!(r.manager.enabled && r.manager.default_agent);
        assert_eq!(r.manager.max_turns, 50);
    }
}
