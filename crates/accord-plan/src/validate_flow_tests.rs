use crate::error::Problem;
use crate::spec::PlanSpec;
use crate::validate::tests::ctx;

const BASE: &str = "\
version: 1
name: t
acceptance: evidence
kinds:
  note: {produces: document, instructions: Write it.}
agents:
  a: {profile: claude}
  b: {profile: codex}
phases:
  - id: research
    kind: research
    agent: a
  - id: design
    kind: design
    agent: a
    outputs:
      risk: {type: enum, values: [low, high]}
      breaking: {type: bool}
      notes: {type: text, required: false}
      paths: {type: list, of: file-path}
    check: {agent: b}
  - id: memo
    kind: note
    agent: a
  - id: implement
    kind: implement
    agent: a
    check: {agent: b}
  - id: verify
    kind: verify
    agent: b
";

fn problems(yaml: &str) -> Vec<Problem> {
    match PlanSpec::from_yaml(yaml) {
        Ok(p) => p.validate(&ctx()),
        Err(e) => e.problems().to_vec(),
    }
}

fn has(ps: &[Problem], path: &str, needle: &str) -> bool {
    ps.iter()
        .any(|p| p.path == path && p.message.contains(needle))
}

/// BASE with `extra` lines appended to phase `id` (4-space indented keys).
fn with(id: &str, extra: &str) -> String {
    let marker = format!("  - id: {id}\n");
    let start = BASE.find(&marker).unwrap() + marker.len();
    let end = BASE[start..]
        .find("  - id: ")
        .map_or(BASE.len(), |e| start + e);
    format!("{}{}{}", &BASE[..end], extra, &BASE[end..])
}

fn assert_has(yaml: &str, path: &str, needle: &str) {
    let ps = problems(yaml);
    assert!(has(&ps, path, needle), "want {path}: {needle}\n{ps:#?}");
}

#[test]
fn base_is_valid() {
    assert_eq!(problems(BASE), vec![]);
}

#[test]
fn reserved_manager_id() {
    let y = BASE.replace("id: memo", "id: manager");
    assert_has(&y, "phases[2].id", "reserved");
}

#[test]
fn inputs_rules() {
    let y = with(
        "implement",
        "    inputs: [objective, research, design.risk, design.baseline, memo.body, research.brief]\n",
    );
    assert_eq!(problems(&y), vec![]);
    let y = with("implement", "    inputs: [design.nope]\n");
    assert_has(
        &y,
        "phases[3].inputs[0]",
        "publishes no field \"nope\" (it publishes: baseline, breaking, notes, paths, risk)",
    );
    assert_has(
        &with("implement", "    inputs: [ghost.x]\n"),
        "phases[3].inputs[0]",
        "unknown phase \"ghost\"",
    );
    assert_has(
        &with("implement", "    inputs: [ghost]\n"),
        "phases[3].inputs[0]",
        "unknown input \"ghost\"",
    );
    assert_has(
        &with("design", "    inputs: [verify.result]\n"),
        "phases[1].inputs[0]",
        "comes later",
    );
    assert_has(
        &with("design", "    inputs: [design.risk]\n"),
        "phases[1].inputs[0]",
        "its own output",
    );
    assert_has(
        &with("implement", "    inputs: [design.risk, design.risk]\n"),
        "phases[3].inputs[1]",
        "twice",
    );
    // handoff is a synonym; both is an error.
    assert_eq!(
        problems(&with("implement", "    handoff: [design.risk]\n")),
        vec![]
    );
    assert_has(
        &with("implement", "    handoff: [task]\n    inputs: [task]\n"),
        "phases[3].inputs",
        "not both",
    );
    let y = BASE.replace(
        "  - id: implement\n    kind: implement\n    agent: a\n    check: {agent: b}",
        "  - id: implement\n    kind: implement\n    agent: a\n    check: {agent: b, inputs: [diff], handoff: [diff]}",
    );
    assert_has(&y, "phases[3].check.inputs", "not both");
    let y = BASE.replace(
        "  - id: implement\n    kind: implement\n    agent: a\n    check: {agent: b}",
        "  - id: implement\n    kind: implement\n    agent: a\n    check: {agent: b, inputs: [diff, verify.result]}",
    );
    assert_has(&y, "phases[3].check.inputs[1]", "comes later");
}

