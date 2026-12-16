//! Plan-driven orchestration through real processes: built-in and custom
//! plans written into the daemon's configuration repository through the
//! CLI / MCP surface, what runs for each, checks and their limits, human
//! gates, tools and skills, re-planning and the configuration history.

use std::time::Duration;

use accord_e2e::scenario::job;
use serde_json::json;

use crate::chk;
use crate::harness::*;
use crate::kv::*;
use crate::support::*;

const RULES_QUICK: &str = "version: 1
mode: fixed
default_plan: full
default_difficulty: medium
rules:
  medium: {plan: full, skip: [research]}
";

fn approvals_for_target<'a>(
    snap: &'a accord_core::service::Snapshot,
    kind: &str,
) -> Vec<&'a accord_core::Record> {
    records_of(snap, "approval")
        .into_iter()
        .filter(|a| a.data.s("target_kind") == kind)
        .collect()
}

// ------------------------------------------------------------------ 1. quick

/// `quick` chosen at start: an implement job and nothing else, the service's
/// single task, no review, a mechanical candidate, the user's acceptance.
/// A second objective: a rejection with text reopens the implementer.
#[test]
fn quick_plan_explicit_at_start() {
    let sc = plan_scenario();
    let mut e = new_env(sc);
    let mut s = Soft::new();

    // ---- objective A: accept
    let a = e.start_plan("quick accepted", Some("quick"), None, &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "quick"
            && ov["plan"]["source"] == "user"
            && ov["plan"]["acceptance"] == "user"
            && phase_ids(&ov) == ["implement"],
        "resolved plan right after start: {}",
        ov["plan"]
    );
    let q = e.wait_escalation("acceptance");
    e.wait_waiting();
    chk!(
        s,
        Env::option_keys(&q) == ["accept", "reject"],
        "acceptance options: {:?}",
        Env::option_keys(&q)
    );
    chk!(
        s,
        e.job_counts() == [("implement".to_owned(), 1)].into(),
        "jobs before acceptance: {:?}",
        e.job_counts()
    );
    chk!(
        s,
        e.kind_order() == ["implement"],
        "job order: {:?}",
        e.kind_order()
    );
    let snap = e.snapshot();
    let tasks = records_of(&snap, "task");
    chk!(s, tasks.len() == 1, "service-made tasks: {}", tasks.len());
    if let Some(t) = tasks.first() {
        chk!(
            s,
            t.data["criteria"].as_array().map(Vec::len) == Some(3) && t.state == "approved",
            "the single task covers every criterion and is approved: state={} data={}",
            t.state,
            t.data
        );
    }
    let task_approvals = approvals_for_target(&snap, "task");
    chk!(
        s,
        task_approvals.len() == 1
            && task_approvals[0].data.s("rationale") == "no check in plan"
            && task_approvals[0].updated_by == "coordinator",
        "task approval: {:?}",
        task_approvals.iter().map(|a| &a.data).collect::<Vec<_>>()
    );
    let cands = records_of(&snap, "candidate");
    chk!(
        s,
        cands.len() == 1 && cands[0].updated_by == "coordinator",
        "mechanical candidate: {:?}",
        cands
            .iter()
            .map(|c| (&c.id, &c.updated_by))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        records_of(&snap, "plan").len() == 1
            && records_of(&snap, "plan")[0].updated_by == "coordinator",
        "work plan is the service's"
    );
    chk!(
        s,
        e.runs(job::REVIEW).is_empty() && e.runs(job::INTEGRATE).is_empty(),
        "no review or integration ran"
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] == "user" && dec[0]["plan"] == "quick",
        "decisions: {dec:?}"
    );
    e.answer(q.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.overview()["state"] == "completed",
        "final state {}",
        e.overview()["state"]
    );
    chk!(
        s,
        e.runs(job::IMPLEMENT).len() == 1,
        "one implementation run for A"
    );

    // ---- objective B: reject with text, accept the rework
    let b = e.start_plan("quick reworked", Some("quick"), None, &[]);
    chk!(s, a != b, "second objective has its own id");
    let q1 = e.wait_escalation("acceptance");
    e.wait_waiting();
    e.answer(
        q1.s("id"),
        "reject",
        Some("HANDLE-EMPTY-INPUT: the reader must cope with empty input"),
    );
    let q2 = e.wait_question(LONG_WAIT, |q| {
        q.s("escalation") == "acceptance" && q.s("id") != q1.s("id")
    });
    e.wait_waiting();
    let b_tasks: Vec<String> = records_of(&e.snapshot(), "task")
        .iter()
        .map(|t| t.id.clone())
        .collect();
    let runs_b: Vec<_> = e
        .runs(job::IMPLEMENT)
        .into_iter()
        .filter(|t| b_tasks.contains(&t.task_id))
        .collect();
    chk!(
        s,
        runs_b.len() == 2,
        "implementer runs for B: {} (want 2)",
        runs_b.len()
    );
    if runs_b.len() == 2 {
        chk!(
            s,
            !runs_b[0].prompt.contains("HANDLE-EMPTY-INPUT"),
            "first run must not carry the remark"
        );
        chk!(
            s,
            runs_b[1].prompt.contains("HANDLE-EMPTY-INPUT"),
            "the rejection text must reach the implementer's prompt:\n{}",
            runs_b[1].prompt
        );
    }
    chk!(
        s,
        e.jobs_of("review").is_empty() && e.jobs_of("verify").is_empty(),
        "rework adds no review or verify job"
    );
    e.answer(q2.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.overview()["state"] == "completed" && e.decisions().len() == 1,
        "B final: state {} decisions {}",
        e.overview()["state"],
        e.decisions().len()
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 2. standard

/// `standard`: design + check, implement + review, verify; no research,
/// breakdown or integrate jobs; reviewers on another provider.
#[test]
fn standard_plan_runs_design_implement_verify() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.start_plan("standard", Some("standard"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["state"] == "completed" && phase_ids(&ov) == ["design", "implement", "verify"],
        "state {} phases {:?}",
        ov["state"],
        phase_ids(&ov)
    );
    chk!(
        s,
        e.kind_order() == ["design", "challenge", "implement", "review", "verify"],
        "job order: {:?}",
        e.kind_order()
    );
    let counts = e.job_counts();
    for k in ["research", "plan", "plan_check", "integrate", "select"] {
        chk!(
            s,
            !counts.contains_key(k),
            "no {k} job expected: {counts:?}"
        );
    }
    for k in ["design", "challenge", "implement", "review", "verify"] {
        chk!(s, counts.get(k) == Some(&1), "{k} jobs: {counts:?}");
    }
    // Independent providers: challenger != architect, reviewer != implementer.
    let (d, c) = (e.providers_of("design"), e.providers_of("challenge"));
    chk!(
        s,
        d == ["claude"] && c == ["codex"],
        "design {d:?} challenge {c:?}"
    );
    let (i, r) = (e.providers_of("implement"), e.providers_of("review"));
    chk!(
        s,
        i.len() == 1 && r.len() == 1 && i[0] != r[0],
        "implementer {i:?} and reviewer {r:?} share a provider"
    );
    for (persona, agent) in [
        ("architect", "architect"),
        ("challenger", "challenger"),
        ("implementer", "implementer"),
        ("reviewer", "reviewer"),
        ("tester", "tester"),
    ] {
        let got = e.assignment_of(persona).map(|a| a.0);
        chk!(
            s,
            got.as_deref() == Some(agent),
            "{persona}'s plan agent: {got:?}"
        );
    }
    // The service made the work plan and merged the candidate.
    let snap = e.snapshot();
    chk!(
        s,
        records_of(&snap, "task").len() == 1
            && records_of(&snap, "plan")[0].updated_by == "coordinator"
            && records_of(&snap, "candidate")[0].updated_by == "coordinator",
        "service-made task, work plan and candidate"
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["plan"] == "standard" && dec[0]["source"] == "user",
        "decisions {dec:?}"
    );
    // verify produced passing evidence for every criterion.
    let acc = e.acceptance();
    chk!(
        s,
        acc.to_string().contains("satisfied"),
        "acceptance view: {acc}"
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 3. full by default

/// No `selector.yaml`, no options: plan `full` at `medium`, no selector job,
/// the whole pipeline as before plans existed.
#[test]
fn default_full_plan_is_the_regression_anchor() {
    let mut e = new_env(kv_scenario());
    let mut s = Soft::new();
    let sel = e.json(&["selector", "show", "--json"]);
    chk!(
        s,
        !sel.b("exists"),
        "selector.yaml must not exist by default: {sel}"
    );
    e.start_plan("default", None, None, &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "full" && ov["plan"]["difficulty"] == "medium",
        "plan at start: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.kind_order()
            == [
                "research",
                "design",
                "challenge",
                "plan",
                "plan_check",
                "implement",
                "review",
                "integrate",
                "verify"
            ],
        "job order: {:?}",
        e.kind_order()
    );
    let want: std::collections::BTreeMap<String, usize> = [
        ("research", 1),
        ("design", 1),
        ("challenge", 1),
        ("plan", 1),
        ("plan_check", 1),
        ("implement", 2),
        ("review", 2),
        ("integrate", 1),
        ("verify", 1),
    ]
    .iter()
    .map(|(k, n)| ((*k).to_owned(), *n))
    .collect();
    chk!(
        s,
        e.job_counts() == want,
        "job counts: {:?}",
        e.job_counts()
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] == "default" && dec[0]["plan"] == "full",
        "decision: {dec:?}"
    );
    let ov = e.overview();
    chk!(
        s,
        ov["state"] == "completed"
            && ov["plan"]["source"] == "default"
            && phase_ids(&ov)
                == [
                    "research",
                    "design",
                    "breakdown",
                    "implement",
                    "integrate",
                    "verify"
                ],
        "final overview: {}",
        ov["plan"]
    );
    for j in e.activity().jobs {
        chk!(
            s,
            j.state.as_str() == "succeeded",
            "job {} ({}) is {}",
            j.id,
            j.kind,
            j.state
        );
    }
    s.finish(&e);
}

// ------------------------------------------------------------------ 8. skips

/// A rule's skip of `research`, and the same skip given explicitly: no
/// research job, everything else as in `full`.
#[test]
fn rule_skip_and_explicit_skip_of_research() {
    let mut e = new_env(kv_scenario());
    let mut s = Soft::new();
    e.selector_save(RULES_QUICK);

    // By the rule of the default difficulty.
    e.start_plan("by rule", None, None, &[]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["skipped"] == json!(["research"])
            && !phase_ids(&ov).contains(&"research".to_owned()),
        "rule skip: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] == "rule" && dec[0]["skipped"] == json!(["research"]),
        "rule decision {dec:?}"
    );
    chk!(
        s,
        !e.job_counts().contains_key("research")
            && e.kind_order()[0] == "design"
            && e.job_counts().get("verify") == Some(&1),
        "rule skip jobs: {:?} {:?}",
        e.kind_order(),
        e.job_counts()
    );

    // Explicit --skip at start (also beats a rule that skips nothing).
    e.selector_save("version: 1\nmode: fixed\nrules:\n  medium: {plan: full}\n");
    e.start_plan("explicit", Some("full"), None, &["research"]);
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["skipped"] == json!(["research"]) && ov["plan"]["source"] == "user",
        "explicit skip: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        !e.job_counts().contains_key("research") && e.kind_order()[0] == "design",
        "explicit skip jobs: {:?}",
        e.kind_order()
    );
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 1 && dec[0]["source"] == "user" && dec[0]["skipped"] == json!(["research"]),
        "explicit decision {dec:?}"
    );
    s.finish(&e);
}

