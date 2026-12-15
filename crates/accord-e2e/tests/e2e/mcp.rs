//! What only the MCP architecture can break: persona-filtered tools, the
//! terminal tool as the sole way to finish a job, replay, attempt-scoped
//! tokens and service-owned commits.

use std::time::Duration;

use accord_e2e::scenario::{Crash, Gate, TraceLine, job, mode};
use serde_json::json;

use crate::chk;
use crate::harness::*;
use crate::kv::*;

fn crash(job_kind: &str, key_prefix: &str, times: i64, mode: &str) -> Crash {
    Crash {
        job: job_kind.into(),
        key_prefix: key_prefix.into(),
        times,
        mode: mode.into(),
    }
}

fn with_mode<'a>(tr: &'a [TraceLine], job_kind: &str, m: &str) -> Vec<&'a TraceLine> {
    tr.iter()
        .filter(|t| t.job == job_kind && t.modes.iter().any(|x| x == m))
        .collect()
}

fn run(sc: accord_e2e::scenario::Scenario) -> Env {
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e
}

/// A reviewer calling an implementer tool and an implementer calling a user
/// tool get "unknown tool" and nothing changes; the tool list never offered
/// those tools in the first place.
#[test]
fn off_persona_tool_calls_are_unknown_and_change_nothing() {
    let mut sc = kv_scenario();
    sc.crashes = vec![
        crash(job::REVIEW, "t1-writer", 1, mode::OFF_PERSONA),
        crash(job::IMPLEMENT, "t1-writer", 1, mode::OFF_PERSONA),
        crash(job::RESEARCH, "", 1, mode::OFF_PERSONA),
    ];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let tr = e.trace();
    for (kind, must_probe) in [
        (job::REVIEW, "accord_submit_task"),
        (job::IMPLEMENT, "accord_accept_exception"),
        (job::RESEARCH, "accord_propose_design"),
    ] {
        let runs = with_mode(&tr, kind, mode::OFF_PERSONA);
        chk!(
            s,
            runs.len() == 1,
            "{kind}: want one off-persona run, got {}",
            runs.len()
        );
        for r in runs {
            chk!(
                s,
                r.probes.contains_key(must_probe),
                "{kind}: {must_probe} was not probed: {:?}",
                r.probes
            );
            for (tool, code) in &r.probes {
                chk!(
                    s,
                    code == "unknown_tool",
                    "{kind} calling {tool}: {code}, want unknown_tool"
                );
                chk!(
                    s,
                    !contains(&r.tools, tool),
                    "{kind} was offered {tool} in tools/list"
                );
            }
            chk!(
                s,
                contains(&r.tools, "accord_checkin"),
                "{kind}: accord_checkin missing from tools/list {:?}",
                r.tools
            );
            chk!(s, r.mode == "ok", "{kind}: the run ended {:?}", r.mode);
        }
    }
    // Nothing changed: no exceptions, no findings, the planned work only.
    let snap = e.snapshot();
    chk!(
        s,
        records_of(&snap, "exception").is_empty(),
        "an exception was recorded"
    );
    chk!(
        s,
        records_of(&snap, "finding").is_empty(),
        "a finding appeared: {}",
        records_of(&snap, "finding").len()
    );
    chk!(
        s,
        records_of(&snap, "task").len() == 2,
        "tasks: {}",
        records_of(&snap, "task").len()
    );
    chk!(
        s,
        records_of(&snap, "criterion").len() == 3,
        "criteria: {}",
        records_of(&snap, "criterion").len()
    );
    chk!(
        s,
        e.overview().s("readiness") == "ready",
        "readiness {}",
        e.overview().s("readiness")
    );
    s.finish(&e);
}

