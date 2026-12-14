//! Budgets, cancellation, provider independence, idempotency, restarts, the
//! operational surface, timeouts and the concurrency limit.

use std::time::Duration;

use accord_core::Config;

use accord_e2e::scenario::{Gate, ImplRound, PlanTask, job};
use serde_json::Value;

use crate::chk;
use crate::harness::*;
use crate::kv::*;

fn gate(job: &str, key_prefix: &str, name: &str) -> Gate {
    Gate {
        job: job.into(),
        key_prefix: key_prefix.into(),
        skip: 0,
        name: name.into(),
    }
}

fn no_work_pending(s: &mut Soft, e: &Env, why: &str) {
    for j in e.activity().jobs {
        chk!(
            s,
            !matches!(j.state.as_str(), "queued" | "running"),
            "job {} ({}) is {} {why}",
            j.id,
            j.kind,
            j.state
        );
    }
}

/// Exhausting max_objective_attempts fails the objective with a reason and
/// stops all work.
#[test]
fn objective_attempt_budget() {
    let mut e = Env::new(kv_scenario(), |c: &mut Config| {
        c.limits.max_objective_attempts = 3
    });
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_state("failed", LONG_WAIT);
    let mut s = Soft::new();
    let ov = e.overview();
    chk!(
        s,
        ov.s("status_reason").contains("attempt budget exhausted")
            && ov["budget"].n("attempts") >= 3
            && ov["budget"].n("max_attempts") == 3,
        "failed without a clear reason: {:?} budget={}",
        ov.s("status_reason"),
        ov["budget"]
    );
    let n = e.trace().len();
    std::thread::sleep(Duration::from_millis(1200));
    chk!(
        s,
        e.trace().len() == n && n <= 3,
        "work continued after the budget was spent: {n} then {} runs",
        e.trace().len()
    );
    no_work_pending(&mut s, &e, "on a failed objective");
    s.finish(&e);
}

