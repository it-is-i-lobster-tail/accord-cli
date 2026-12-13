//! Worker failures and pausing.

use std::time::Duration;

use accord_e2e::scenario::{Crash, Gate, job, mode};

use crate::chk;
use crate::harness::*;
use crate::kv::*;

/// A worker that exits non-zero once is retried (after the short test
/// backoff) and the objective completes.
#[test]
fn crashed_worker_is_retried() {
    let mut sc = kv_scenario();
    sc.crashes = vec![Crash {
        job: job::IMPLEMENT.into(),
        key_prefix: "t1-writer".into(),
        times: 1,
        mode: mode::EXIT.into(),
    }];
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    e.wait_completed(LONG_WAIT);
    let mut s = Soft::new();

    let jobs = e.jobs_of("implement");
    let Some(imp) = jobs.iter().find(|j| j.attempts > 1) else {
        panic!("no implement job needed a retry: {jobs:?}");
    };
    let ats = e.attempts_of(&imp.id);
    chk!(
        s,
        ats.len() == 2
            && ats[0].state.as_str() == "failed"
            && ats[1].state.as_str() == "succeeded"
            && imp.state.as_str() == "succeeded",
        "attempts: {ats:?} job={imp:?}"
    );
    if ats.len() == 2 {
        chk!(
            s,
            ats[0].error.contains("exit code 3")
                && ats[0].request_id != ats[1].request_id
                && ats[0].log.is_some(),
            "failed attempt record: {:?}",
            ats[0]
        );
        let gap = ats[1].started_at - ats[0].ended_at.unwrap_or(ats[0].started_at);
        chk!(
            s,
            gap >= time::Duration::milliseconds(40),
            "retry started {gap} after the failure; expected the backoff"
        );
        chk!(
            s,
            !ats[0].session_id.is_empty(),
            "failed attempt has no session recorded"
        );
    }
    let crashes = e.trace().iter().filter(|t| t.mode == "exit").count();
    chk!(s, crashes == 1, "want one crash, got {crashes}");
    chk!(
        s,
        e.questions(true).is_empty(),
        "a transient crash must not bother the user: {:?}",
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

/// A worker that never returns a report exhausts the job's attempts; the job
/// fails and the user is asked. Retrying after the cause is fixed lets the
/// objective finish.
#[test]
fn garbage_output_fails_job_and_asks_user() {
    let mut sc = kv_scenario();
    sc.crashes = vec![Crash {
        job: job::RESEARCH.into(),
        key_prefix: String::new(),
        times: 0,
        mode: mode::GARBAGE.into(),
    }];
    let mut e = Env::new(sc, |c| c.limits.max_attempts_per_job = 2);
    let crits = kv_criteria();
    e.start_objective("kv toolkit", &crit_args(&crits));
    let mut s = Soft::new();

    let q = e.wait_question(LONG_WAIT, |q| q.s("escalation") == "job_failed");
    e.wait_state("waiting_input", Duration::from_secs(30));
    let jobs = e.jobs_of("research");
    assert!(
        jobs.len() == 1
            && jobs[0].state.as_str() == "failed"
            && jobs[0].attempts == 2
            && jobs[0].max_attempts == 2,
        "research job: {jobs:?}"
    );
    let j = &jobs[0];
    chk!(
        s,
        j.error.contains("without submitting a result"),
        "job error {:?}",
        j.error
    );
    chk!(
        s,
        q.s("subject_id") == j.id
            && q.s("title").contains(&j.id)
            && q.a("options").len() >= 2
            && !q.s("recommendation").is_empty(),
        "job_failed question: {q}"
    );
    let keys: Vec<String> = q
        .a("options")
        .iter()
        .map(|o| o.s("key").to_owned())
        .collect();
    chk!(
        s,
        contains(&keys, "retry") && contains(&keys, "stop"),
        "options: {keys:?}"
    );
    let ats = e.attempts_of(&j.id);
    assert_eq!(ats.len(), 2, "attempts: {ats:?}");
    for a in &ats {
        chk!(
            s,
            a.state.as_str() == "failed"
                && a.error.contains("without submitting a result")
                && a.log.is_some()
                && a.ended_at.is_some(),
            "attempt {} record: {a:?}",
            a.n
        );
    }
    if let Some(l) = ats[0].log.as_ref() {
        let out = e.must_cli(&["artifact", "get", &l.sha256]);
        chk!(
            s,
            out.contains("could not produce a report"),
            "the failed attempt's raw output was not kept: {:.200}",
            out
        );
    }
    // The retry is told why the previous attempt was unusable.
    let tr = e.trace();
    chk!(
        s,
        tr.len() == 2 && !tr[0].retry && tr[1].retry,
        "trace retry flags: {:?}",
        tr.iter().map(|t| t.retry).collect::<Vec<_>>()
    );
    // Nothing else is scheduled while it waits.
    std::thread::sleep(Duration::from_millis(1200));
    let n = e.activity().jobs.len();
    chk!(
        s,
        n == 1,
        "{n} jobs exist, want only the failed research job"
    );
    let ov = e.overview();
    chk!(
        s,
        ov.s("readiness") != "ready" && ov.s("state") == "waiting_input",
        "overview: {}/{}",
        ov.s("state"),
        ov.s("readiness")
    );

    // The user fixes the cause and says retry: the job is re-queued with a fresh budget.
    e.sc.crashes.clear();
    e.rewrite_scenario();
    e.answer(q.s("id"), "retry", None);
    e.wait_completed(LONG_WAIT);
    let jobs = e.jobs_of("research");
    chk!(
        s,
        jobs.len() == 1 && jobs[0].state.as_str() == "succeeded",
        "research job after retry: {jobs:?}"
    );
    let total = e.attempts_of(&j.id).len();
    chk!(
        s,
        total == 3,
        "want 3 attempts in total (2 failed + 1 ok), got {total}"
    );
    let qs = e.questions(true);
    chk!(
        s,
        qs.len() == 1
            && qs[0].s("state") == "answered"
            && qs[0]["answer"].s("option_key") == "retry",
        "questions: {qs:?}"
    );
    s.finish(&e);
}

/// Pausing stops new work from starting (a job already running may finish);
/// resuming continues to completion.
#[test]
fn pause_and_resume() {
    let mut sc = kv_scenario();
    sc.gates = vec![Gate {
        job: job::DESIGN.into(),
        key_prefix: String::new(),
        skip: 0,
        name: "design".into(),
    }];
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv toolkit", &crit_args(&crits));
    let mut s = Soft::new();

    e.wait_until("the design job to be running", LONG_WAIT, || {
        e.jobs_of("design")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    e.must_cli(&["objective", "pause", &obj, "--reason", "e2e pause"]);
    let st = e.overview().s("state").to_owned();
    assert_eq!(st, "paused", "state after pause: {st}");
    e.open_gate("design");
    // Whatever happens to the running job, no further stage may start while paused.
    std::thread::sleep(Duration::from_millis(2500));
    for k in [
        "challenge",
        "plan",
        "plan_check",
        "implement",
        "review",
        "integrate",
        "verify",
    ] {
        chk!(
            s,
            e.trace_for(k).is_empty(),
            "{k} ran while the objective was paused"
        );
    }
    chk!(
        s,
        e.overview().s("state") == "paused",
        "state {}, want paused",
        e.overview().s("state")
    );
    for j in e.activity().jobs {
        chk!(
            s,
            matches!(j.kind.as_str(), "research" | "design"),
            "job {} ({}) was created while paused",
            j.id,
            j.kind
        );
    }
    e.must_cli(&["objective", "resume", &obj]);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.overview().s("readiness") == "ready",
        "readiness after resume: {}",
        e.overview().s("readiness")
    );
    for k in [
        "research",
        "design",
        "challenge",
        "plan",
        "plan_check",
        "integrate",
        "verify",
    ] {
        let n = e.trace_for(k).len();
        chk!(s, n == 1, "{k} ran {n} times");
    }
    s.finish(&e);
}
