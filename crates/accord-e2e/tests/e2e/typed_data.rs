//! Typed data through the real service (docs/PLANS.md "Typed inputs and
//! outputs", "When a human is needed", "Interface requests"): a custom plan
//! with declared outputs; invalid data is refused and corrected; a later
//! phase receives `<phase>.<field>`; `human.when` asks the user because of
//! an output value; an interface request answered "add for this objective"
//! runs a supply job on the finished phase; the objective completes.

use crate::chk;
use crate::harness::*;
use crate::kv::*;
use serde_json::json;

const PLAN: &str = r#"version: 1
name: typed
description: A threat model with typed outputs, release notes that use it, then the usual work.
acceptance: evidence

kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: List the threats and rate the overall risk.
  notes:
    description: Release notes.
    produces: document
    instructions: Write release notes for the change.

agents:
  architect: {description: Owns the design., profile: claude}
  challenger: {description: Challenges the design., profile: [claude, codex]}
  security: {description: Writes the threat model., profile: codex}
  writer: {description: Writes release notes., profile: claude}
  checker: {description: Checks release notes., profile: [claude, codex]}
  planner: {description: Breaks the design down., profile: claude}
  implementer: {description: Implements tasks., profile: [claude, codex]}
  reviewer: {description: Reviews tasks., profile: [claude, codex]}
  integrator: {description: Builds the candidate., profile: claude}
  tester: {description: Tests the candidate., profile: [claude, codex]}

phases:
  - {id: design, kind: design, agent: architect, check: {agent: challenger}}
  - id: threats
    kind: threat-model
    agent: security
    outputs:
      risk_level: {type: enum, values: [low, high]}
      breaking: {type: bool}
    human:
      approve: when
      when:
        - output: {risk_level: [high]}
  - id: notes
    kind: notes
    agent: writer
    check: {agent: checker}
    inputs: [objective, criteria, threats.risk_level]
  - {id: breakdown, kind: breakdown, agent: planner, check: {agent: architect}}
  - {id: implement, kind: implement, agent: implementer, check: {agent: reviewer}}
  - {id: integrate, kind: integrate, agent: integrator}
  - {id: verify, kind: verify, agent: tester}
"#;

