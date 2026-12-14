//! A persistently failing required check: readiness, the escalation and the
//! user's explicit exception.

use std::time::Duration;

use accord_core::Config;
use accord_e2e::scenario::{ImplRound, Scenario};
use serde_json::{Value, json};

use crate::chk;
use crate::defect::{crit_status, defect_scenario};
use crate::harness::*;
use crate::kv::*;

/// Every task is approved, but the tester's real round-trip check keeps
/// failing (the corrective task changes nothing that matters) and the tester
/// opens no finding of its own, so the coordinator has to notice the failing
/// evidence itself.
fn persistent_failure_scenario() -> Scenario {
    let mut sc = defect_scenario();
    sc.open_findings = false;
    sc.implement.insert(
        "fix-*".into(),
        vec![ImplRound {
            // Each corrective task (one more after the architect's ruling)
            // leaves its own note.
            files: [(
                "NOTES.md".to_owned(),
                "tried {task_key}; still failing\n".to_owned(),
            )]
            .into(),
            summary: "Investigated; no code change fixes the round trip yet".into(),
            ..ImplRound::default()
        }],
    );
    sc
}

/// Runs until the correction bound is exhausted (and the one more round the
/// architect's ruling grants, the full plan's `{consult: design}` step): all
/// work approved, candidate 3
/// built and failing, the user asked what to do.
fn drive_to_failed_escalation() -> (Env, Value, Value) {
    let mut e = Env::new(persistent_failure_scenario(), |c: &mut Config| {
        c.limits.max_correction_rounds = 1
    });
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "correction_rounds");
    e.wait_state("waiting_input", Duration::from_secs(30));
    let acc = e.acceptance();
    let rt = crit_status(&acc, "round trip");
    if rt.s("status") != "failed" {
        panic!(
            "round-trip criterion is {:?}, want failed\n{}",
            rt.s("status"),
            e.diagnostics()
        );
    }
    (e, acc, q)
}

