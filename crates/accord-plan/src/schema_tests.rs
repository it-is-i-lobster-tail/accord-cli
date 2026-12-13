//! The JSON Schemas agree with the Rust types and accept the built-ins.

use serde_json::Value;

use crate::*;

fn validator(schema: &str) -> jsonschema::Validator {
    let v: Value = serde_json::from_str(schema).unwrap();
    jsonschema::validator_for(&v).unwrap()
}

fn yaml_value(text: &str) -> Value {
    serde_saphyr::from_str(text).unwrap()
}

fn assert_valid(schema: &jsonschema::Validator, v: &Value, what: &str) {
    let errors: Vec<String> = schema.iter_errors(v).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{what}: {errors:?}");
}

/// A plan using every field.
const MAXIMAL: &str = "\
version: 1
name: max
description: d
use_when: u
acceptance: evidence
defaults: {questions: forbidden, on_attempts_exhausted: fail, max_interface_requests: 2}
kinds:
  threat-model:
    description: d
    produces: document
    instructions: i
    check_instructions: c
    network: true
  docs: {produces: changes, instructions: i}
agents:
  a:
    description: d
    instructions: i
    profile: {default: claude, trivial: ask, small: [claude, codex], medium: codex, large: claude-max}
    tools: [WebSearch]
    tools_deny: [Bash]
    skills: [house-style]
    network: true
  b: {profile: [codex, claude]}
  boss: {profile: claude}
phases:
  - id: research
    kind: research
    agent: a
    optional: true
    handoff: [objective, criteria, brief, design, decisions, work_plan, task, diff, findings, evidence, answers]
    tools: [Read]
    tools_deny: [Edit]
    human: {approve: true}
    questions: allowed
    on_attempts_exhausted: ask_human
  - id: implement
    kind: implement
    agent: a
    inputs: [objective, research, research.brief]
    outputs:
      migration_needed: {type: bool, description: d}
      pr: {type: pr, required: false}
      level: {type: int, min: 0, max: 5}
      ratio: {type: float, min: 0.5}
      title: {type: str, max_len: 80, pattern: '[A-Z].*'}
      notes: {type: text, max_len: 1000, required: false}
      risk: {type: enum, values: [low, high]}
      link: {type: url}
      entry: {type: file-path, exists: true}
      repo: {type: repo-name}
      br: {type: branch-name}
      wt: {type: worktree-name}
      sha: {type: commit}
      changed: {type: list, of: file-path, min_items: 1, max_items: 50}
      tags: {type: list, of: {type: enum, values: [a, b]}}
      meta: {type: object, fields: {k: {type: str}, n: {type: int, required: false}}}
    talk_to:
      - {phase: research, when: anytime, max: 2}
      - {human: true, when: no_accord}
    max_interface_requests: 0
    human:
      approve: when
      when:
        - difficulty: [large]
        - output: {risk: [high], migration_needed: true}
        - rounds_over: 2
        - consulted: true
    check:
      agent: b
      independent_provider: true
      max_rounds: 2
      on_no_accord: [{consult: research}, {consult: manager}, accept]
      tools: [t]
      tools_deny: [u]
      handoff: [diff]
  - id: docs
    kind: docs
    agent: a
    check: {agent: b, inputs: [objective, implement.migration_needed]}
  - id: threats
    kind: threat-model
    agent: a
    handoff: [objective]
  - id: verify
    kind: verify
    agent: b
    max_correction_rounds: 1
    on_no_accord: [{consult: implement}, fail]
manager:
  enabled: true
  agent: boss
  can: [add_context, answer_from_record, digest, guide, rule_disputes, approve_interfaces, {approve_phases: [research]}]
  max_turns: 50
";

#[test]
fn plan_schema_accepts_builtins_and_every_field() {
    let s = validator(PLAN_SCHEMA);
    for (name, yaml) in builtin::BUILTIN_PLANS {
        assert_valid(&s, &yaml_value(yaml), name);
        // And the Rust serialisation of the parsed spec.
        let spec = PlanSpec::from_yaml(yaml).unwrap();
        assert_valid(&s, &serde_json::to_value(&spec).unwrap(), name);
    }
    let spec = PlanSpec::from_yaml(MAXIMAL).unwrap();
    assert_eq!(spec.validate(&crate::validate::tests::ctx()), vec![]);
    // The parser rejects the same documents the schema rejects (or the
    // validator does).
    for bad in [
        "{type: repo-name}|{type: repo}",
        "{consult: manager}, accept]|maybe]",
        "approve: when|approve: sometimes",
        "guide, rule_disputes|guide, accept_objective",
    ] {
        let (a, b) = bad.split_once('|').unwrap();
        assert!(
            PlanSpec::from_yaml(&MAXIMAL.replace(a, b)).is_err(),
            "{bad}"
        );
    }
    assert_valid(&s, &yaml_value(MAXIMAL), "maximal yaml");
    assert_valid(&s, &serde_json::to_value(&spec).unwrap(), "maximal json");
}

