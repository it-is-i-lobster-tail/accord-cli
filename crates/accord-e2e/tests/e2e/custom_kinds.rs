//! Custom phase kinds (docs/PLANS.md "Custom phase kinds"): a plan with a
//! checked `document` phase between design and breakdown and a reviewed
//! `changes` phase after implementation, run through the real service.

use crate::adv::trace_inputs;
use crate::chk;
use crate::happy::first_start;
use crate::harness::*;
use crate::kv::*;

const PLAN: &str = r#"version: 1
name: secure
description: Design, a checked threat model, implementation, user docs and system testing.
acceptance: evidence

kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: |
      List assets, entry points and trust boundaries. Rate each threat.
    check_instructions: Reject if a trust boundary has no threat listed.
  docs:
    description: User-facing documentation for the change.
    produces: changes
    instructions: Write docs/USAGE.md for the implemented tools.

agents:
  architect: {description: Owns the design., profile: claude}
  challenger: {description: Challenges the design., profile: [claude, codex]}
  security: {description: Writes the threat model., profile: codex}
  planner: {description: Breaks the design down., profile: claude}
  implementer: {description: Implements tasks., profile: [claude, codex]}
  reviewer: {description: Reviews tasks., profile: [claude, codex]}
  writer: {description: Writes the user docs., profile: claude}
  integrator: {description: Builds the candidate., profile: claude}
  tester: {description: Tests the candidate., profile: [claude, codex]}

phases:
  - {id: design, kind: design, agent: architect, check: {agent: challenger}}
  - id: threats
    kind: threat-model
    agent: security
    check: {agent: architect, max_rounds: 3, on_no_accord: ask_human}
  - {id: breakdown, kind: breakdown, agent: planner, check: {agent: architect}}
  - {id: implement, kind: implement, agent: implementer, check: {agent: reviewer}}
  - {id: docs, kind: docs, agent: writer, check: {agent: reviewer}}
  - {id: integrate, kind: integrate, agent: integrator}
  - {id: verify, kind: verify, agent: tester}
"#;

const USAGE: &str = "# Usage\n\n`sh src/writer.sh k v | sh src/reader.sh k`\n";