/// With all tasks approved and a built candidate, a persistently failing
/// required criterion keeps the objective not ready and `failed`; the
/// correction bound escalates to the user.
#[test]
fn failed_check_blocks_readiness_despite_approvals() {
    let (e, acc, q) = drive_to_failed_escalation();
    let mut s = Soft::new();
    let rt = crit_status(&acc, "round trip");
    let ev = &rt["evidence"];
    chk!(
        s,
        ev.s("result") == "fail"
            && ev.b("current")
            && !ev.s("procedure").is_empty()
            && rt.n("evidence_count") == 3,
        "failed criterion must rest on current failing evidence (3 runs): {ev} count={}",
        rt.n("evidence_count")
    );
    for p in ["writer:", "reader:"] {
        chk!(
            s,
            crit_status(&acc, p).s("status") == "satisfied",
            "{p} criterion is {}",
            crit_status(&acc, p).s("status")
        );
    }
    let w = e.work();
    chk!(
        s,
        w.a("tasks").len() == 4,
        "want original 2 tasks + 1 corrective + 1 after the ruling, got {}",
        w.a("tasks").len()
    );
    for tk in w.a("tasks") {
        chk!(
            s,
            tk.b("approved") && tk.s("state") == "approved",
            "task {} should be approved: {tk}",
            tk.s("key")
        );
    }
    chk!(
        s,
        !w.s("current_candidate_id").is_empty(),
        "no current candidate"
    );
    let ov = e.overview();
    chk!(
        s,
        ov.s("state") != "completed"
            && ov.s("readiness") != "ready"
            && acc.s("readiness") != "ready",
        "approved work with a failing required check is not ready: {}/{}",
        ov.s("state"),
        ov.s("readiness")
    );
    chk!(
        s,
        q.a("options").len() >= 2 && !q.s("recommendation").is_empty(),
        "escalation question incomplete: {q}"
    );
    let mut kinds = Vec::new();
    for g in acc.a("gaps") {
        kinds.push(g.s("kind").to_owned());
        if g.s("kind") == "criterion" {
            chk!(
                s,
                g.s("record_id") == rt.s("criterion_id") && g.b("exceptable"),
                "criterion gap: {g}"
            );
        }
    }
    chk!(
        s,
        contains(&kinds, "criterion")
            && contains(&kinds, "finding")
            && contains(&kinds, "question"),
        "gaps should include the failing criterion, the findings and the open question: {kinds:?}"
    );
    // The coordinator must not loop on its own while waiting for the user.
    // First let the last worker process end (its job turns succeeded when the
    // service sees the exit, after the state we waited on), then give a
    // runaway coordinator time to show itself.
    e.wait_until("no job queued or running", LONG_WAIT, || {
        !e.activity()
            .jobs
            .iter()
            .any(|j| matches!(j.state.as_str(), "queued" | "running"))
    });
    e.settle_trace(true);
    std::thread::sleep(Duration::from_millis(1500));
    for j in e.activity().jobs {
        chk!(
            s,
            !matches!(j.state.as_str(), "queued" | "running"),
            "unexpected pending job {} ({})",
            j.id,
            j.kind
        );
    }
    // Each candidate was verified once, by a run that completed.
    let ver: Vec<_> = e
        .trace()
        .into_iter()
        .filter(|t| t.job == "verify")
        .collect();
    chk!(
        s,
        ver.len() == 3 && ver.iter().all(|t| t.mode == "ok"),
        "want 3 completed verifications (candidates 1 to 3), got {:?}",
        ver.iter().map(|t| &t.mode).collect::<Vec<_>>()
    );
    for j in e.jobs_of("verify") {
        chk!(
            s,
            j.state.as_str() == "succeeded" && j.attempts_used() == 1,
            "verify job {} is {} after {} attempt(s)",
            j.id,
            j.state,
            j.attempts_used()
        );
    }
    let fv = e.view("findings");
    chk!(
        s,
        fv.n("blocking_open") == 3,
        "want 3 blocking findings (one per failed candidate), got {}: {}",
        fv.n("blocking_open"),
        fv["groups"]
    );
    s.finish(&e);
}