#[test]
fn plan_schema_rejects_what_the_parser_rejects() {
    let s = validator(PLAN_SCHEMA);
    for bad in [
        MAXIMAL.replace("network: true", "network: true\n    extra: 1"),
        MAXIMAL.replace("kind: verify", "kind: Deploy"),
        MAXIMAL.replace("  docs: {produces: changes", "  design: {produces: changes"),
        MAXIMAL.replace("produces: changes", "produces: code"),
        MAXIMAL.replace(
            "  docs: {produces: changes, instructions: i}",
            "  docs: {produces: changes}",
        ),
        MAXIMAL.replace("max_rounds: 2", "max_rounds: 0"),
        MAXIMAL.replace("version: 1", "version: 2"),
        MAXIMAL.replace("name: max", "name: Max"),
        MAXIMAL.replace("profile: [codex, claude]", "profile: {large: codex}"),
        MAXIMAL.replace("{type: repo-name}", "{type: repo}"),
        MAXIMAL.replace(
            "{type: list, of: file-path, min_items: 1",
            "{type: list, min_items: 1",
        ),
        MAXIMAL.replace(
            "risk: {type: enum, values: [low, high]}",
            "risk: {type: enum}",
        ),
        MAXIMAL.replace("{type: bool, description: d}", "{type: bool, colour: d}"),
        MAXIMAL.replace("{consult: manager}, accept]", "maybe]"),
        MAXIMAL.replace("{consult: research}", "{ask: research}"),
        MAXIMAL.replace(
            "{human: true, when: no_accord}",
            "{human: true, phase: design}",
        ),
        MAXIMAL.replace("when: no_accord}", "when: later}"),
        MAXIMAL.replace("approve: when", "approve: sometimes"),
        MAXIMAL.replace("- consulted: true", "- consulted: false"),
        MAXIMAL.replace("guide, rule_disputes", "guide, accept_objective"),
        MAXIMAL.replace("max_turns: 50", "max_turns: 0"),
        MAXIMAL.replace("  - id: docs\n", "  - id: manager\n"),
        MAXIMAL.replace(
            "    inputs: [objective, research, research.brief]",
            "    inputs: [objective]\n    handoff: [task]",
        ),
    ] {
        assert!(!s.is_valid(&yaml_value(&bad)), "{bad}");
    }
}

#[test]
fn selector_and_projects_schemas() {
    let sel = validator(SELECTOR_SCHEMA);
    let ex = yaml_value(builtin::SELECTOR_EXAMPLE);
    assert_valid(&sel, &ex, "selector example");
    let spec = SelectorSpec::from_yaml(builtin::SELECTOR_EXAMPLE).unwrap();
    assert_valid(&sel, &serde_json::to_value(&spec).unwrap(), "selector json");
    assert_valid(
        &sel,
        &serde_json::to_value(SelectorSpec::default()).unwrap(),
        "default selector",
    );
    assert!(!sel.is_valid(&yaml_value("version: 1\nrules: {huge: {plan: x}}\n")));
    assert!(!sel.is_valid(&yaml_value("version: 1\nmood: agent\n")));

    let pr = validator(PROJECTS_SCHEMA);
    assert_valid(
        &pr,
        &yaml_value(builtin::PROJECTS_EXAMPLE),
        "projects example",
    );
    let full = "version: 1
projects:
  - name: a
    repo: /r/a
    plan: standard
    notes: some notes
    selector:
      mode: agent
      default_plan: full
      default_difficulty: small
      agent: {profile: claude, instructions: i}
      confirm: large
      agent_levels: false
      may_skip_optional: false
      rules: {trivial: {plan: quick}, large: {plan: full, skip: [research]}}
";
    assert_valid(&pr, &yaml_value(full), "projects full");
    let spec = ProjectsSpec::from_yaml(full).unwrap();
    assert_valid(&pr, &serde_json::to_value(&spec).unwrap(), "projects json");
    assert!(!pr.is_valid(&yaml_value(&full.replace("notes: some notes", "note: x"))));
    assert!(!pr.is_valid(&yaml_value(&full.replace("/r/a", "r/a"))));
}

#[test]
fn guide_mentions_every_field_and_builtin() {
    let g = guide_with_examples();
    for word in [
        "use_when",
        "acceptance",
        "on_attempts_exhausted",
        "independent_provider",
        "max_correction_rounds",
        "tools_deny",
        "agent_levels",
        "may_skip_optional",
        "projects.yaml",
        "name: full",
        "name: standard",
        "name: quick",
        "kinds:",
        "produces: document",
        "produces: changes",
        "check_instructions",
        "accord_submit_output",
        "outputs:",
        "inputs:",
        "talk_to:",
        "{consult: design}",
        "max_interface_requests",
        "approve: when",
        "rounds_over",
        "manager:",
        "rule_disputes",
        "approve_phases",
        "request an interface",
        "file-path",
        "branch-name",
    ] {
        assert!(g.contains(word), "{word}");
    }
}
