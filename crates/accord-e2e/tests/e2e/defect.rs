//! Milestone 4: a cross-component defect only the system check can see.

use std::collections::BTreeMap;
use std::time::Duration;

use accord_e2e::scenario::{Check, Gate, ImplRound, PlanTask, Scenario};
use serde_json::Value;

use crate::chk;
use crate::harness::*;
use crate::kv::*;

/// A writer emitting `key=value` and a reader parsing `key: value`. Each
/// passes its own unit checks and its reviewer approves; only the end-to-end
/// round-trip check can see the incompatibility.
pub fn defect_scenario() -> Scenario {
    Scenario {
        plan: vec![
            PlanTask {
                key: "t1-writer".into(),
                title: "Writer".into(),
                description: "Implement src/writer.sh and its test.".into(),
                criteria: vec!["writer:".into()],
                deps: vec![],
                tests: "make test".into(),
            },
            PlanTask {
                key: "t2-reader".into(),
                title: "Reader".into(),
                description: "Implement src/reader.sh and its test.".into(),
                criteria: vec!["reader:".into(), "round trip".into()],
                deps: vec![],
                tests: "make test".into(),
            },
        ],
        implement: BTreeMap::from([
            (
                "t1-writer".to_owned(),
                vec![round(
                    &[
                        ("src/writer.sh", WRITER_SH),
                        ("tests/test_writer.sh", WRITER_TEST),
                    ],
                    "Added the writer",
                )],
            ),
            (
                "t2-reader".to_owned(),
                vec![round(
                    &[
                        ("src/reader.sh", READER_COLON),
                        ("tests/test_reader.sh", READER_COLON_TEST),
                    ],
                    "Added the reader",
                )],
            ),
            // The corrective task: build on the failing candidate, make the reader accept both forms.
            (
                "fix-*".to_owned(),
                vec![round(
                    &[
                        ("src/reader.sh", READER_BOTH),
                        ("tests/test_reader.sh", READER_BOTH_TEST),
                    ],
                    "Reader now accepts key=value as emitted by the writer",
                )],
            ),
        ]),
        checks: vec![
            Check {
                match_: "writer:".into(),
                command: CHECK_WRITER.into(),
            },
            Check {
                match_: "reader:".into(),
                command: reader_check(": "),
            },
            Check {
                match_: "round trip".into(),
                command: CHECK_ROUND.into(),
            },
        ],
        open_findings: true,
        ..Scenario::default()
    }
}

pub fn crit_status<'a>(v: &'a Value, text_prefix: &str) -> &'a Value {
    v.a("criteria")
        .iter()
        .find(|c| c.s("text").starts_with(text_prefix))
        .unwrap_or(&Value::Null)
}