/// Cancelling while a worker runs stops everything; the in-flight worker's
/// late report must not change the board.
#[test]
fn cancel_objective_mid_job() {
    let mut sc = kv_scenario();
    sc.gates = vec![gate(job::DESIGN, "", "design")];
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_until("design running", LONG_WAIT, || {
        e.jobs_of("design")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    e.must_cli(&["objective", "cancel", &obj, "--reason", "e2e cancel"]);
    e.wait_state("cancelled", Duration::from_secs(30));
    e.open_gate("design");
    std::thread::sleep(Duration::from_secs(2));
    let mut s = Soft::new();
    let snap = e.snapshot();
    let n = records_of(&snap, "baseline").len() + records_of(&snap, "section").len();
    chk!(
        s,
        n == 0,
        "the cancelled objective's worker still changed the board ({n} design records)"
    );
    chk!(
        s,
        e.overview().s("state") == "cancelled",
        "state {}",
        e.overview().s("state")
    );
    no_work_pending(&mut s, &e, "after cancel");
    for k in ["challenge", "plan"] {
        chk!(s, e.trace_for(k).is_empty(), "{k} ran after cancel");
    }
    // A cancelled objective cannot be resumed.
    let _ = e.cli(&["objective", "resume", &obj]);
    chk!(
        s,
        e.overview().s("state") == "cancelled",
        "resume revived a cancelled objective"
    );
    s.finish(&e);
}

fn single_provider(allow_same: bool) -> impl FnOnce(&mut Config) {
    move |c| {
        c.providers.remove("codex");
        // The built-in plans name the profile "codex"; it now runs on
        // the only provider (as every role did with roles set to claude).
        if let Some(p) = c.profiles.get("claude").cloned() {
            c.profiles.insert("codex".into(), p);
        }
        c.allow_same_provider = allow_same;
    }
}

/// With one provider only, independence cannot be satisfied, so the
/// objective is blocked (not silently run on one provider).
#[test]
fn no_independent_provider() {
    let mut e = Env::new(kv_scenario(), single_provider(false));
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_state("blocked", LONG_WAIT);
    let mut s = Soft::new();
    chk!(
        s,
        e.overview()
            .s("status_reason")
            .contains("no_independent_provider"),
        "status reason {:?}",
        e.overview().s("status_reason")
    );
    std::thread::sleep(Duration::from_millis(800));
    let n = e.trace_for("challenge").len() + e.trace_for("plan").len();
    chk!(s, n == 0, "the challenge ran on the architect's provider");
    s.finish(&e);
}

/// The explicit opt-out lets one provider play both.
#[test]
fn allow_same_provider() {
    let mut e = Env::new(kv_scenario(), single_provider(true));
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    for t in e.trace() {
        chk!(
            s,
            t.provider == "claude",
            "unexpected provider {}",
            t.provider
        );
    }
    s.finish(&e);
}

/// A retried create with the same request ID is replayed, not duplicated;
/// reuse with different content is refused.
#[test]
fn request_id_idempotency() {
    let mut sc = kv_scenario();
    sc.gates = vec![gate(job::RESEARCH, "", "never")]; // keep the objective quiet
    let e = new_env(sc);
    let repo = e.repo.display().to_string();
    let crit = format!("unit:{CRIT_WRITER}");
    let create = |title: &str, rid: &str| {
        e.cli(&[
            "objective",
            "create",
            "--title",
            title,
            "--description",
            "d",
            "--repo",
            &repo,
            "--criterion",
            &crit,
            "--request-id",
            rid,
        ])
    };
    let mut s = Soft::new();
    let (r1, r2) = (create("one", "req-fixed-1"), create("one", "req-fixed-1"));
    assert!(
        r1.ok && r2.ok,
        "create failed: {} {} / {} {}",
        r1.out,
        r1.err,
        r2.out,
        r2.err
    );
    let j1: Value = must(serde_json::from_str(&r1.out), "first create output");
    let j2: Value = must(serde_json::from_str(&r2.out), "second create output");
    chk!(
        s,
        !j1["receipt"].b("replayed")
            && j2["receipt"].b("replayed")
            && j1["receipt"]["records"][0] == j2["receipt"]["records"][0],
        "replay: first={} second={}",
        j1["receipt"],
        j2["receipt"]
    );
    let objs = e.objectives();
    chk!(
        s,
        objs.len() == 1,
        "want 1 objective after a replay, got {}",
        objs.len()
    );
    let r = create("different", "req-fixed-1");
    chk!(
        s,
        !r.ok && r.err.contains("request_id_reuse"),
        "reusing a request id with other content: ok={} stderr={}",
        r.ok,
        r.err
    );
    // Validation errors reach the client with a code and exit non-zero.
    let r = e.cli(&[
        "objective",
        "create",
        "--title",
        "x",
        "--description",
        "d",
        "--repo",
        "/nonexistent/repo",
        "--criterion",
        "c",
    ]);
    chk!(
        s,
        !r.ok && r.err.contains("invalid"),
        "creating on a missing repo: ok={} stderr={}",
        r.ok,
        r.err
    );
    let notrepo = e.root.join("not-a-repo");
    must(std::fs::create_dir_all(&notrepo), "mkdir");
    let r = e.cli(&[
        "objective",
        "create",
        "--title",
        "x",
        "--description",
        "d",
        "--repo",
        &notrepo.display().to_string(),
        "--criterion",
        "c",
    ]);
    chk!(
        s,
        !r.ok,
        "creating on a directory that is not a git repo was accepted ({})",
        r.out
    );
    let r = e.cli(&["record", "obj_nope"]);
    chk!(
        s,
        !r.ok && r.err.contains("not_found"),
        "unknown record: ok={} stderr={}",
        r.ok,
        r.err
    );
    if let Some(o) = objs.first() {
        let r = e.cli(&["board", o.s("id"), "nonsense"]);
        chk!(s, !r.ok, "unknown view accepted");
    }
    s.finish(&e);
}

/// Two objectives on the same repository run side by side without
/// interfering, each in its own worktrees and branches.
#[test]
fn two_objectives_one_repo() {
    let mut e = new_env(kv_scenario());
    let before = e.repo_state();
    let crits = kv_criteria();
    e.start_objective("kv toolkit one", &crit_args(&crits));
    let repo = e.repo.display().to_string();
    let mut args = vec![
        "objective",
        "create",
        "--title",
        "kv toolkit two",
        "--description",
        "d",
        "--repo",
        &repo,
    ];
    for c in &crits {
        args.extend(["--criterion", c]);
    }
    e.must_cli(&args);
    let objs = e.objectives();
    assert_eq!(objs.len(), 2, "objectives: {objs:?}");
    for o in &objs {
        e.obj = o.s("id").to_owned();
        e.wait_completed(LONG_WAIT);
    }
    let mut s = Soft::new();
    chk!(
        s,
        e.repo_state() == before,
        "user checkout changed: {:?} -> {:?}",
        before,
        e.repo_state()
    );
    let branches = e.branches();
    for o in &objs {
        chk!(
            s,
            contains_line(&branches, &format!("accord/{}/integration", o.s("id"))),
            "no integration branch for {}:\n{branches}",
            o.s("id")
        );
    }
    s.finish(&e);
}

/// accordd is stopped while a worker runs and started again; the interrupted
/// attempt is reconciled and the objective completes with every step applied
/// exactly once.
#[test]
fn service_restart_mid_job() {
    let mut sc = kv_scenario();
    sc.gates = vec![gate(job::IMPLEMENT, "t1-", "impl")];
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let mut running = String::new();
    e.wait_until("t1 implementation running", LONG_WAIT, || {
        if let Some(j) = e
            .jobs_of("implement")
            .iter()
            .find(|j| j.state.as_str() == "running")
        {
            running = j.id.clone();
            return true;
        }
        false
    });
    e.stop();
    e.start();
    e.open_gate("impl");
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();

    let ats = e.attempts_of(&running);
    chk!(
        s,
        ats.len() >= 2,
        "interrupted job should have a second attempt: {ats:?}"
    );
    if let (Some(first), Some(last)) = (ats.first(), ats.last()) {
        chk!(
            s,
            !matches!(first.state.as_str(), "running" | "succeeded")
                && last.state.as_str() == "succeeded",
            "attempt states after restart: {:?}",
            ats.iter().map(|a| a.state.as_str()).collect::<Vec<_>>()
        );
    }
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
    // Exactly one approval per task and one candidate despite the restart.
    let snap = e.snapshot();
    let n = records_of(&snap, "candidate").len();
    chk!(s, n == 1, "candidates: {n}");
    let mut approvals = std::collections::BTreeMap::<String, i64>::new();
    for ar in records_of(&snap, "approval") {
        if ar.data.s("target_kind") == "task" && ar.data.s("verdict") == "approve" {
            *approvals
                .entry(ar.data["target"].s("id").to_owned())
                .or_default() += 1;
        }
    }
    for (id, n) in &approvals {
        chk!(s, *n == 1, "task {id} approved {n} times");
    }
    // The event log records the restart.
    let (mut after, mut started) = (0_i64, 0);
    loop {
        let pg = e.json(&[
            "events",
            "--consumer",
            "restart-check",
            "--after",
            &after.to_string(),
            "--limit",
            "500",
        ]);
        for ev in pg.a("events") {
            if ev.s("type") == "service.started" {
                started += 1;
            }
        }
        if !pg.b("more") {
            break;
        }
        after = pg.n("next_seq");
    }
    chk!(
        s,
        started == 2,
        "want 2 service.started events, got {started}"
    );
    s.finish(&e);
}

/// Status, snapshot filters, event cursors and backup behave after a
/// complete run.
#[test]
fn operational_surface() {
    let mut e = new_env(kv_scenario());
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();

    let st = e.json(&["status"]);
    chk!(
        s,
        st.b("scheduler_on")
            && st.n("running_jobs") == 0
            && st.n("queued_jobs") == 0
            && st.n("open_questions") == 0
            && st.n("last_event_seq") > 0,
        "status: {st}"
    );
    chk!(
        s,
        std::fs::canonicalize(st.s("data_dir")).ok() == std::fs::canonicalize(&e.home).ok(),
        "status data_dir {:?}, want {}",
        st.s("data_dir"),
        e.home.display()
    );
    let snap = e.json(&["snapshot", &obj, "--kind", "task", "--kind", "candidate"]);
    for r in snap.a("records") {
        chk!(
            s,
            matches!(r.s("kind"), "task" | "candidate"),
            "snapshot filter leaked {}",
            r.s("kind")
        );
    }
    chk!(
        s,
        snap.a("records").len() == 3 && snap.n("cursor") != 0,
        "filtered snapshot: {} records cursor {}",
        snap.a("records").len(),
        snap.n("cursor")
    );

    // Event cursor: reading does not move it, ack does, and never past the
    // newest event.
    let pg = e.json(&[
        "events",
        "--consumer",
        "e2e",
        "--objective",
        &obj,
        "--limit",
        "5",
    ]);
    assert!(
        pg.a("events").len() == 5 && pg.n("cursor") == 0 && pg.b("more"),
        "first page: {pg}"
    );
    let again = e.json(&[
        "events",
        "--consumer",
        "e2e",
        "--objective",
        &obj,
        "--limit",
        "5",
    ]);
    chk!(
        s,
        again.a("events")[0].n("seq") == pg.a("events")[0].n("seq"),
        "reading moved the cursor"
    );
    let next = pg.n("next_seq");
    let ack = e.json(&[
        "ack",
        "--consumer",
        "e2e",
        "--objective",
        &obj,
        "--seq",
        &next.to_string(),
    ]);
    chk!(s, ack.n("cursor") == next, "ack: {ack}");
    let ack = e.json(&[
        "ack",
        "--consumer",
        "e2e",
        "--objective",
        &obj,
        "--seq",
        "1",
    ]);
    chk!(
        s,
        ack.n("cursor") == next,
        "a cursor moved backwards: {ack}"
    );
    let ack = e.json(&[
        "ack",
        "--consumer",
        "e2e",
        "--objective",
        &obj,
        "--seq",
        "999999999",
    ]);
    let st2 = e.json(&["status"]);
    chk!(
        s,
        ack.n("cursor") <= st2.n("last_event_seq") && ack.n("cursor") >= next,
        "cursor must stop at the newest event: {} (last {})",
        ack.n("cursor"),
        st2.n("last_event_seq")
    );

    // Backup produces a database snapshot and the artifacts.
    let dest = e.root.join("bk");
    let bk = e.json(&["backup", &dest.display().to_string()]);
    chk!(
        s,
        bk.n("db_bytes") != 0 && bk.n("artifacts") != 0,
        "backup: {bk}"
    );
    chk!(
        s,
        std::fs::read_dir(&dest).map(|d| d.count()).unwrap_or(0) > 0,
        "backup dir {} is empty",
        dest.display()
    );

    // Disposable checkouts are gone; per-task, integration and verification
    // worktrees stay.
    for en in std::fs::read_dir(e.home.join("worktrees").join(&obj))
        .into_iter()
        .flatten()
        .flatten()
    {
        chk!(
            s,
            !en.file_name().to_string_lossy().starts_with("review-"),
            "review checkout {:?} was not cleaned up",
            en.file_name()
        );
    }
    // Workers' logs are on disk.
    let logs = std::fs::read_dir(e.home.join("logs"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("att_"))
        .count();
    chk!(s, logs > 0, "no worker logs on disk");
    s.finish(&e);
}

/// A worker that outlives job_timeout is killed, the attempt is recorded as
/// failed and the job is retried.
#[test]
fn job_timeout() {
    // The limit also applies to the ungated implementation and verification
    // workers, which can take several seconds under CPU emulation.
    const LIMIT_SECS: u64 = 10;
    let mut sc = kv_scenario();
    sc.gates = vec![gate(job::RESEARCH, "", "slow")];
    let mut e = Env::new(sc, |c: &mut Config| {
        c.limits.job_timeout = Duration::from_secs(LIMIT_SECS).into()
    });
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let mut jid = String::new();
    e.wait_until("the research attempt to time out", LONG_WAIT, || {
        let js = e.jobs_of("research");
        if js.len() != 1 {
            return false;
        }
        jid = js[0].id.clone();
        e.attempts_of(&jid)
            .iter()
            .any(|a| a.state.as_str() == "failed" && a.error.contains("timed out"))
    });
    e.open_gate("slow");
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();
    let ats = e.attempts_of(&jid);
    chk!(
        s,
        ats.len() >= 2 && ats.last().is_some_and(|a| a.state.as_str() == "succeeded"),
        "attempts: {ats:?}"
    );
    let first = ats.first().expect("research attempt");
    let elapsed = first.ended_at.expect("timeout recorded") - first.started_at;
    let limit = time::Duration::seconds(LIMIT_SECS as i64);
    chk!(
        s,
        first.state.as_str() == "failed"
            && first.error.contains("timed out")
            && elapsed >= limit - time::Duration::seconds(1)
            && elapsed <= time::Duration::seconds(20),
        "first attempt ran {elapsed} with job_timeout {LIMIT_SECS}s: {first:?}"
    );
    s.finish(&e);
}

/// max_concurrent_jobs bounds how many workers run at once.
#[test]
fn concurrency_limit() {
    let mut sc = kv_scenario();
    sc.plan = vec![
        PlanTask {
            key: "t1-writer".into(),
            title: "Writer".into(),
            description: "writer".into(),
            criteria: vec!["writer:".into()],
            deps: vec![],
            tests: "make test".into(),
        },
        PlanTask {
            key: "t2-reader".into(),
            title: "Reader".into(),
            description: "reader".into(),
            criteria: vec!["reader:".into(), "round trip".into()],
            deps: vec![],
            tests: "make test".into(),
        },
        PlanTask {
            key: "t3-docs".into(),
            title: "Docs".into(),
            description: "docs".into(),
            criteria: vec!["writer:".into()],
            deps: vec![],
            tests: "make test".into(),
        },
    ];
    sc.implement.insert(
        "t3-docs".into(),
        vec![ImplRound {
            files: [("docs/USAGE.md".to_owned(), "usage\n".to_owned())].into(),
            summary: "Added the usage doc".into(),
            ..ImplRound::default()
        }],
    );
    sc.gates = vec![gate(job::IMPLEMENT, "", "impl")];
    let mut e = Env::new(sc, |c: &mut Config| c.limits.max_concurrent_jobs = 2);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let counts = |e: &Env| {
        let js = e.jobs_of("implement");
        let n = |st: &str| js.iter().filter(|j| j.state.as_str() == st).count();
        (n("running"), n("queued"))
    };
    e.wait_until("two implementers running and one queued", LONG_WAIT, || {
        counts(&e) == (2, 1)
    });
    for _ in 0..15 {
        let (r, _) = counts(&e);
        assert!(r <= 2, "{r} workers running with max_concurrent_jobs=2");
        std::thread::sleep(Duration::from_millis(100));
    }
    e.open_gate("impl");
    e.wait_completed(LONG_WAIT);
}
