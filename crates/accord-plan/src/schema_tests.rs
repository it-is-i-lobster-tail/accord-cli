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
defaults: {questions: forbidden, on_attempts_exhausted: fail}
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
    check:
      agent: b
      independent_provider: true
      max_rounds: 2
      on_no_accord: accept
      tools: [t]
      tools_deny: [u]
      handoff: [diff]
  - id: docs
    kind: docs
    agent: a
    check: {agent: b}
  - id: threats
    kind: threat-model
    agent: a
    handoff: [objective]
  - id: verify
    kind: verify
    agent: b
    max_correction_rounds: 1
    on_no_accord: fail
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
    ] {
        assert!(g.contains(word), "{word}");
    }
}