/// All tasks pass their own checks and are approved, the system check fails,
/// the failure is routed to a corrective task, a new candidate is built,
/// verification is rerun against it, and the history of the failure stays
/// intact.
fn milestone4(tester_files_finding: bool) {
    let mut sc = defect_scenario();
    sc.open_findings = tester_files_finding;
    sc.gates = vec![
        Gate {
            job: "implement".into(),
            key_prefix: "fix-".into(),
            name: "fix".into(),
            skip: 0,
        },
        Gate {
            job: "verify".into(),
            key_prefix: String::new(),
            name: "verify2".into(),
            skip: 1,
        },
    ];
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    let mut s = Soft::new();

    // ---- Phase A: cand1 fails verification; the fix task is held at its gate.
    let mut acc_a = Value::Null;
    let mut work_a = Value::Null;
    e.wait_until(
        "failing round-trip evidence and a corrective task implementing",
        LONG_WAIT,
        || {
            // Sample the work view FIRST: the corrective task only exists once
            // the tester's terminal report was processed, and the gate then
            // holds it, so an acceptance view read afterwards is stable and
            // reflects that terminal state (the other way round it could be
            // the pre-terminal view with partial evidence).
            let Some(w) = e.try_json(&["board", &obj, "work"]) else {
                return false;
            };
            let ok = w
                .a("tasks")
                .iter()
                .any(|t| !t.s("corrects_finding").is_empty() && t.s("state") == "implementing");
            if !ok {
                return false;
            }
            let Some(a) = e.try_json(&["board", &obj, "acceptance"]) else {
                return false;
            };
            let ev = &crit_status(&a, "round trip")["evidence"];
            let ok = !ev.is_null() && ev.s("result") == "fail";
            if ok {
                acc_a = a;
                work_a = w;
            }
            ok
        },
    );
    let st = e.overview();
    chk!(
        s,
        st.s("state") == "active" && st.s("readiness") != "ready",
        "objective must not be ready while a required criterion fails: state={} readiness={}",
        st.s("state"),
        st.s("readiness")
    );
    chk!(
        s,
        acc_a.s("readiness") != "ready" && !acc_a.a("gaps").is_empty(),
        "acceptance says ready despite the failure: {acc_a}"
    );
    // While the corrective task is unfinished the failure stays visible: the
    // criterion reads failed (not missing_work), naming the failing candidate
    // and the corrective task in progress.
    let rt = crit_status(&acc_a, "round trip");
    chk!(
        s,
        rt.s("status") == "failed",
        "round-trip criterion status {} during the fix, want failed",
        rt.s("status")
    );
    let cand1 = work_a
        .a("candidates")
        .first()
        .map(|c| c.s("id").to_owned())
        .unwrap_or_default();
    chk!(
        s,
        !cand1.is_empty()
            && rt.s("reason").contains(&cand1)
            && rt.s("reason").contains("Corrective task"),
        "failed reason should name the failing candidate and the corrective task: {:?}",
        rt.s("reason")
    );
    let rev = &rt["evidence"];
    chk!(
        s,
        rev.s("result") == "fail"
            && !rev.s("procedure").is_empty()
            && !rev.s("candidate_commit").is_empty()
            && !rev.a("artifacts").is_empty(),
        "failed criterion lacks its failing evidence: {rev}"
    );
    for p in ["writer:", "reader:"] {
        let c = crit_status(&acc_a, p);
        chk!(
            s,
            c.s("status") != "satisfied" && c["evidence"].s("result") == "pass",
            "{p} criterion on the superseded-to-be candidate: {} {}",
            c.s("status"),
            c["evidence"]
        );
    }
    // Everything the reviewers saw was approved, yet the objective is not done.
    let mut approved = 0;
    for tk in work_a.a("tasks") {
        if tk.s("corrects_finding").is_empty() {
            chk!(
                s,
                tk.b("approved"),
                "original task {} not approved",
                tk.s("key")
            );
            approved += 1;
        }
    }
    chk!(
        s,
        approved == 2
            && work_a.a("candidates").len() == 1
            && work_a.a("candidates")[0].s("build_result") == "pass",
        "work view at failure: tasks approved={approved} candidates={}",
        work_a["candidates"]
    );
    // Blocking code finding routed to the corrective task.
    let fv_a = e.view("findings");
    assert!(
        fv_a.n("blocking_open") == 1
            && fv_a.a("groups").len() == 1
            && fv_a.a("groups")[0].s("state") == "routed",
        "findings view at failure: {fv_a}"
    );
    let fnd = fv_a.a("groups")[0].a("findings")[0].clone();
    chk!(
        s,
        fnd.s("route") == "code"
            && fnd.s("severity") == "blocking"
            && !fnd.s("corrective_task_id").is_empty()
            && fnd.a("criteria").len() == 1
            && fnd.a("criteria")[0] == rt.s("criterion_id")
            && fnd.s("candidate_id") == cand1,
        "finding: {fnd} (candidate {cand1}, criterion {})",
        rt.s("criterion_id")
    );
    let fix_task = work_a
        .a("tasks")
        .iter()
        .find(|t| t.s("id") == fnd.s("corrective_task_id"))
        .cloned()
        .unwrap_or(Value::Null);
    chk!(
        s,
        fix_task.s("corrects_finding") == fnd.s("id")
            && !fix_task.a("criteria").is_empty()
            && !fix_task["implementer"].is_null()
            && !fix_task["reviewer"].is_null()
            && fix_task["implementer"].s("provider") != fix_task["reviewer"].s("provider"),
        "corrective task: {fix_task}"
    );
    let fail_evidence_id = rev.s("id").to_owned();
    e.open_gate("fix");

    // ---- Phase B: candidate 2 exists but has not been verified: old evidence is stale, not counted.
    let mut acc_b = Value::Null;
    e.wait_until(
        "a second candidate awaiting verification",
        LONG_WAIT,
        || {
            let Some(a) = e.try_json(&["board", &obj, "acceptance"]) else {
                return false;
            };
            let ok =
                !a.s("current_candidate_id").is_empty() && a.s("current_candidate_id") != cand1;
            if ok {
                acc_b = a;
            }
            ok
        },
    );
    for c in acc_b.a("criteria") {
        chk!(
            s,
            c.s("status") == "stale_evidence",
            "criterion {:?} is {} on the new unverified candidate; want stale_evidence",
            c.s("text"),
            c.s("status")
        );
        chk!(
            s,
            !c["evidence"].is_null()
                && !c["evidence"].b("current")
                && c["evidence"].s("candidate_id") == cand1,
            "criterion {:?} should show only the old candidate's evidence as not current: {}",
            c.s("text"),
            c["evidence"]
        );
    }
    chk!(
        s,
        acc_b.s("readiness") != "ready" && e.overview().s("state") != "completed",
        "must not be ready on stale evidence"
    );
    e.open_gate("verify2");

    // ---- Phase C: reverified, ready.
    e.wait_completed(LONG_WAIT);
    let acc = e.acceptance();
    assert!(
        acc.s("readiness") == "ready"
            && acc.a("gaps").is_empty()
            && acc.s("current_candidate_id") != cand1
            && acc.s("current_candidate_id") == acc_b.s("current_candidate_id"),
        "final acceptance: {acc}"
    );
    for c in acc.a("criteria") {
        let ev = &c["evidence"];
        chk!(
            s,
            c.s("status") == "satisfied"
                && ev.s("result") == "pass"
                && ev.b("current")
                && ev.s("candidate_id") == acc.s("current_candidate_id")
                && c.n("evidence_count") == 2,
            "final criterion {:?}: status={} count={} evidence={ev}",
            c.s("text"),
            c.s("status"),
            c.n("evidence_count")
        );
    }
    let ov = e.overview();
    chk!(
        s,
        ov.s("state") == "completed" && ov.s("readiness") == "ready",
        "final: {}/{}",
        ov.s("state"),
        ov.s("readiness")
    );

    // Candidates: the old one superseded, the new one includes the corrective task.
    let snap = e.snapshot();
    let cands = records_of(&snap, "candidate");
    assert_eq!(cands.len(), 2, "want 2 candidates");
    let (c1, c2) = (&cands[0].data, &cands[1].data);
    chk!(
        s,
        cands[0].id == cand1
            && cands[0].state == "superseded"
            && cands[1].state == "built"
            && c1.s("commit") != c2.s("commit"),
        "candidates: {}/{} {}/{}",
        cands[0].id,
        cands[0].state,
        cands[1].id,
        cands[1].state
    );
    chk!(
        s,
        c1.a("tasks").len() == 2 && c2.a("tasks").len() == 3,
        "candidate tasks: {} then {}",
        c1.a("tasks").len(),
        c2.a("tasks").len()
    );
    chk!(
        s,
        c2.a("tasks")
            .iter()
            .any(|tc| tc.s("task_id") == fnd.s("corrective_task_id")),
        "candidate 2 does not include the corrective task {}",
        fnd.s("corrective_task_id")
    );
    // The corrective task was independently reviewed (different provider, approved on a real passing make test).
    for tl in e.trace_for("review") {
        if tl.task_key.starts_with("fix-") {
            chk!(
                s,
                tl.verdict == "approve",
                "fix review verdict {}",
                tl.verdict
            );
            chk!(
                s,
                tl.provider != fix_task["implementer"].s("provider"),
                "fix reviewed by its own provider"
            );
        }
    }
    // Verification ran twice, each time in a new session, and each run
    // completed: the first one recorded evidence for every criterion on
    // candidate 1 (including the failure) and finished its verification.
    let ver: Vec<_> = e
        .trace()
        .into_iter()
        .filter(|t| t.job == "verify")
        .collect();
    assert!(
        ver.len() == 2 && ver[0].session != ver[1].session && !ver[0].resume && !ver[1].resume,
        "verify runs: {ver:?}"
    );
    chk!(
        s,
        assignments_of(&e.activity(), accord_core::Persona::Tester).len() == 2,
        "want a new tester assignment per candidate"
    );
    chk!(
        s,
        ver[0].result.contains("=fail") && !ver[1].result.contains("=fail"),
        "verify results should go from failing to passing: {:?} then {:?}",
        ver[0].result,
        ver[1].result
    );
    chk!(
        s,
        ver.iter().all(|t| t.mode == "ok"),
        "every tester run must complete: {:?}",
        ver.iter().map(|t| &t.mode).collect::<Vec<_>>()
    );
    let on_cand1 = records_of(&snap, "evidence")
        .iter()
        .filter(|r| r.data.s("candidate_id") == cand1)
        .count();
    chk!(
        s,
        on_cand1 == 3,
        "want evidence for all 3 criteria on candidate 1 from its one verification, got {on_cand1}"
    );
    // One failure ⇒ one blocking finding ⇒ one corrective task.
    let findings = records_of(&snap, "finding");
    chk!(
        s,
        findings.len() == 1,
        "want exactly one finding, got {}: {:?}",
        findings.len(),
        findings
            .iter()
            .map(|f| f.data.s("title"))
            .collect::<Vec<_>>()
    );
    let fixes = records_of(&snap, "task")
        .iter()
        .filter(|t| !t.data.s("corrects_finding").is_empty())
        .count();
    chk!(
        s,
        fixes == 1,
        "want exactly one corrective task, got {fixes}"
    );

    // ---- History is intact.
    let f = e.history(fnd.s("id"));
    chk!(
        s,
        f.record.state == "resolved" && f.revisions.len() >= 3,
        "finding history: state={} revisions={}",
        f.record.state,
        f.revisions.len()
    );
    let states: Vec<&str> = f.revisions.iter().map(|r| r.state.as_str()).collect();
    chk!(
        s,
        states.join(",") == "open,routed,resolved",
        "finding revisions: {states:?}"
    );
    chk!(
        s,
        f.record
            .data
            .s("resolution")
            .contains(fnd.s("corrective_task_id")),
        "resolution does not name the corrective task: {:?}",
        f.record.data.s("resolution")
    );
    let fv_b = e.view("findings");
    chk!(
        s,
        fv_b.n("blocking_open") == 0
            && fv_b.a("groups").len() == 1
            && fv_b.a("groups")[0].s("state") == "resolved",
        "final findings view: {fv_b}"
    );
    let evh = e.history(&fail_evidence_id);
    chk!(
        s,
        evh.record.state == "recorded" && evh.revisions.len() == 1,
        "evidence must be immutable and kept: {:?}",
        evh.record
    );
    chk!(
        s,
        evh.record.data.s("result") == "fail" && evh.record.data.s("candidate_id") == cand1,
        "the failing evidence changed: {}",
        evh.record.data
    );
    let evidence = records_of(&snap, "evidence");
    chk!(
        s,
        evidence.len() == 6,
        "want 6 evidence records (3 criteria x 2 candidates), got {}",
        evidence.len()
    );
    let fails = evidence
        .iter()
        .filter(|r| r.data.s("result") == "fail")
        .count();
    chk!(
        s,
        fails == 1,
        "want exactly one failing evidence record, got {fails}"
    );
    // Event log still tells the story.
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    let mut after = 0i64;
    loop {
        let pg = e.json(&[
            "events",
            "--consumer",
            "e2e-reader",
            "--objective",
            &obj,
            "--after",
            &after.to_string(),
            "--limit",
            "500",
        ]);
        for ev in pg.a("events") {
            *types.entry(ev.s("type").to_owned()).or_default() += 1;
            if ev.s("record_id") == fail_evidence_id {
                chk!(
                    s,
                    ev.s("type") == "record.created",
                    "failing evidence has an unexpected event {}",
                    ev.s("type")
                );
            }
        }
        if !pg.b("more") {
            break;
        }
        after = pg.n("next_seq");
    }
    for want in [
        "record.created",
        "record.updated",
        "job.queued",
        "job.started",
        "job.succeeded",
        "report.accepted",
        "assignment.created",
    ] {
        chk!(
            s,
            types.get(want).copied().unwrap_or(0) > 0,
            "event log lacks {want}: {types:?}"
        );
    }
    // Jobs: every job succeeded; the run created 2 verify and 2 integrate jobs.
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let act = e.activity();
    for j in &act.jobs {
        *kinds.entry(j.kind.as_str().to_owned()).or_default() += 1;
        chk!(
            s,
            j.state.as_str() == "succeeded",
            "job {} ({}) {}",
            j.id,
            j.kind,
            j.state
        );
        if j.kind.as_str() == "verify" {
            chk!(
                s,
                j.attempts_used() == 1,
                "verify job {} took {} attempts",
                j.id,
                j.attempts_used()
            );
        }
    }
    let k = |n: &str| kinds.get(n).copied().unwrap_or(0);
    chk!(
        s,
        k("verify") == 2 && k("integrate") == 2 && k("implement") == 3 && k("review") == 3,
        "job kinds: {kinds:?}"
    );
    s.finish(&e);
}