/// While the reviewer is still running, an off-persona call does not move the
/// task: it stays in review at the gate.
#[test]
fn off_persona_reviewer_cannot_finish_the_task() {
    let mut sc = kv_scenario();
    sc.crashes = vec![crash(job::REVIEW, "t1-writer", 1, mode::OFF_PERSONA)];
    sc.gates = vec![Gate {
        job: job::REVIEW.into(),
        key_prefix: "t1-writer".into(),
        skip: 0,
        name: "rev".into(),
    }];
    let e = run(sc);
    // The probes happen before the gate: the reviewer is parked there.
    e.wait_until("the reviewer to be running", LONG_WAIT, || {
        e.jobs_of("review")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    std::thread::sleep(Duration::from_millis(800));
    let mut s = Soft::new();
    let w = e.work();
    let t1 = w
        .a("tasks")
        .iter()
        .find(|t| t.s("key") == "t1-writer")
        .cloned()
        .unwrap_or_default();
    chk!(
        s,
        t1.s("state") == "in_review",
        "task state {:?} while its reviewer sits at the gate",
        t1.s("state")
    );
    chk!(
        s,
        records_of(&e.snapshot(), "approval")
            .iter()
            .all(|a| a.data.s("target_kind") != "task"),
        "a task approval exists before any reviewer finished"
    );
    e.open_gate("rev");
    e.wait_completed(LONG_WAIT);
    let tr = e.trace();
    let probed = with_mode(&tr, job::REVIEW, mode::OFF_PERSONA);
    chk!(
        s,
        probed.len() == 1 && probed[0].probes.values().all(|c| c == "unknown_tool"),
        "probes: {:?}",
        probed.iter().map(|p| &p.probes).collect::<Vec<_>>()
    );
    s.finish(&e);
}

/// The worker does all the work, claims success in its final message and
/// never calls the terminal tool: the attempt fails, is retried with
/// feedback and nothing counts as done in between.
#[test]
fn silent_worker_is_retried_with_feedback() {
    let mut sc = kv_scenario();
    sc.crashes = vec![crash(job::IMPLEMENT, "t1-writer", 1, mode::SILENT)];
    // Let the first (silent) run through and park the second.
    sc.gates = vec![Gate {
        job: job::IMPLEMENT.into(),
        key_prefix: "t1-writer".into(),
        skip: 1,
        name: "again".into(),
    }];
    let e = run(sc);
    let mut s = Soft::new();
    let mut jid = String::new();
    e.wait_until("the silent attempt to fail", LONG_WAIT, || {
        let Some(j) = e.jobs_of("implement").into_iter().find(|j| j.attempts >= 2) else {
            return false;
        };
        jid = j.id.clone();
        e.attempts_of(&jid)
            .first()
            .is_some_and(|a| a.state.as_str() == "failed")
    });
    std::thread::sleep(Duration::from_millis(500));
    let t1 = e
        .work()
        .a("tasks")
        .iter()
        .find(|t| t.s("key") == "t1-writer")
        .cloned()
        .unwrap_or_default();
    chk!(
        s,
        t1.s("state") == "implementing",
        "task is {:?} though no report was submitted",
        t1.s("state")
    );
    chk!(
        s,
        !t1.b("approved"),
        "the task was approved without a report"
    );
    chk!(
        s,
        e.jobs_of("review").is_empty(),
        "a review started for work that was never submitted"
    );
    let ats = e.attempts_of(&jid);
    chk!(
        s,
        ats[0]
            .error
            .starts_with("worker exited without submitting a result"),
        "first attempt error {:?}",
        ats[0].error
    );
    e.open_gate("again");
    e.wait_completed(LONG_WAIT);
    let ats = e.attempts_of(&jid);
    chk!(
        s,
        ats.len() == 2 && ats[1].state.as_str() == "succeeded",
        "attempts: {:?}",
        ats.iter()
            .map(|a| (a.n, a.state.as_str()))
            .collect::<Vec<_>>()
    );
    let tr = e.trace();
    let t1runs: Vec<&TraceLine> = tr
        .iter()
        .filter(|t| t.job == "implement" && t.task_key == "t1-writer")
        .collect();
    chk!(s, t1runs.len() == 2, "t1 implement runs: {}", t1runs.len());
    if t1runs.len() == 2 {
        chk!(
            s,
            t1runs[0].mode == "silent" && !t1runs[0].retry,
            "first run: mode {:?} retry {}",
            t1runs[0].mode,
            t1runs[0].retry
        );
        chk!(
            s,
            t1runs[1].mode == "ok" && t1runs[1].retry,
            "the retry was not given feedback about the missing report: {:?}",
            t1runs[1]
        );
    }
    s.finish(&e);
}

/// Calling the terminal tool twice with the same arguments applies it once.
#[test]
fn terminal_tool_called_twice_is_applied_once() {
    let mut sc = kv_scenario();
    sc.crashes = vec![
        crash(job::RESEARCH, "", 0, mode::DOUBLE),
        crash(job::REVIEW, "", 0, mode::DOUBLE),
        crash(job::IMPLEMENT, "", 0, mode::DOUBLE),
    ];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let tr = e.trace();
    for k in [job::RESEARCH, job::REVIEW, job::IMPLEMENT] {
        let runs = with_mode(&tr, k, mode::DOUBLE);
        chk!(s, !runs.is_empty(), "no {k} runs");
        for r in runs {
            chk!(
                s,
                r.second_call == "replayed",
                "{k}: second call was {:?}, want replayed",
                r.second_call
            );
        }
    }
    let snap = e.snapshot();
    let briefs = records_of(&snap, "brief");
    chk!(
        s,
        briefs.len() == 1 && briefs[0].rev == 1,
        "briefs: {:?}",
        briefs.iter().map(|b| (&b.id, b.rev)).collect::<Vec<_>>()
    );
    let mut per_task = std::collections::BTreeMap::<String, i64>::new();
    for a in records_of(&snap, "approval") {
        if a.data.s("target_kind") == "task" && a.data.s("persona") == "reviewer" {
            *per_task
                .entry(a.data["target"].s("id").to_owned())
                .or_default() += 1;
        }
    }
    chk!(
        s,
        per_task.len() == 2 && per_task.values().all(|n| *n == 1),
        "reviewer approvals per task: {per_task:?}"
    );
    for t in records_of(&snap, "task") {
        chk!(s, t.rev <= 6, "task {} was revised {} times", t.id, t.rev);
    }
    s.finish(&e);
}

/// A second terminal call with different arguments in the same attempt is
/// not applied.
#[test]
fn bug_second_brief_in_one_attempt_revises_the_brief() {
    let mut sc = kv_scenario();
    sc.crashes = vec![crash(job::RESEARCH, "", 0, mode::DOUBLE_DIFF)];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let tr = e.trace();
    let runs = with_mode(&tr, job::RESEARCH, mode::DOUBLE_DIFF);
    chk!(s, runs.len() == 1, "research runs: {}", runs.len());
    for r in runs {
        chk!(
            s,
            r.second_call.starts_with("error:"),
            "second call with other arguments was {:?}",
            r.second_call
        );
    }
    let snap = e.snapshot();
    let briefs = records_of(&snap, "brief");
    chk!(
        s,
        briefs.len() == 1 && briefs[0].rev == 1,
        "the brief was revised: {:?}",
        briefs.iter().map(|b| (&b.id, b.rev)).collect::<Vec<_>>()
    );
    s.finish(&e);
}

/// An attempt token is useless once the attempt finished, and forged tokens
/// are refused outright.
#[test]
fn stale_attempt_token_is_rejected() {
    let mut sc = kv_scenario();
    sc.crashes = vec![
        crash(job::RESEARCH, "", 1, mode::STASH_TOKEN),
        crash(job::IMPLEMENT, "t1-writer", 1, mode::STASH_TOKEN),
    ];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let toks = e.stashed_tokens();
    chk!(s, toks.len() == 2, "stashed tokens: {}", toks.len());
    let before = e.snapshot().records.len();
    let url = e.url();
    for (name, tok) in &toks {
        chk!(s, !tok.trim().is_empty(), "token {name} is empty");
        let r = mcp_call(&url, Some(tok.trim()), "accord_checkin", json!({}));
        chk!(
            s,
            matches!(&r, Err((c, _)) if c == "unauthorized"),
            "{name}: check-in with a finished attempt's token: {r:?}"
        );
        let r = mcp_call(
            &url,
            Some(tok.trim()),
            "accord_submit_brief",
            json!({"summary": "late", "body": "late"}),
        );
        chk!(
            s,
            matches!(&r, Err((c, _)) if c == "unauthorized"),
            "{name}: terminal call with a finished attempt's token: {r:?}"
        );
    }
    for (name, tok) in [
        ("empty", ""),
        ("random", "0123456789abcdef"),
        ("long", &"f".repeat(64)),
    ] {
        let r = mcp_call(&url, Some(tok), "accord_checkin", json!({}));
        chk!(
            s,
            matches!(&r, Err((c, _)) if c == "unauthorized"),
            "{name} token: {r:?}"
        );
    }
    let r = mcp_call(&url, None, "accord_checkin", json!({}));
    chk!(
        s,
        matches!(&r, Err((c, _)) if c == "unauthorized"),
        "no token: {r:?}"
    );
    chk!(
        s,
        e.snapshot().records.len() == before,
        "a refused call changed the board"
    );
    s.finish(&e);
}

/// A worker that reports and then exits non-zero still counts: the report is
/// what matters, not the exit status.
#[test]
fn exit_status_after_report_is_irrelevant() {
    let mut sc = kv_scenario();
    sc.crashes = vec![crash(job::IMPLEMENT, "t1-writer", 1, mode::EXIT_AFTER)];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let jobs: Vec<_> = e.jobs_of("implement").into_iter().collect();
    for j in &jobs {
        chk!(
            s,
            j.state.as_str() == "succeeded" && j.attempts == 1,
            "job {} is {} after {} attempts",
            j.id,
            j.state,
            j.attempts
        );
        for a in e.attempts_of(&j.id) {
            chk!(
                s,
                a.state.as_str() == "succeeded",
                "attempt {} of {} is {} ({:?})",
                a.n,
                j.id,
                a.state,
                a.error
            );
        }
    }
    let tr = e.trace();
    chk!(
        s,
        with_mode(&tr, job::IMPLEMENT, mode::EXIT_AFTER).len() == 1,
        "the exiting run is missing from the trace"
    );
    chk!(
        s,
        e.questions(true).is_empty(),
        "the user was bothered: {:?}",
        e.questions(true)
    );
    chk!(
        s,
        e.overview().s("readiness") == "ready",
        "readiness {}",
        e.overview().s("readiness")
    );
    s.finish(&e);
}

/// An implementer or integrator passing a bogus `commit` argument cannot
/// influence what is recorded: the service reads the worktree's HEAD.
#[test]
fn bogus_commit_argument_cannot_influence_the_candidate() {
    let mut sc = kv_scenario();
    sc.crashes = vec![
        crash(job::IMPLEMENT, "", 0, mode::BOGUS_COMMIT),
        crash(job::INTEGRATE, "", 0, mode::BOGUS_COMMIT),
    ];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let tr = e.trace();
    let snap = e.snapshot();
    let bogus = "0123456789abcdef0123456789abcdef01234567";
    for k in [job::IMPLEMENT, job::INTEGRATE] {
        let runs = with_mode(&tr, k, mode::BOGUS_COMMIT);
        chk!(s, !runs.is_empty(), "no {k} runs");
        for r in runs {
            chk!(
                s,
                r.bogus != "accepted",
                "{k}: the terminal call with a `commit` argument was accepted"
            );
            chk!(s, r.mode == "ok", "{k}: the run ended {:?}", r.mode);
        }
    }
    let cands = records_of(&snap, "candidate");
    assert_eq!(cands.len(), 1, "candidates: {}", cands.len());
    let c = cands[0];
    let cc = c.data.s("commit");
    chk!(s, cc != bogus && cc.len() >= 40, "candidate commit {cc:?}");
    let tip = e.git(&e.repo, &["rev-parse", c.data.s("branch")]);
    chk!(
        s,
        tip == cc,
        "candidate commit {cc} is not the tip {tip} of {}",
        c.data.s("branch")
    );
    if let Some(r) = with_mode(&tr, job::INTEGRATE, mode::BOGUS_COMMIT).first() {
        chk!(
            s,
            r.head == cc,
            "candidate commit {cc} differs from the integrator's worktree HEAD {}",
            r.head
        );
    }
    for t in records_of(&snap, "task") {
        let tc = t.data.s("candidate_commit");
        chk!(
            s,
            tc != bogus && !tc.is_empty(),
            "task {} commit {tc:?}",
            t.data.s("title")
        );
        let tip = e.git(&e.repo, &["rev-parse", t.data.s("branch")]);
        chk!(
            s,
            tip == tc,
            "task {} commit {tc} is not its branch tip {tip}",
            t.data.s("title")
        );
        let key = if t.data.s("title") == "Writer" {
            "t1-writer"
        } else {
            "t2-reader"
        };
        if let Some(r) = with_mode(&tr, job::IMPLEMENT, mode::BOGUS_COMMIT)
            .into_iter()
            .find(|r| r.task_key == key)
        {
            chk!(
                s,
                r.head == tc,
                "task {key} commit {tc} differs from the worktree HEAD {}",
                r.head
            );
        }
    }
    s.finish(&e);
}

/// A reviewer that approves but also files a blocking finding is recorded as
/// challenging, with the reason on the record.
#[test]
fn approve_with_blocking_finding_is_a_challenge() {
    let mut sc = kv_scenario();
    sc.review_blocking
        .insert("t1-writer".into(), vec![true, false]);
    // Park any follow-up implementation (rework or corrective task) so the
    // picture after the challenge is stable while it is inspected.
    sc.gates = vec![
        Gate {
            job: job::IMPLEMENT.into(),
            key_prefix: "t1-writer".into(),
            skip: 1,
            name: "rework".into(),
        },
        Gate {
            job: job::IMPLEMENT.into(),
            key_prefix: "fix-".into(),
            skip: 0,
            name: "fix".into(),
        },
    ];
    let e = run(sc);
    let mut s = Soft::new();
    e.wait_until("the reviewer's verdict on t1", LONG_WAIT, || {
        records_of(&e.snapshot(), "approval")
            .iter()
            .any(|a| a.data.s("target_kind") == "task" && a.data.s("persona") == "reviewer")
    });
    let snap = e.snapshot();
    let first = records_of(&snap, "approval")
        .into_iter()
        .find(|a| a.data.s("target_kind") == "task" && a.data.s("persona") == "reviewer")
        .expect("review approval");
    chk!(
        s,
        first.data.s("verdict") == "challenge",
        "the approval with a blocking finding was recorded as {:?}",
        first.data.s("verdict")
    );
    chk!(
        s,
        first
            .data
            .s("rationale")
            .contains("downgraded to challenge"),
        "rationale does not say why: {:?}",
        first.data.s("rationale")
    );
    let fs = records_of(&snap, "finding");
    chk!(
        s,
        fs.iter().any(|f| f.data.s("severity") == "blocking"),
        "the blocking finding is missing: {}",
        fs.len()
    );
    let w = e.work();
    let t1 = w
        .a("tasks")
        .iter()
        .find(|t| t.s("key") == "t1-writer")
        .cloned()
        .unwrap_or_default();
    chk!(
        s,
        !t1.b("approved"),
        "task approved despite the blocking finding: {t1}"
    );
    s.finish(&e);
}

/// Work left uncommitted by the implementer is committed by the service when
/// the task is submitted; the candidate contains it.
#[test]
fn uncommitted_work_is_committed_by_the_service() {
    let mut sc = kv_scenario();
    for rounds in sc.implement.values_mut() {
        for r in rounds {
            r.no_commit = true;
        }
    }
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let snap = e.snapshot();
    let c = records_of(&snap, "candidate")
        .into_iter()
        .next()
        .expect("candidate");
    let cc = c.data.s("commit").to_owned();
    for p in [
        "src/writer.sh",
        "src/reader.sh",
        "tests/test_writer.sh",
        "tests/test_reader.sh",
    ] {
        chk!(
            s,
            e.in_commit(&cc, p),
            "{p} is missing from the candidate commit {cc}"
        );
    }
    for t in records_of(&snap, "task") {
        let tc = t.data.s("candidate_commit");
        let tip = e.git(&e.repo, &["rev-parse", t.data.s("branch")]);
        chk!(
            s,
            !tc.is_empty() && tip == tc,
            "task {}: recorded commit {tc:?}, branch tip {tip}",
            t.data.s("title")
        );
    }
    for t in e.trace_for("implement") {
        chk!(
            s,
            t.head.is_empty() || t.head.len() >= 40,
            "implementer HEAD {:?}",
            t.head
        );
    }
    s.finish(&e);
}

/// Same as above for the reviewer's verdict and the implementer's submission:
/// one attempt yields one verdict and one submission.
#[test]
fn second_verdict_or_submission_in_one_attempt_is_not_applied() {
    let mut sc = kv_scenario();
    sc.crashes = vec![
        crash(job::REVIEW, "", 0, mode::DOUBLE_DIFF),
        crash(job::IMPLEMENT, "", 0, mode::DOUBLE_DIFF),
    ];
    let e = run(sc);
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let tr = e.trace();
    for k in [job::REVIEW, job::IMPLEMENT] {
        for r in with_mode(&tr, k, mode::DOUBLE_DIFF) {
            chk!(
                s,
                r.second_call.starts_with("error:"),
                "{k} {}: second call with other arguments was {:?}",
                r.task_key,
                r.second_call
            );
        }
    }
    let snap = e.snapshot();
    let mut per_task = std::collections::BTreeMap::<String, i64>::new();
    for a in records_of(&snap, "approval") {
        if a.data.s("target_kind") == "task" && a.data.s("persona") == "reviewer" {
            *per_task
                .entry(a.data["target"].s("id").to_owned())
                .or_default() += 1;
        }
    }
    chk!(
        s,
        per_task.len() == 2 && per_task.values().all(|n| *n == 1),
        "reviewer verdicts per task: {per_task:?}"
    );
    s.finish(&e);
}