#[test]
fn typed_outputs_inputs_gates_and_interface_requests_end_to_end() {
    let mut sc = kv_scenario();
    sc.custom_data.insert(
        "threats".into(),
        vec![
            json!({"risk_level": "extreme", "notes": "x"}),
            json!({"risk_level": "high", "breaking": false}),
        ],
    );
    sc.interface_requests.insert(
        "notes".into(),
        vec![
            // Already given by the plan: answered at once.
            json!({"kind": "field", "from_phase": "threats", "name": "risk_level",
                   "field": {"type": "enum", "values": ["low", "high"]},
                   "why": "rate the notes"}),
            json!({"kind": "field", "from_phase": "threats", "name": "owner",
                   "field": {"type": "str", "description": "who owns the risk"},
                   "why": "the notes must name the owner of the risk",
                   "without_it": "leave the owner out"}),
        ],
    );
    sc.supply_values
        .insert("owner".into(), json!("TEAM-BLUE-OWNER"));
    let mut e = new_env(sc);

    let plan_file = e.root.join("typed.yaml");
    must(std::fs::write(&plan_file, PLAN), "write plan");
    let plan_path = plan_file.display().to_string();
    let v = e.json(&["plan", "validate", &plan_path]);
    assert!(v.b("valid"), "the plan does not validate: {v}");
    e.json(&["plan", "save", &plan_path, "-m", "typed plan"]);

    let crits = kv_criteria();
    let repo = e.repo.display().to_string();
    let mut args = vec![
        "objective",
        "create",
        "--title",
        "kv toolkit, typed",
        "--description",
        "Build a tiny key=value toolkit in shell.",
        "--repo",
        &repo,
        "--plan",
        "typed",
    ];
    for c in &crits {
        args.extend(["--criterion", c.as_str()]);
    }
    let out = e.json(&args);
    e.obj = out.s("objective_id").to_owned();
    assert!(e.obj.starts_with("obj_"), "no objective_id in {out}");

    let mut s = Soft::new();
    // ---- human.when: the risk level is high, so the user approves.
    let q = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "phase_approval");
    chk!(
        s,
        q.s("subject_id").starts_with("threats:"),
        "approval question: {q}"
    );
    let qid = q.s("id").to_owned();
    e.answer(&qid, "approve", None);

    // ---- the notes author asks for the owner; the user adds it.
    let q = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "interface_request");
    let qid = q.s("id").to_owned();
    chk!(
        s,
        q["interface"].s("diff").contains("owner") && q.s("context").contains("```diff"),
        "interface question carries the diff: {q}"
    );
    let keys: Vec<String> = q
        .a("options")
        .iter()
        .map(|o| o.s("key").to_owned())
        .collect();
    for k in ["add", "add_and_save", "answer", "decline"] {
        chk!(s, keys.iter().any(|x| x == k), "option {k} in {keys:?}");
    }
    e.answer(&qid, "add", None);
    e.wait_completed(LONG_WAIT);

    // ---- invalid data refused, then corrected in the same run.
    let threats: Vec<_> = e
        .trace_for("custom")
        .into_iter()
        .filter(|t| t.result.contains("phase=threats"))
        .collect();
    chk!(s, threats.len() == 1, "threats runs: {}", threats.len());
    if let Some(t) = threats.first() {
        chk!(
            s,
            t.refusals.len() == 1
                && t.refusals[0].starts_with("validation:")
                && t.refusals[0].contains("data.risk_level")
                && t.refusals[0].contains("data.breaking")
                && t.refusals[0].contains("data.notes"),
            "refusals: {:?}",
            t.refusals
        );
        chk!(
            s,
            t.prompt.contains("## Outputs you must publish"),
            "threats prompt lacks its outputs"
        );
    }

    // ---- notes receives threats.risk_level, asks, and sees the owner.
    let notes: Vec<_> = e
        .trace_for("custom")
        .into_iter()
        .filter(|t| t.result.contains("phase=notes"))
        .collect();
    chk!(s, notes.len() == 2, "notes runs: {}", notes.len());
    if notes.len() == 2 {
        let first: serde_json::Value = serde_json::from_str(&notes[0].inputs).unwrap_or_default();
        chk!(
            s,
            first["threats"]["risk_level"] == "high" && first["threats"].get("breaking").is_none(),
            "first notes inputs: {first}"
        );
        chk!(
            s,
            notes[0].interface.len() == 2
                && notes[0].interface[0] == "already_available:inputs.threats.risk_level"
                && notes[0].interface[1] == "accepted",
            "interface outcomes: {:?}",
            notes[0].interface
        );
        let second: serde_json::Value = serde_json::from_str(&notes[1].inputs).unwrap_or_default();
        chk!(
            s,
            second["threats"]["owner"] == "TEAM-BLUE-OWNER",
            "second notes inputs: {second}"
        );
        chk!(
            s,
            notes[1].prompt.contains("TEAM-BLUE-OWNER")
                && notes[1].prompt.contains("## Your interface requests"),
            "the second notes prompt lacks the outcome"
        );
    }

    // ---- the supply job ran once, on the threats author, read-only.
    let sup = e.trace_for("supply");
    chk!(
        s,
        sup.len() == 1 && sup[0].result == "field=owner" && sup[0].persona == "author",
        "supply runs: {:?}",
        sup.iter()
            .map(|t| (&t.persona, &t.result))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        sup.first()
            .is_some_and(|t| contains(&t.tools, "accord_supply_field")
                && !contains(&t.tools, "accord_submit_output")),
        "supply tools: {:?}",
        sup.first().map(|t| t.tools.clone())
    );

    // ---- the phase was not reopened; the board shows typed data.
    let snap = e.snapshot();
    let outs = records_of(&snap, "output");
    let t_out = outs.iter().find(|o| o.key == "threats");
    chk!(
        s,
        t_out.is_some_and(|o| o.state == "approved" && o.data.n("round") == 1),
        "threats output: {:?}",
        t_out.map(|o| (&o.state, &o.data))
    );
    let pubs = records_of(&snap, "published");
    let tp = pubs.iter().find(|p| p.key == "threats");
    chk!(
        s,
        tp.is_some_and(|p| p.data["supplied"]["owner"] == "TEAM-BLUE-OWNER"),
        "published threats: {:?}",
        tp.map(|p| &p.data)
    );
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["amendments"].as_array().is_some_and(|a| a
            .iter()
            .any(|c| c["change"] == "output" && c["phase"] == "threats" && c["name"] == "owner"))
            && ov["published"]["threats"]["owner"] == "TEAM-BLUE-OWNER"
            && ov["published"]["threats"]["risk_level"] == "high",
        "overview plan: {}",
        ov["plan"]
    );
    chk!(s, ov.s("state") == "completed", "overview: {ov}");
    s.finish(&e);
}