/// The failure is noticed by the coordinator itself (the tester records the
/// failing evidence but opens no finding).
#[test]
fn milestone4_cross_component_defect() {
    milestone4(false);
}

/// The same flow when the tester, as its prompt tells it, records the failing
/// evidence and then opens a blocking finding for it. Regression test for a
/// former bug: the coordinator reacted to the failing evidence at once,
/// opened its own finding and corrective task, and the tester's finding
/// (lacking `candidate_id`) got a second corrective task. Now the attempt's
/// partial results wait for its terminal report, the tester's finding names
/// the candidate under verification, and it is the only finding.
#[test]
fn bug_milestone4_tester_finding_duplicates_coordinator_finding() {
    milestone4(true);
}

/// The corrective task's prompt tells the implementer to build on top of the
/// failing candidate, so its worktree must start from the candidate's code.
#[test]
fn corrective_task_builds_on_candidate() {
    let mut e = new_env(defect_scenario());
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_until(
        "the corrective task's implementer to have run",
        LONG_WAIT,
        || {
            e.trace_for("implement")
                .iter()
                .any(|t| t.task_key.starts_with("fix-"))
        },
    );
    let mut s = Soft::new();
    for tl in e.trace_for("implement") {
        if !tl.task_key.starts_with("fix-") {
            continue;
        }
        for f in ["src/writer.sh", "src/reader.sh"] {
            chk!(
                s,
                contains(&tl.tree, f),
                "corrective task worktree starts without {f} (tracked files: {:?}); its prompt says to build on the candidate",
                tl.tree
            );
        }
    }
    let _ = (Duration::ZERO, ImplRound::default());
    s.finish(&e);
}