#[test]
fn outputs_rules() {
    assert_has(
        &with("implement", "    outputs:\n      Bad: {type: bool}\n"),
        "phases[3].outputs.Bad",
        "must match",
    );
    assert_has(
        &with("implement", "    outputs:\n      branch: {type: str}\n"),
        "phases[3].outputs.branch",
        "built-in field of a implement phase",
    );
    assert_has(
        &with("memo", "    outputs:\n      body: {type: str}\n"),
        "phases[2].outputs.body",
        "built-in",
    );
    assert_has(
        &with("implement", "    outputs:\n      x: {type: list}\n"),
        "phases[3].outputs.x.of",
        "needs an item type",
    );
    assert_eq!(
        problems(&with(
            "implement",
            "    outputs:\n      pr: {type: pr, required: false}\n"
        )),
        vec![]
    );
}

#[test]
fn talk_to_rules() {
    assert_eq!(
        problems(&with(
            "implement",
            "    talk_to:\n      - {phase: design, max: 3}\n      - {phase: research, when: no_accord}\n      - {human: true}\n"
        )),
        vec![]
    );
    assert_has(
        &with("implement", "    talk_to: [{when: anytime}]\n"),
        "phases[3].talk_to[0]",
        "exactly one",
    );
    assert_has(
        &with("implement", "    talk_to: [{phase: design, human: true}]\n"),
        "phases[3].talk_to[0]",
        "exactly one",
    );
    assert_has(
        &with("implement", "    talk_to: [{human: false}]\n"),
        "phases[3].talk_to[0]",
        "exactly one",
    );
    assert_has(
        &with("implement", "    talk_to: [{phase: design, max: 0}]\n"),
        "phases[3].talk_to[0].max",
        "at least 1",
    );
    assert_has(
        &with(
            "implement",
            "    talk_to: [{phase: design}, {phase: design, when: no_accord}]\n",
        ),
        "phases[3].talk_to[1]",
        "listed twice",
    );
    assert_has(
        &with("implement", "    talk_to: [{phase: ghost}]\n"),
        "phases[3].talk_to[0].phase",
        "unknown phase",
    );
    assert_has(
        &with("implement", "    talk_to: [{phase: implement}]\n"),
        "phases[3].talk_to[0].phase",
        "itself",
    );
    assert_has(
        &with("implement", "    talk_to: [{phase: verify}]\n"),
        "phases[3].talk_to[0].phase",
        "comes later",
    );
    assert!(
        PlanSpec::from_yaml(&with(
            "implement",
            "    talk_to: [{phase: design, when: later}]\n"
        ))
        .is_err()
    );
    // questions: forbidden on the phase contradicts a human entry ...
    assert_has(
        &with(
            "implement",
            "    questions: forbidden\n    talk_to: [{human: true}]\n",
        ),
        "phases[3].talk_to[0]",
        "contradicts",
    );
    // ... but the entry overrides the plan's default.
    let y = with("implement", "    talk_to: [{human: true}]\n").replace(
        "acceptance: evidence\n",
        "acceptance: evidence\ndefaults: {questions: forbidden}\n",
    );
    assert_eq!(problems(&y), vec![]);
}