/// Only the user's explicit exception turns a failing required criterion into
/// ready_with_accepted_exceptions, and agent credentials cannot produce one.
#[test]
fn accepted_exception_path() {
    let (e, acc, q) = drive_to_failed_escalation();
    let mut s = Soft::new();
    let obj = e.obj.clone();
    let rt = crit_status(&acc, "round trip").clone();
    let crit = rt.s("criterion_id").to_owned();
    let url = e.url();

    // Agent-driven attempts to accept an exception are refused.
    let args =
        json!({"objective_id": obj, "criteria": [crit], "rationale": "agent says it is fine"});
    let forged = [("no token", None), ("bogus token", Some("deadbeef"))];
    for (name, tok) in forged {
        match mcp_call(&url, tok, "accord_accept_exception", args.clone()) {
            Ok(v) => s.push(format!("{name}: exception was accepted: {v}")),
            Err((code, msg)) => chk!(
                s,
                code == "unauthorized" || code == "forbidden",
                "{name}: want unauthorized, got {code}: {msg}"
            ),
        }
    }
    let ov = e.overview();
    chk!(
        s,
        ov.s("state") != "completed" && ov.s("readiness") == "not_ready",
        "agent path changed readiness: {}/{}",
        ov.s("state"),
        ov.s("readiness")
    );

    // The user's explicit, named exception does. It must name the criterion
    // AND every blocking finding; the open escalation question must be
    // answered too.
    let r = e.cli(&[
        "exception",
        "accept",
        "--objective",
        &obj,
        "--criterion",
        "crit_nonexistent",
        "--rationale",
        "x",
    ]);
    chk!(
        s,
        !r.ok,
        "exception for an unknown criterion was accepted ({})",
        r.out
    );
    let r = e.cli(&[
        "exception",
        "accept",
        "--objective",
        &obj,
        "--criterion",
        &crit,
    ]);
    chk!(s, !r.ok, "exception without a rationale was accepted");
    e.must_cli(&[
        "exception",
        "accept",
        "--objective",
        &obj,
        "--criterion",
        &crit,
        "--rationale",
        "Round trip is out of scope for this release; reader and writer are used independently.",
    ]);
    let ov = e.overview();
    chk!(
        s,
        ov.s("readiness") == "not_ready" && ov.s("state") != "completed",
        "excepting only the criterion must not be enough (findings and the question remain): {}/{}",
        ov.s("state"),
        ov.s("readiness")
    );
    let fv = e.view("findings");
    let mut fids = Vec::new();
    for g in fv.a("groups") {
        for f in g.a("findings") {
            if f.s("severity") == "blocking" {
                fids.push(f.s("id").to_owned());
            }
        }
    }
    let mut args = vec![
        "exception",
        "accept",
        "--objective",
        &obj,
        "--rationale",
        "Known failing check, accepted for this release.",
    ];
    for f in &fids {
        args.extend(["--finding", f]);
    }
    e.must_cli(&args);
    // Structural gaps (the open question) can never be excepted.
    chk!(
        s,
        e.overview().s("readiness") == "not_ready",
        "an open question must still block readiness: {}",
        e.overview().s("readiness")
    );
    e.answer(
        q.s("id"),
        "continue",
        Some("Accepting the failure instead; no more correction rounds."),
    );
    e.wait_state("completed", Duration::from_secs(30));
    let ov = e.overview();
    chk!(
        s,
        ov.s("readiness") == "ready_with_accepted_exceptions",
        "readiness {}, want ready_with_accepted_exceptions",
        ov.s("readiness")
    );
    let n = e.trace_for("implement").len();
    chk!(
        s,
        n == 4,
        "continuing must not start more corrective work for excepted findings: {n} implement runs"
    );
    let acc = e.acceptance();
    chk!(
        s,
        acc.s("readiness") == "ready_with_accepted_exceptions",
        "acceptance readiness {}",
        acc.s("readiness")
    );
    let rt = crit_status(&acc, "round trip").clone();
    chk!(
        s,
        rt.s("status") == "failed"
            && rt.b("excepted")
            && !rt.s("exception_id").is_empty()
            && rt["evidence"].s("result") == "fail",
        "the criterion must still read failed, but excepted: {rt}"
    );
    for g in acc.a("gaps") {
        chk!(
            s,
            !g.s("exception_id").is_empty(),
            "gap not covered by an exception: {g}"
        );
    }
    let dec = e.view("decisions");
    chk!(
        s,
        dec.a("exceptions").len() == 2 && dec.a("answered_questions").len() == 1,
        "decisions view: {} exceptions, {} answered questions",
        dec.a("exceptions").len(),
        dec.a("answered_questions").len()
    );
    if !rt.s("exception_id").is_empty() {
        let rec = e.history(rt.s("exception_id"));
        chk!(
            s,
            rec.revisions.len() == 1 && rec.revisions[0].actor == "user",
            "exception must be recorded as the user's act"
        );
    }

    // Revoking the criterion's exception reopens the gap.
    let eid = rt.s("exception_id").to_owned();
    e.must_cli(&["exception", "revoke", &eid, "--reason", "changed my mind"]);
    e.wait_until(
        "readiness to drop after revoking the exception",
        Duration::from_secs(30),
        || e.overview().s("readiness") == "not_ready",
    );
    let ov = e.overview();
    chk!(
        s,
        ov.s("state") != "completed",
        "objective stays completed after an exception it relied on was revoked: {}/{}",
        ov.s("state"),
        ov.s("readiness")
    );
    s.finish(&e);
}