/// An illegal skip is rejected when the objective is started, with an error
/// that names the problem, and no objective is created.
#[test]
fn illegal_selections_are_rejected_at_start() {
    let e = new_env(kv_scenario());
    let mut s = Soft::new();
    // implement cannot go while verify remains.
    let r = e.start_raw("illegal skip", Some("full"), None, &["implement"]);
    chk!(
        s,
        !r.ok && r.err.contains("implement") && r.err.to_lowercase().contains("skip"),
        "skipping implement: ok={} out={} err={}",
        r.ok,
        r.out,
        r.err
    );
    let r = e.start_raw("unknown skip", Some("full"), None, &["nope"]);
    chk!(
        s,
        !r.ok && r.err.contains("nope"),
        "unknown phase: ok={} err={}",
        r.ok,
        r.err
    );
    let r = e.start_raw("unknown plan", Some("nonesuch"), None, &[]);
    chk!(
        s,
        !r.ok && r.err.contains("nonesuch"),
        "unknown plan: ok={} err={}",
        r.ok,
        r.err
    );
    let r = e.start_raw("bad difficulty", Some("full"), Some("enormous"), &[]);
    chk!(
        s,
        !r.ok && r.err.contains("enormous"),
        "bad difficulty: ok={} err={}",
        r.ok,
        r.err
    );
    chk!(
        s,
        e.objectives().is_empty(),
        "no objective may exist after refused starts: {:?}",
        e.objectives()
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 9. check rounds

/// A design-only-checked plan with a bounded check.
fn check_plan(name: &str, rounds: u32, on_no_accord: &str) -> String {
    format!(
        "version: 1
name: {name}
description: design with a bounded check
acceptance: none
agents:
  architect: {{profile: claude}}
  challenger: {{profile: [claude, codex]}}
  implementer: {{profile: claude}}
phases:
  - id: design
    kind: design
    agent: architect
    check: {{agent: challenger, independent_provider: true, max_rounds: {rounds}, on_no_accord: {on_no_accord}}}
  - id: implement
    kind: implement
    agent: implementer
"
    )
}

fn challenger_scenario(verdicts: &[&str]) -> accord_e2e::scenario::Scenario {
    let mut sc = plan_scenario();
    sc.challenger_verdicts = verdicts.iter().map(|v| (*v).to_owned()).collect();
    sc
}

fn counts(e: &Env, kind: &str) -> usize {
    e.job_counts().get(kind).copied().unwrap_or(0)
}

/// `max_rounds: 2`, `on_no_accord: ask_human`: two rejections raise a
/// question with the three options; `continue` grants another two rounds,
/// after which it asks again; `stop` ends the objective.
#[test]
fn check_rounds_ask_human_continue_then_stop() {
    let mut e = new_env(challenger_scenario(&["challenge"]));
    let mut s = Soft::new();
    e.plan_save("tight", &check_plan("tight", 2, "ask_human"));
    e.start_plan("tight", Some("tight"), None, &[]);
    let q = e.wait_escalation("design_rounds");
    e.wait_waiting();
    chk!(
        s,
        Env::option_keys(&q) == ["continue", "accept", "stop"],
        "options: {:?}",
        Env::option_keys(&q)
    );
    chk!(
        s,
        counts(&e, "design") == 2 && counts(&e, "challenge") == 2 && counts(&e, "implement") == 0,
        "rounds before the question: {:?}",
        e.job_counts()
    );
    chk!(
        s,
        e.overview()["state"] == "waiting_input",
        "state {}",
        e.overview()["state"]
    );
    e.answer(q.s("id"), "continue", None);
    let q2 = e.wait_question(LONG_WAIT, |x| {
        x.s("escalation") == "design_rounds" && x.s("id") != q.s("id")
    });
    e.wait_waiting();
    chk!(
        s,
        counts(&e, "design") == 4 && counts(&e, "challenge") == 4,
        "continue grants exactly max_rounds more rounds: {:?}",
        e.job_counts()
    );
    e.answer(q2.s("id"), "stop", None);
    e.wait_state("cancelled", Duration::from_secs(60));
    std::thread::sleep(Duration::from_millis(600));
    chk!(
        s,
        counts(&e, "design") == 4 && counts(&e, "implement") == 0,
        "nothing runs after stop: {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

/// Accepting the author's latest design: the objections stay as
/// non-blocking findings, the user's approval is recorded and work goes on.
#[test]
fn check_rounds_ask_human_accept_latest() {
    let mut e = new_env(challenger_scenario(&["challenge"]));
    let mut s = Soft::new();
    e.plan_save("tight", &check_plan("tight", 2, "ask_human"));
    e.start_plan("tight", Some("tight"), None, &[]);
    let q = e.wait_escalation("design_rounds");
    e.answer(q.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
    let snap = e.snapshot();
    let findings = records_of(&snap, "finding");
    chk!(
        s,
        !findings.is_empty()
            && findings
                .iter()
                .all(|f| f.data.s("severity") == "non_blocking")
            && findings
                .iter()
                .any(|f| f.data.s("detail").contains("error handling")),
        "objections as non-blocking findings: {:?}",
        findings.iter().map(|f| &f.data).collect::<Vec<_>>()
    );
    let ap = approvals_for_target(&snap, "baseline");
    chk!(
        s,
        ap.iter()
            .any(|a| a.data.s("verdict") == "approve" && a.data.s("persona") == "user"),
        "the user approved the latest baseline: {:?}",
        ap.iter().map(|a| &a.data).collect::<Vec<_>>()
    );
    chk!(
        s,
        counts(&e, "design") == 2 && counts(&e, "implement") == 1,
        "jobs: {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

/// Free-text guidance (no option) hands the text to the author's next
/// prompt and grants another round.
#[test]
fn check_rounds_free_text_guidance_reaches_the_author() {
    let mut e = new_env(challenger_scenario(&["challenge", "challenge", "approve"]));
    let mut s = Soft::new();
    e.plan_save("tight", &check_plan("tight", 2, "ask_human"));
    e.start_plan("tight", Some("tight"), None, &[]);
    let q = e.wait_escalation("design_rounds");
    e.wait_waiting();
    e.must_cli(&[
        "answer",
        q.s("id"),
        "--text",
        "GUIDANCE-SPLIT-THE-PARSER from the user",
    ]);
    e.wait_completed(LONG_WAIT);
    let d = e.runs(job::DESIGN);
    chk!(s, d.len() == 3, "design runs: {}", d.len());
    if d.len() == 3 {
        chk!(
            s,
            !d[1].prompt.contains("GUIDANCE-SPLIT-THE-PARSER")
                && d[2].prompt.contains("GUIDANCE-SPLIT-THE-PARSER"),
            "guidance only in the round after the answer: r2={} r3={}",
            d[1].prompt.contains("GUIDANCE-SPLIT-THE-PARSER"),
            d[2].prompt.contains("GUIDANCE-SPLIT-THE-PARSER")
        );
    }
    chk!(
        s,
        counts(&e, "challenge") == 3 && counts(&e, "implement") == 1,
        "jobs {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

/// `on_no_accord: fail`: the objective fails, nobody is asked.
#[test]
fn check_rounds_on_no_accord_fail() {
    let mut e = new_env(challenger_scenario(&["challenge"]));
    let mut s = Soft::new();
    e.plan_save("tight", &check_plan("tight", 2, "fail"));
    e.start_plan("tight", Some("tight"), None, &[]);
    e.wait_state("failed", LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["status_reason"]
            .as_str()
            .unwrap_or("")
            .contains("design"),
        "status reason: {}",
        ov["status_reason"]
    );
    chk!(
        s,
        e.questions(true).is_empty() && counts(&e, "design") == 2 && counts(&e, "implement") == 0,
        "questions {:?} jobs {:?}",
        e.questions(true),
        e.job_counts()
    );
    s.finish(&e);
}

/// `on_no_accord: accept`: the latest design is accepted by the service and
/// the open objections become non-blocking findings.
#[test]
fn check_rounds_on_no_accord_accept() {
    let mut e = new_env(challenger_scenario(&["challenge"]));
    let mut s = Soft::new();
    e.plan_save("tight", &check_plan("tight", 2, "accept"));
    e.start_plan("tight", Some("tight"), None, &[]);
    e.wait_completed(LONG_WAIT);
    let snap = e.snapshot();
    let findings = records_of(&snap, "finding");
    chk!(
        s,
        !findings.is_empty()
            && findings
                .iter()
                .all(|f| f.data.s("severity") == "non_blocking")
            && findings
                .iter()
                .any(|f| f.data.s("detail").contains("error handling")),
        "objections: {:?}",
        findings.iter().map(|f| &f.data).collect::<Vec<_>>()
    );
    let ap = approvals_for_target(&snap, "baseline");
    chk!(
        s,
        ap.iter()
            .any(|a| a.data.s("verdict") == "approve" && a.data.s("persona") == "coordinator"),
        "the coordinator accepted: {:?}",
        ap.iter().map(|a| &a.data).collect::<Vec<_>>()
    );
    chk!(
        s,
        e.questions(true).is_empty() && counts(&e, "design") == 2,
        "questions {:?} jobs {:?}",
        e.questions(true),
        e.job_counts()
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 10. human approval

fn gated_plan() -> String {
    "version: 1
name: gated
description: design needs the user's approval
acceptance: none
agents:
  architect: {profile: claude}
  challenger: {profile: [claude, codex]}
  implementer: {profile: claude}
phases:
  - id: design
    kind: design
    agent: architect
    check: {agent: challenger, independent_provider: true}
    human: {approve: true}
  - id: implement
    kind: implement
    agent: implementer
"
    .to_owned()
}

/// `human.approve: true` on design: nothing is implemented before the user
/// approves; approving lets it through.
#[test]
fn human_approval_gate_approve() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.plan_save("gated", &gated_plan());
    e.start_plan("gated", Some("gated"), None, &[]);
    let q = e.wait_escalation("phase_approval");
    e.wait_waiting();
    chk!(
        s,
        Env::option_keys(&q) == ["approve", "reject"],
        "options {:?}",
        Env::option_keys(&q)
    );
    chk!(
        s,
        q.s("subject_id").starts_with("design:"),
        "approval subject names the phase and the exact record: {}",
        q.s("subject_id")
    );
    std::thread::sleep(Duration::from_millis(700));
    chk!(
        s,
        counts(&e, "implement") == 0 && counts(&e, "design") == 1 && counts(&e, "challenge") == 1,
        "before approval: {:?}",
        e.job_counts()
    );
    e.answer(q.s("id"), "approve", None);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        counts(&e, "implement") == 1 && counts(&e, "design") == 1,
        "after approval: {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

/// Rejecting with text reopens the design with the text as guidance; the new
/// baseline needs approving again.
#[test]
fn human_approval_gate_reject_reopens_design() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.plan_save("gated", &gated_plan());
    e.start_plan("gated", Some("gated"), None, &[]);
    let q1 = e.wait_escalation("phase_approval");
    e.answer(q1.s("id"), "reject", Some("NAME-THE-COLUMNS in the format"));
    let q2 = e.wait_question(LONG_WAIT, |q| {
        q.s("escalation") == "phase_approval" && q.s("id") != q1.s("id")
    });
    e.wait_waiting();
    let d = e.runs(job::DESIGN);
    chk!(s, d.len() == 2, "design runs {}", d.len());
    if d.len() == 2 {
        chk!(
            s,
            !d[0].prompt.contains("NAME-THE-COLUMNS") && d[1].prompt.contains("NAME-THE-COLUMNS"),
            "rejection text reaches the reopened design only"
        );
    }
    chk!(
        s,
        q2.s("subject_id") != q1.s("subject_id") && counts(&e, "implement") == 0,
        "second approval is for a new revision: {} vs {}; jobs {:?}",
        q1.s("subject_id"),
        q2.s("subject_id"),
        e.job_counts()
    );
    e.answer(q2.s("id"), "approve", None);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        counts(&e, "design") == 2 && counts(&e, "implement") == 1,
        "final jobs {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 11. tools, skills, handoff

const TOOLED: &str = "version: 1
name: tooled
description: tools, skills, instructions and a restricted handoff
acceptance: none
agents:
  implementer:
    profile: claude
    instructions: INSTR-IMPLEMENTER-XYZ keep it small
    tools: [\"Bash(cargo test:*)\"]
    tools_deny: [WebFetch]
    skills: [greeting]
    network: true
  reviewer:
    profile: codex
    instructions: INSTR-REVIEWER-XYZ be strict
    tools: [\"Read\"]
phases:
  - id: implement
    kind: implement
    agent: implementer
    tools: [\"Bash(make:*)\"]
    handoff: [objective]
    questions: forbidden
    check:
      agent: reviewer
      independent_provider: true
      handoff: [task, diff]
      tools: [\"Grep\"]
";

/// A plan's `tools`, `tools_deny`, `skills`, `instructions`, restricted
/// `handoff` and `questions: forbidden` all arrive in the launched worker.
#[test]
fn plan_tools_skills_instructions_and_handoff_reach_the_worker() {
    let mut scenario = plan_scenario();
    // The implementer has a locked list. The reviewer needs no additions.
    scenario.manager.push(accord_e2e::scenario::ManagerRun {
        reply: "[]".into(),
        ..Default::default()
    });
    let mut e = new_env(scenario);
    let mut s = Soft::new();
    e.skill_save(
        "greeting",
        "---\nname: greeting\ndescription: say hello\n---\nSKILL-GREETING-BODY: say hello politely.\n",
    );
    e.plan_save("tooled", TOOLED);
    e.start_plan("tooled", Some("tooled"), None, &[]);
    e.wait_completed(LONG_WAIT);

    assert_eq!(e.jobs_of("manage").len(), 1);
    let imp = e.runs(job::IMPLEMENT);
    let rev = e.runs(job::REVIEW);
    chk!(
        s,
        imp.len() == 1 && rev.len() == 1,
        "runs imp={} rev={}",
        imp.len(),
        rev.len()
    );
    if let (Some(i), Some(r)) = (imp.first(), rev.first()) {
        // provider tools (agent- and phase-level) and denials
        for t in ["Bash(cargo test:*)", "Bash(make:*)"] {
            chk!(
                s,
                i.allow_tools.iter().any(|x| x == t),
                "implementer tools {:?}",
                i.allow_tools
            );
        }
        chk!(
            s,
            i.deny_tools.iter().any(|x| x == "WebFetch"),
            "implementer denied tools {:?}",
            i.deny_tools
        );
        chk!(s, i.allow_network, "network is granted to the implementer");
        for t in ["Read", "Grep"] {
            chk!(
                s,
                r.allow_tools.iter().any(|x| x == t),
                "reviewer tools {:?}",
                r.allow_tools
            );
        }
        chk!(s, !r.allow_network, "no network for the reviewer");
        // Accord tools: the ask-question tool is gone for both (the phase forbids questions)
        chk!(
            s,
            !i.tools.iter().any(|t| t == "accord_ask_question")
                && i.tools.iter().any(|t| t == "accord_submit_task"),
            "implementer tools/list: {:?}",
            i.tools
        );
        chk!(
            s,
            !r.tools.iter().any(|t| t == "accord_ask_question")
                && r.tools.iter().any(|t| t == "accord_submit_verdict"),
            "reviewer tools/list: {:?}",
            r.tools
        );
        chk!(
            s,
            i.deny_tools
                .iter()
                .any(|t| t.ends_with("accord_ask_question")),
            "the provider is told to deny the ask-question tool: {:?}",
            i.deny_tools
        );
        // instructions and the skill (system prompt)
        chk!(
            s,
            i.system_prompt
                .contains("INSTR-IMPLEMENTER-XYZ keep it small")
                && !i.system_prompt.contains("INSTR-REVIEWER-XYZ"),
            "implementer system prompt:\n{}",
            i.system_prompt
        );
        chk!(
            s,
            i.system_prompt.contains("### greeting")
                && i.system_prompt.contains("SKILL-GREETING-BODY"),
            "the skill reaches the implementer:\n{}",
            i.system_prompt
        );
        chk!(
            s,
            r.system_prompt.contains("INSTR-REVIEWER-XYZ be strict")
                && !r.system_prompt.contains("SKILL-GREETING-BODY"),
            "reviewer system prompt:\n{}",
            r.system_prompt
        );
        chk!(
            s,
            i.system_prompt.contains("forbids questions"),
            "the rules say questions are forbidden"
        );
        // restricted handoff
        chk!(
            s,
            i.prompt.contains("\n## Objective\n")
                && !i.prompt.contains("## Acceptance criteria")
                && !i.prompt.contains("\n## Task\n"),
            "implementer handoff [objective]:\n{}",
            i.prompt
        );
        chk!(
            s,
            r.prompt.contains("\n## Task\n")
                && r.prompt.contains("## Change under review")
                && !r.prompt.contains("\n## Objective\n")
                && !r.prompt.contains("## Acceptance criteria"),
            "reviewer handoff [task, diff]:\n{}",
            r.prompt
        );
    }

    // The same agents on `quick` (questions allowed) do see the tool.
    e.start_plan("plain", Some("quick"), None, &[]);
    let q = e.wait_escalation("acceptance");
    e.wait_waiting();
    let plain = e
        .runs(job::IMPLEMENT)
        .into_iter()
        .find(|t| t.task_id != imp.first().map(|i| i.task_id.clone()).unwrap_or_default());
    chk!(
        s,
        plain
            .as_ref()
            .is_some_and(|t| t.tools.iter().any(|x| x == "accord_ask_question")
                && !t.prompt.contains("SKILL-GREETING-BODY")
                && t.allow_tools.is_empty()),
        "quick keeps the question tool and carries nothing of tooled: {:?}",
        plain.map(|t| (t.tools, t.allow_tools))
    );
    e.answer(q.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
    s.finish(&e);
}

/// A plan naming a skill that does not exist is refused when saved.
#[test]
fn plan_with_missing_skill_is_refused() {
    let e = new_env(plan_scenario());
    let r = e.plan_save_raw("tooled", TOOLED);
    assert!(
        !r.ok && r.err.contains("greeting"),
        "missing skill: ok={} out={} err={}",
        r.ok,
        r.out,
        r.err
    );
    let listed = e.plan_list();
    assert!(
        !listed.iter().any(|p| p["name"] == "tooled"),
        "refused plan must not be listed: {listed:?}"
    );
}

// ------------------------------------------------------------------ 12. re-plan

/// `accord objective plan` mid-flight: the removed phases' jobs are
/// cancelled, the kept results survive and the objective completes under the
/// new plan; after completion a re-plan is refused.
#[test]
fn replan_mid_flight_and_after_completion() {
    let mut sc = plan_scenario();
    sc.gates = vec![gate(job::PLAN, "plan-gate")];
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.start_plan("replanned", Some("full"), None, &[]);
    let mut plan_job = String::new();
    e.wait_until("planner running", LONG_WAIT, || {
        if let Some(j) = e
            .jobs_of("plan")
            .iter()
            .find(|j| j.state.as_str() == "running")
        {
            plan_job = j.id.clone();
            return true;
        }
        false
    });
    let before = e.snapshot();
    let baseline = records_of(&before, "baseline")
        .last()
        .map(|b| (b.id.clone(), b.rev, b.state.clone()))
        .expect("an approved baseline exists");
    chk!(
        s,
        baseline.2 == "approved",
        "baseline before re-plan: {baseline:?}"
    );
    chk!(
        s,
        e.runs(job::RESEARCH).len() == 1 && e.runs(job::CHALLENGE).len() == 1,
        "research and design finished before the re-plan"
    );

    // a plan with nothing to change is refused
    let r = e.cli(&["objective", "plan", &e.obj]);
    chk!(
        s,
        !r.ok,
        "re-plan without any option must fail: {} {}",
        r.out,
        r.err
    );

    e.must_cli(&[
        "objective",
        "plan",
        &e.obj,
        "--plan",
        "standard",
        "--reason",
        "smaller than it looked",
    ]);
    e.wait_until("planner job cancelled", Duration::from_secs(30), || {
        e.activity()
            .jobs
            .iter()
            .any(|j| j.id == plan_job && j.state.as_str() == "cancelled")
    });
    // The cancelled planner is still parked on its gate: the scheduler stops
    // its process at once (no lease renewal needed) and the attempt ends
    // while the gate is still closed.
    e.wait_until(
        "the cancelled attempt has ended",
        Duration::from_secs(60),
        || {
            e.attempts_of(&plan_job)
                .iter()
                .all(|a| a.state.as_str() != "running")
        },
    );
    // Opening the gate now changes nothing: no planner is left to submit,
    // and any late submission would be refused (token revoked).
    e.open_gate("plan-gate");
    std::thread::sleep(Duration::from_millis(500));
    let late: Vec<_> = e.trace().into_iter().filter(|t| t.job == "plan").collect();
    chk!(
        s,
        late.iter()
            .all(|t| t.mode.starts_with("error:") && t.mode.contains("unauthorized")),
        "the cancelled planner must not submit: {:?}",
        late.iter().map(|t| &t.mode).collect::<Vec<_>>()
    );
    let ov = e.overview();
    chk!(
        s,
        ov["plan"]["name"] == "standard" && phase_ids(&ov) == ["design", "implement", "verify"],
        "plan after re-plan: {}",
        ov["plan"]
    );
    e.wait_completed(LONG_WAIT);
    let after = e.snapshot();
    let b2 = records_of(&after, "baseline")
        .last()
        .map(|b| (b.id.clone(), b.rev, b.state.clone()))
        .expect("baseline");
    chk!(
        s,
        b2 == baseline,
        "the approved design survives: {baseline:?} -> {b2:?}"
    );
    let c = counts(&e, "design");
    chk!(
        s,
        c == 1 && counts(&e, "challenge") == 1 && counts(&e, "research") == 1,
        "kept phases are not redone: {:?}",
        e.job_counts()
    );
    chk!(
        s,
        counts(&e, "plan_check") == 0
            && counts(&e, "integrate") == 0
            && counts(&e, "implement") == 1,
        "jobs after re-plan: {:?}",
        e.job_counts()
    );
    let ov = e.overview();
    chk!(s, ov["state"] == "completed", "final state {}", ov["state"]);
    let dec = e.decisions();
    chk!(
        s,
        dec.len() == 2
            && dec[0]["plan"] == "full"
            && dec[1]["plan"] == "standard"
            && dec[1]["source"] == "user"
            && dec[1]["rationale"]
                .as_str()
                .unwrap_or("")
                .contains("smaller than it looked"),
        "decisions {dec:?}"
    );
    let planner_job_state = e
        .activity()
        .jobs
        .iter()
        .find(|j| j.id == plan_job)
        .map(|j| j.state.as_str().to_owned());
    chk!(
        s,
        planner_job_state.as_deref() == Some("cancelled"),
        "the planner job stays cancelled: {planner_job_state:?}"
    );

    // After completion the plan can no longer change.
    let r = e.cli(&["objective", "plan", &e.obj, "--plan", "quick"]);
    chk!(
        s,
        !r.ok,
        "re-planning a completed objective must be refused: {} {}",
        r.out,
        r.err
    );
    chk!(
        s,
        e.overview()["plan"]["name"] == "standard" && e.decisions().len() == 2,
        "plan is unchanged after the refusal"
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 13. immutability

fn mine(extra: &str, description: &str) -> String {
    format!(
        "version: 1
name: mine
description: {description}
acceptance: none
agents:
  architect: {{profile: claude}}
  challenger: {{profile: [claude, codex]}}
  implementer: {{profile: claude}}
phases:
{extra}  - id: implement
    kind: implement
    agent: implementer
"
    )
}

const MINE_DESIGN: &str = "  - id: design
    kind: design
    agent: architect
    check: {agent: challenger, independent_provider: true}
";

/// Editing a plan's YAML after an objective started does not touch that
/// objective; a new objective takes the new content; rolling the file back
/// gives the next objective the old content (same hash) again.
#[test]
fn plan_edits_never_touch_running_objectives() {
    let mut sc = plan_scenario();
    sc.gates = vec![gate(job::IMPLEMENT, "go")];
    let mut e = new_env(sc);
    let mut s = Soft::new();
    let c1 = e.plan_save("mine", &mine("", "version one"));
    let commit1 = c1.s("commit").to_owned();
    chk!(s, commit1.len() >= 7, "save returned a commit: {c1}");

    let o1 = e.start_plan("one", Some("mine"), None, &[]);
    e.wait_until("o1 implement running", LONG_WAIT, || {
        e.jobs_of("implement")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    let p1 = e.overview()["plan"].clone();

    let c2 = e.plan_save("mine", &mine(MINE_DESIGN, "version two"));
    chk!(
        s,
        c2.s("commit") != commit1,
        "the second save is a new commit: {c2}"
    );
    chk!(
        s,
        e.overview()["plan"] == p1 && phase_ids(&e.overview()) == ["implement"],
        "running objective 1 changed: {} vs {}",
        p1,
        e.overview()["plan"]
    );
    let o2 = e.start_plan("two", Some("mine"), None, &[]);
    let p2 = e.overview()["plan"].clone();
    chk!(
        s,
        phase_ids(&e.overview()) == ["design", "implement"] && p2["hash"] != p1["hash"],
        "objective 2 takes the new content: {p2}"
    );
    chk!(
        s,
        p2["config_commit"] == c2["commit"] && p1["config_commit"] == c1["commit"],
        "config commits: {} {} vs saves {} {}",
        p1["config_commit"],
        p2["config_commit"],
        c1["commit"],
        c2["commit"]
    );

    // Roll the file back: the third objective runs version one again.
    let rb = e.json(&[
        "plan",
        "rollback",
        &commit1,
        "--file",
        "plans/mine.yaml",
        "-m",
        "back to one",
    ]);
    chk!(s, rb.b("changed"), "rollback must record a commit: {rb}");
    let o3 = e.start_plan("three", Some("mine"), None, &[]);
    let p3 = e.overview()["plan"].clone();
    chk!(
        s,
        p3["hash"] == p1["hash"]
            && phase_ids(&e.overview()) == ["implement"]
            && p3["config_commit"] == rb["commit"],
        "objective 3 after the rollback: {p3} (rollback {rb})"
    );
    // History: three commits on the file, newest the rollback.
    let hist = e.json(&["plan", "history", "--file", "plans/mine.yaml"]);
    let subjects: Vec<&str> = hist
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| c.s("subject"))
        .collect();
    chk!(
        s,
        subjects.len() == 3 && subjects[0].to_lowercase().contains("roll")
            || subjects.first().is_some_and(|x| x.contains("back to one")),
        "history of the plan file: {subjects:?}"
    );

    e.open_gate("go");
    for (o, ph) in [(&o1, "implement"), (&o2, "design"), (&o3, "implement")] {
        e.obj = o.clone();
        e.wait_completed(LONG_WAIT);
        let ov = e.overview();
        chk!(
            s,
            phase_ids(&ov).first().map(String::as_str) == Some(ph),
            "{o}: phases {:?}",
            phase_ids(&ov)
        );
    }
    e.obj = o1.clone();
    chk!(
        s,
        e.overview()["plan"] == p1,
        "objective 1's plan is the one it started with, to the end"
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ 14. invalid plan on disk

/// A plan that was saved and then hand-edited into an invalid state is not
/// selectable, starting with it fails clearly, other plans keep working and
/// `plan list` reports it invalid. The hand edit is committed as an outside
/// edit.
#[test]
fn invalid_plan_on_disk_is_not_selectable() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.plan_save(
        "broken",
        &mine("", "valid once").replace("name: mine", "name: broken"),
    );
    e.plan_save(
        "good",
        &mine("", "stays valid").replace("name: mine", "name: good"),
    );
    e.hand_edit(
        "plans/broken.yaml",
        "version: 1\nname: broken\ndescription: now invalid\nacceptance: none\nagnts: {}\nphases: []\n",
    );

    let list = e.plan_list();
    let broken = list.iter().find(|p| p["name"] == "broken").cloned();
    chk!(
        s,
        broken
            .as_ref()
            .is_some_and(|b| b["valid"] == false && !b.a("problems").is_empty()),
        "plan list must show broken as invalid with problems: {broken:?}"
    );
    chk!(
        s,
        list.iter()
            .filter(|p| p["name"] == "good" || p["name"] == "quick" || p["name"] == "full")
            .all(|p| p["valid"] == true),
        "the other plans stay valid: {list:?}"
    );
    let shown = e.json(&["plan", "show", "broken", "--json"]);
    chk!(s, shown["valid"] == false, "plan show: {shown}");

    // Starting with it fails, clearly, and creates nothing.
    let r = e.start_raw("with broken", Some("broken"), None, &[]);
    chk!(
        s,
        !r.ok && r.err.contains("broken"),
        "start with the invalid plan: ok={} out={} err={}",
        r.ok,
        r.out,
        r.err
    );
    chk!(s, e.objectives().is_empty(), "no objective was created");

    // Other plans keep working, and so does the default.
    e.start_plan("with good", Some("good"), None, &[]);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.overview()["plan"]["name"] == "good",
        "good plan ran: {}",
        e.overview()["plan"]
    );

    // Not offered when the user is asked.
    e.selector_save("version: 1\nmode: ask\ndefault_plan: good\n");
    e.start_plan("asked", None, None, &[]);
    let q = e.wait_escalation("plan_selection");
    let keys = Env::option_keys(&q);
    chk!(
        s,
        keys.contains(&"plan:good".to_owned()) && !keys.contains(&"plan:broken".to_owned()),
        "options offered: {keys:?}"
    );
    e.answer(q.s("id"), "plan:good", None);
    e.wait_completed(LONG_WAIT);

    // The hand edit is in the history, marked as made outside Accord.
    let hist = e.json(&["plan", "history", "--file", "plans/broken.yaml"]);
    chk!(
        s,
        hist.as_array()
            .into_iter()
            .flatten()
            .any(|c| c["outside_edit"] == true),
        "outside edit recorded: {hist}"
    );
    s.finish(&e);
}

/// A new plan written by hand into the repository (no Accord surface) is
/// picked up, committed as "edited outside Accord", and runs.
#[test]
fn hand_edited_plan_is_picked_up() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.hand_edit(
        "plans/handmade.yaml",
        &mine("", "written with an editor").replace("name: mine", "name: handmade"),
    );
    let list = e.plan_list();
    chk!(
        s,
        list.iter()
            .any(|p| p["name"] == "handmade" && p["valid"] == true && p["source"] == "user"),
        "hand-written plan listed: {list:?}"
    );
    let hist = e.json(&["plan", "history", "--file", "plans/handmade.yaml"]);
    chk!(
        s,
        hist.as_array().is_some_and(|h| h.len() == 1
            && h[0]["outside_edit"] == true
            && h[0].s("subject").to_lowercase().contains("outside")),
        "history: {hist}"
    );
    e.start_plan("handmade", Some("handmade"), None, &[]);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.overview()["plan"]["name"] == "handmade" && e.overview()["state"] == "completed",
        "plan {}",
        e.overview()["plan"]
    );
    // An outside edit to an existing plan applies to the next objective.
    e.hand_edit(
        "plans/handmade.yaml",
        &mine(MINE_DESIGN, "edited again").replace("name: mine", "name: handmade"),
    );
    e.start_plan("handmade 2", Some("handmade"), None, &[]);
    chk!(
        s,
        phase_ids(&e.overview()) == ["design", "implement"],
        "second hand edit: {}",
        e.overview()["plan"]
    );
    e.wait_completed(LONG_WAIT);
    s.finish(&e);
}

// ------------------------------------------------------------------ 15. failing check

/// `acceptance: evidence` with `on_no_accord: accept`: when correction rounds
/// run out the latest result is "accepted" but a required criterion with
/// failing evidence still blocks completion.
#[test]
fn accepting_without_accord_never_overrides_a_failing_check() {
    let mut sc = plan_scenario();
    sc.open_findings = true;
    // The round-trip criterion can never pass.
    sc.checks[2].command = "false".into();
    let mut e = new_env(sc);
    let mut s = Soft::new();
    e.plan_save(
        "evid",
        "version: 1
name: evid
description: evidence with accepted corrections
acceptance: evidence
agents:
  implementer: {profile: claude}
  tester: {profile: [claude, codex]}
phases:
  - id: implement
    kind: implement
    agent: implementer
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 1
    on_no_accord: accept
",
    );
    e.start_plan("never green", Some("evid"), None, &[]);
    e.wait_state("blocked", LONG_WAIT);
    let ov = e.overview();
    chk!(
        s,
        ov["status_reason"]
            .as_str()
            .unwrap_or("")
            .contains("never overrides"),
        "status reason: {}",
        ov["status_reason"]
    );
    std::thread::sleep(Duration::from_millis(1200));
    let ov = e.overview();
    chk!(
        s,
        ov["state"] == "blocked" && ov["readiness"] == "not_ready",
        "must stay blocked: state={} readiness={}",
        ov["state"],
        ov["readiness"]
    );
    let acc = e.acceptance();
    chk!(
        s,
        acc.to_string().contains("failed"),
        "a required criterion is failed in the acceptance view: {acc}"
    );
    let snap = e.snapshot();
    chk!(
        s,
        records_of(&snap, "exception").is_empty(),
        "agents/plan cannot create an exception"
    );
    chk!(
        s,
        records_of(&snap, "finding").iter().any(|f| f
            .data
            .s("resolution")
            .starts_with("accepted without accord")),
        "the correction finding is marked accepted-without-accord: {:?}",
        records_of(&snap, "finding")
            .iter()
            .map(|f| (&f.state, f.data.s("resolution")))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        counts(&e, "verify") >= 2,
        "verification ran again after the correction: {:?}",
        e.job_counts()
    );
    s.finish(&e);
}

// ------------------------------------------------------------------ independent provider

/// `independent_provider: true` with no profile on another provider: the
/// objective is blocked (not silently run on one provider) and says why.
#[test]
fn independent_provider_without_an_eligible_profile_blocks() {
    let mut e = new_env(plan_scenario());
    let mut s = Soft::new();
    e.plan_save(
        "samesame",
        "version: 1
name: samesame
description: checker and author share the only provider
acceptance: none
agents:
  architect: {profile: claude}
  challenger: {profile: claude}
  implementer: {profile: claude}
phases:
  - id: design
    kind: design
    agent: architect
    check: {agent: challenger, independent_provider: true}
  - id: implement
    kind: implement
    agent: implementer
",
    );
    e.start_plan("no second provider", Some("samesame"), None, &[]);
    e.wait_until("the design has run", LONG_WAIT, || {
        counts(&e, "design") == 1
    });
    e.wait_until("the objective is stuck", LONG_WAIT, || {
        let ov = e.overview();
        ov["state"] == "blocked" || ov["state"] == "waiting_input"
    });
    std::thread::sleep(Duration::from_millis(800));
    let ov = e.overview();
    chk!(
        s,
        ov["state"] != "completed" && counts(&e, "challenge") == 0 && counts(&e, "implement") == 0,
        "no challenger may run on the author's provider: state {} jobs {:?}",
        ov["state"],
        e.job_counts()
    );
    chk!(
        s,
        !ov["status_reason"].as_str().unwrap_or("").is_empty()
            || !ov["open_questions"].as_array().is_none_or(Vec::is_empty),
        "the user is told why: {ov}"
    );
    s.finish(&e);
}