#[test]
fn chain_rules() {
    let check = |chain: &str| {
        BASE.replace(
            "  - id: implement\n    kind: implement\n    agent: a\n    check: {agent: b}",
            &format!("  - id: implement\n    kind: implement\n    agent: a\n    check: {{agent: b, on_no_accord: {chain}}}"),
        )
    };
    assert_eq!(
        problems(&check("[{consult: design}, {consult: research}, accept]")),
        vec![]
    );
    assert_eq!(problems(&check("[{consult: design}]")), vec![]);
    assert_eq!(problems(&check("{consult: design}")), vec![]);
    assert_eq!(problems(&check("fail")), vec![]);
    assert_has(
        &check("[]"),
        "phases[3].check.on_no_accord",
        "at least one step",
    );
    assert_has(
        &check("[accept, {consult: design}]"),
        "phases[3].check.on_no_accord[1]",
        "nothing may follow accept",
    );
    assert_has(
        &check("[ask_human, fail]"),
        "phases[3].check.on_no_accord[1]",
        "nothing may follow ask_human",
    );
    assert_has(
        &check("[{consult: design}, {consult: design}]"),
        "phases[3].check.on_no_accord[1]",
        "twice",
    );
    assert_has(
        &check("{consult: ghost}"),
        "phases[3].check.on_no_accord",
        "unknown phase",
    );
    assert_has(
        &check("[{consult: implement}]"),
        "phases[3].check.on_no_accord",
        "itself",
    );
    assert_has(
        &check("[{consult: design}, {consult: verify}]"),
        "phases[3].check.on_no_accord[1]",
        "comes later",
    );
    assert_has(
        &check("[{consult: manager}]"),
        "phases[3].check.on_no_accord",
        "rule_disputes",
    );
    let y = check("[{consult: manager}]") + "manager: {can: [rule_disputes]}\n";
    assert_eq!(problems(&y), vec![]);
    let y = check("[{consult: manager}]") + "manager: {enabled: false}\n";
    assert_has(
        &y,
        "phases[3].check.on_no_accord",
        "manager.enabled is false",
    );
    assert!(PlanSpec::from_yaml(&check("[{consult: design, x: 1}]")).is_err());
    assert!(PlanSpec::from_yaml(&check("[maybe]")).is_err());
    // verify's phase-level chain, and only verify has one.
    assert_eq!(
        problems(&with(
            "verify",
            "    on_no_accord: [{consult: design}, ask_human]\n"
        )),
        vec![]
    );
    assert_has(
        &with("verify", "    on_no_accord: [fail, accept]\n"),
        "phases[4].on_no_accord[1]",
        "nothing may follow",
    );
    assert_has(
        &with("design", "    on_no_accord: [{consult: research}]\n"),
        "phases[1].on_no_accord",
        "only a verify",
    );
}

#[test]
fn human_rules() {
    let h = |body: &str| with("design", &format!("    human:\n{body}"));
    assert_eq!(
        problems(&h(
            "      approve: when\n      when:\n        - difficulty: [large]\n        - output: {risk: [high], breaking: true}\n        - rounds_over: 2\n        - consulted: true\n"
        )),
        vec![]
    );
    assert_eq!(problems(&h("      approve: true\n")), vec![]);
    assert_eq!(problems(&h("      approve: never\n")), vec![]);
    assert_has(
        &h("      approve: when\n"),
        "phases[1].human.when",
        "at least one condition",
    );
    assert_has(
        &h("      approve: always\n      when: [{consulted: true}]\n"),
        "phases[1].human.when",
        "only with approve: when",
    );
    assert_has(
        &h("      approve: when\n      when: [{difficulty: []}]\n"),
        "phases[1].human.when[0].difficulty",
        "at least one",
    );
    assert_has(
        &h("      approve: when\n      when: [{consulted: false}]\n"),
        "phases[1].human.when[0].consulted",
        "consulted: true",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {}}]\n"),
        "phases[1].human.when[0].output",
        "at least one",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {ghost: 1}}]\n"),
        "phases[1].human.when[0].output.ghost",
        "not a declared output",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {baseline: 1}}]\n"),
        "phases[1].human.when[0].output.baseline",
        "not a declared output",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {paths: [a]}}]\n"),
        "phases[1].human.when[0].output.paths",
        "cannot test a list",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {notes: x}}]\n"),
        "phases[1].human.when[0].output.notes",
        "cannot test a text",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {risk: [mid]}}]\n"),
        "phases[1].human.when[0].output.risk[0]",
        "not one of",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {risk: []}}]\n"),
        "phases[1].human.when[0].output.risk",
        "at least one value",
    );
    assert_has(
        &h("      approve: when\n      when: [{output: {breaking: yes}}]\n"),
        "phases[1].human.when[0].output.breaking",
        "expected a boolean",
    );
    let y = with(
        "memo",
        "    human:\n      approve: when\n      when: [{rounds_over: 1}]\n",
    );
    assert_has(&y, "phases[2].human.when[0].rounds_over", "no rounds");
    assert!(PlanSpec::from_yaml(&h("      approve: maybe\n")).is_err());
    assert!(PlanSpec::from_yaml(&h("      approve: when\n      when: [{colour: red}]\n")).is_err());
    assert!(
        PlanSpec::from_yaml(&h(
            "      approve: when\n      when: [{difficulty: [huge]}]\n"
        ))
        .is_err()
    );
}