/// The tester records failing evidence for the first criterion (all
/// criteria are verified on the same candidate, so it must be able to record
/// the rest and complete its verification). Regression test for a former
/// bug: the coordinator reacted to the failing evidence at once, opened a
/// finding and a corrective task, which made the candidate non-current while
/// the tester was still working, so its remaining `accord_record_evidence`
/// calls and its `accord_complete_verification` were rejected ("there is no
/// current built candidate").
#[test]
fn bug_tester_blocked_after_failing_evidence() {
    let mut sc = defect_scenario();
    sc.open_findings = false;
    sc.gates = vec![Gate {
        job: "implement".into(),
        key_prefix: "fix-".into(),
        name: "fix".into(),
        skip: 0,
    }];
    let mut e = new_env(sc);
    let c = kv_criteria();
    // The failing system criterion comes first.
    let crits = [c[2].as_str(), c[0].as_str(), c[1].as_str()];
    let obj = e.start_objective("kv toolkit", &crits);
    // The trace line is written by the worker after its terminal report; the
    // job turns succeeded when the service sees the process end. Wait for both.
    e.wait_until("the first verification to end", LONG_WAIT, || {
        e.trace().iter().any(|t| t.job == "verify")
            && e.jobs_of("verify")
                .iter()
                .any(|j| j.state.as_str() == "succeeded")
    });
    // Hold the corrective task so the picture is stable.
    let mut s = Soft::new();
    let snap = e.snapshot();
    let cand1 = records_of(&snap, "candidate")
        .first()
        .map(|c| c.id.clone())
        .expect("candidate");
    let for_cand1 = records_of(&snap, "evidence")
        .iter()
        .filter(|r| r.data.s("candidate_id") == cand1)
        .count();
    chk!(
        s,
        for_cand1 == 3,
        "want evidence for all 3 criteria on the first candidate, got {for_cand1}"
    );
    let tr: Vec<_> = e
        .trace()
        .into_iter()
        .filter(|t| t.job == "verify")
        .collect();
    chk!(
        s,
        tr[0].mode == "ok",
        "the first tester run ended with {:?}",
        tr[0].mode
    );
    let first = e
        .jobs_of("verify")
        .into_iter()
        .min_by_key(|j| j.created_at)
        .expect("verify job");
    chk!(
        s,
        first.state.as_str() == "succeeded",
        "the first verify job is {} (error {:?})",
        first.state,
        first.error
    );
    let _ = obj;
    e.open_gate("fix");
    s.finish(&e);
}