#[test]
fn custom_document_and_changes_phases_run_end_to_end() {
    let mut sc = kv_scenario();
    // Detect a full document embedded in a prompt.
    sc.marker = "DOC-threats".into();
    sc.custom_verdicts
        .insert("threats".into(), vec!["challenge".into(), "approve".into()]);
    sc.implement.insert(
        "phase-docs".into(),
        vec![round(&[("docs/USAGE.md", USAGE)], "Wrote the user docs")],
    );
    let mut e = new_env(sc);

    let plan_file = e.root.join("secure.yaml");
    must(std::fs::write(&plan_file, PLAN), "write plan");
    let plan_path = plan_file.display().to_string();
    let v = e.json(&["plan", "validate", &plan_path]);
    assert!(v.b("valid"), "the plan does not validate: {v}");
    e.json(&["plan", "save", &plan_path, "-m", "secure plan"]);

    let crits = kv_criteria();
    let repo = e.repo.display().to_string();
    let mut args = vec![
        "objective",
        "create",
        "--title",
        "kv toolkit, securely",
        "--description",
        "Build a tiny key=value toolkit in shell.",
        "--repo",
        &repo,
        "--plan",
        "secure",
    ];
    for c in &crits {
        args.extend(["--criterion", c.as_str()]);
    }
    let out = e.json(&args);
    e.obj = out.s("objective_id").to_owned();
    assert!(e.obj.starts_with("obj_"), "no objective_id in {out}");

    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let act = e.activity();
    let snap = e.snapshot();

    // ---- the phases ran in plan order
    let order = [
        "design",
        "challenge",
        "custom",
        "custom_check",
        "plan",
        "plan_check",
        "implement",
        "review",
        "integrate",
        "verify",
    ];
    let mut prev = None;
    for k in order {
        let Some(st) = first_start(&act, k) else {
            panic!("no {k} job ran\n{}", e.diagnostics());
        };
        if let Some((pk, ps)) = prev {
            chk!(s, st >= ps, "{k} first started {st}, before {pk} ({ps})");
        }
        prev = Some((k, st));
    }
    for j in &act.jobs {
        chk!(
            s,
            j.state.as_str() == "succeeded",
            "job {} ({}) is {}",
            j.id,
            j.kind,
            j.state
        );
    }

    // ---- the document phase: challenged once, then approved
    let outs = records_of(&snap, "output");
    assert_eq!(outs.len(), 1, "want one output record\n{}", e.diagnostics());
    let o = outs[0];
    chk!(
        s,
        o.key == "threats"
            && o.state == "approved"
            && o.data.n("round") == 2
            && o.data.s("title") == "threats document"
            && o.data.s("body").contains("DOC-threats round 2")
            && o.data["data"]["round"] == 2,
        "output record: key={} state={} data={}",
        o.key,
        o.state,
        o.data
    );
    let customs = e.trace_for("custom");
    chk!(
        s,
        customs.len() == 2
            && customs.iter().all(|t| t.persona == "author")
            && !customs[0].result.contains("feedback=true")
            && customs[1].result.contains("feedback=true"),
        "custom runs: {:?}",
        customs
            .iter()
            .map(|t| (&t.persona, &t.result))
            .collect::<Vec<_>>()
    );
    for t in &customs {
        chk!(
            s,
            contains(&t.tools, "accord_submit_output")
                && !contains(&t.tools, "accord_record_evidence")
                && !contains(&t.tools, "accord_submit_verdict"),
            "author tools: {:?}",
            t.tools
        );
    }
    let checks = e.trace_for("custom_check");
    chk!(
        s,
        checks.len() == 2
            && checks
                .iter()
                .all(|t| t.persona == "checker" && t.result.contains("doc_in_prompt=true"))
            && checks[0].verdict == "challenge"
            && checks[1].verdict == "approve",
        "custom_check runs: {:?}",
        checks
            .iter()
            .map(|t| (&t.persona, &t.verdict, &t.result))
            .collect::<Vec<_>>()
    );
    // The security agent is a separate assignment from the architect, who
    // checks the document as the phase's checker.
    let authors = assignments_of(&act, accord_core::Persona::Author);
    let checkers = assignments_of(&act, accord_core::Persona::Checker);
    chk!(
        s,
        authors.len() == 1 && checkers.len() == 1,
        "want one author and one checker assignment, got {}/{}",
        authors.len(),
        checkers.len()
    );
    // The planner sees the approved document directly. For implementers
    // and reviewers the prompt pins its source and check-in supplies the body.
    for t in e.trace_for("plan") {
        chk!(s, t.marker, "planner did not receive the threat model");
    }
    let source = serde_json::json!(o.to_ref()).to_string();
    for job in ["implement", "review"] {
        for t in e.trace_for(job) {
            chk!(
                s,
                !t.marker && t.prompt.contains("inputs.threats.body") && t.prompt.contains(&source),
                "{job} run {} should reference the approved threat model revision without inlining the body",
                t.task_key
            );
            chk!(
                s,
                trace_inputs(&t)["threats"]["body"] == o.data["body"],
                "{job} run {} did not receive the approved threat model in check-in",
                t.task_key
            );
        }
    }
    // The design ran before the document existed and never saw it.
    for t in e.trace_for("design") {
        chk!(s, !t.marker, "design saw the threat model");
    }

    // ---- the changes phase: a phase task, reviewed and merged
    let tasks = records_of(&snap, "task");
    let docs = tasks.iter().find(|t| t.key == "phase-docs");
    let Some(docs) = docs else {
        panic!("no phase-docs task\n{}", e.diagnostics());
    };
    chk!(
        s,
        docs.state == "approved" && docs.data.s("phase") == "docs",
        "phase task: state={} data={}",
        docs.state,
        docs.data
    );
    let impls: Vec<_> = e
        .trace_for("implement")
        .into_iter()
        .filter(|t| t.task_key == "phase-docs")
        .collect();
    chk!(
        s,
        impls.len() == 1 && impls[0].persona == "implementer",
        "phase-docs implement runs: {}",
        impls.len()
    );
    chk!(
        s,
        e.trace_for("review")
            .iter()
            .any(|t| t.task_key == "phase-docs" && t.verdict == "approve"),
        "the docs phase task was not reviewed"
    );
    let cands = records_of(&snap, "candidate");
    let Some(cand) = cands.last() else {
        panic!("no candidate\n{}", e.diagnostics());
    };
    let commit = cand.data.s("commit").to_owned();
    for p in ["docs/USAGE.md", "src/writer.sh", "src/reader.sh"] {
        chk!(s, e.in_commit(&commit, p), "{p} missing from the candidate");
    }

    // ---- the board shows the custom phases
    let ov = e.overview();
    chk!(
        s,
        ov.s("state") == "completed" && ov.s("phase") == "done",
        "overview: {ov}"
    );
    let customs = ov["plan"].a("custom_phases");
    chk!(
        s,
        customs.len() == 2
            && customs[0].s("id") == "threats"
            && customs[0].s("produces") == "document"
            && customs[1].s("id") == "docs"
            && customs[1].s("produces") == "changes",
        "overview custom phases: {customs:?}"
    );
    let design = e.view("design");
    let dout = design.a("outputs");
    chk!(
        s,
        dout.len() == 1 && dout[0].s("phase") == "threats" && dout[0].b("approved"),
        "design view outputs: {dout:?}"
    );
    let work = e.view("work");
    chk!(
        s,
        work.a("tasks")
            .iter()
            .any(|t| t.s("key") == "phase-docs" && t.s("phase") == "docs"),
        "work view tasks: {:?}",
        work.a("tasks")
    );
    s.finish(&e);
}