#[test]
fn manager_rules() {
    let m = |block: &str| format!("{BASE}manager: {block}\n");
    assert_eq!(
        problems(&m(
            "{agent: b, can: [add_context, answer_from_record, digest, guide, rule_disputes, approve_interfaces, {approve_phases: [design, memo]}], max_turns: 5}"
        )),
        vec![]
    );
    assert_eq!(problems(&m("{enabled: false}")), vec![]);
    assert_eq!(problems(&m("{}")), vec![]);
    assert_has(
        &m("{enabled: false, can: [digest]}"),
        "manager.enabled",
        "disabled manager",
    );
    assert_has(&m("{agent: ghost}"), "manager.agent", "not defined");
    assert_has(&m("{max_turns: 0}"), "manager.max_turns", "at least 1");
    assert_has(&m("{can: [digest, digest]}"), "manager.can[1]", "twice");
    assert_has(
        &m("{can: [{approve_phases: []}]}"),
        "manager.can[0].approve_phases",
        "at least one",
    );
    assert_has(
        &m("{can: [{approve_phases: [ghost]}]}"),
        "manager.can[0].approve_phases[0]",
        "unknown phase",
    );
    assert_has(
        &m("{can: [{approve_phases: [design, design]}]}"),
        "manager.can[0].approve_phases[1]",
        "twice",
    );
    // Hard limits and unknown abilities cannot even be parsed.
    for (block, needle) in [
        (
            "{can: [accept_objective]}",
            "can never accept the objective",
        ),
        (
            "{can: [override_checks]}",
            "can never override a failing check",
        ),
        ("{can: [record_evidence]}", "hard limit"),
        // The refused ability is named.
        (
            "{can: [record_evidence]}",
            "manager ability \"record_evidence\" is refused",
        ),
        ("{can: [write]}", "write to a repository"),
        ("{can: [fly]}", "unknown manager ability"),
        ("{can: [approve_phases]}", "needs the phases"),
        ("{can: [{digest: true}]}", "takes no value"),
        ("{can: [{change_plan: [x]}]}", "change or save a plan"),
        ("{can: [{approve_phases: [a], x: 1}]}", "unknown field"),
        ("{colour: red}", "unknown field"),
    ] {
        let ps = problems(&m(block));
        assert!(
            ps.len() == 1 && ps[0].message.contains(needle) && ps[0].path.starts_with("manager"),
            "{block}: {ps:?}"
        );
    }
}

#[test]
fn interface_request_bounds_parse() {
    let y = with("implement", "    max_interface_requests: 0\n").replace(
        "acceptance: evidence\n",
        "acceptance: evidence\ndefaults: {max_interface_requests: 7}\n",
    );
    let spec = PlanSpec::from_yaml(&y).unwrap();
    assert_eq!(spec.validate(&ctx()), vec![]);
    assert_eq!(spec.max_interface_requests(&spec.phases[3]), 0);
    assert_eq!(spec.max_interface_requests(&spec.phases[0]), 7);
    let spec = PlanSpec::from_yaml(BASE).unwrap();
    assert_eq!(spec.max_interface_requests(&spec.phases[0]), 3);
    assert!(PlanSpec::from_yaml(&with("implement", "    max_interface_requests: -1\n")).is_err());
}
