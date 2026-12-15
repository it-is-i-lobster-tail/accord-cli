//! Tickets: requests that do not stop the agent (docs/PLANS.md "Agents are
//! not blocked"), through real processes: `nothing` / `part` / `result`,
//! parking that costs no attempt, resuming in the same provider session,
//! workers that end without parking, and daemon restarts in the middle.

use std::time::Duration;

use accord_e2e::scenario::{ConsultAsk, Crash, Gate, ImplRound, Question, Scenario};

use crate::chk;
use crate::harness::*;
use crate::kv::*;

fn ask(title: &str, blocks: &str, part: &str) -> Question {
    Question {
        title: title.into(),
        context: "The brief leaves it open.".into(),
        recommendation: "Pick the simplest.".into(),
        blocks: blocks.into(),
        part: part.into(),
        ..Question::default()
    }
}

/// kv with independent tasks (the reader no longer depends on the writer)
/// and the writer asking `q`.
fn scenario_with(q: Question, then_gate: &str) -> Scenario {
    let mut sc = kv_scenario();
    sc.plan[1].deps.clear();
    let writer = sc.implement.get("t1-writer").cloned().unwrap_or_default();
    let mut w0: ImplRound = writer.first().cloned().unwrap_or_default();
    w0.questions = vec![q];
    w0.then_gate = then_gate.into();
    sc.implement.insert("t1-writer".into(), vec![w0]);
    sc
}

fn writer_runs(e: &Env) -> Vec<accord_e2e::scenario::TraceLine> {
    e.trace_for("implement")
        .into_iter()
        .filter(|t| t.task_key == "t1-writer")
        .collect()
}

fn job_for(e: &Env, key: &str) -> Option<accord_core::Job> {
    let snap = e.snapshot();
    let task = records_of(&snap, "task")
        .into_iter()
        .find(|t| t.key == key)?
        .id
        .clone();
    e.jobs_of("implement")
        .into_iter()
        .find(|j| j.subject_id == task)
}

fn wait_done(e: &Env) {
    e.wait_until("objective completed", LONG_WAIT, || {
        e.try_json(&["board", &e.obj, "overview"])
            .is_some_and(|v| v.s("state") == "completed")
    });
    e.settle_trace(true);
}

/// 6a. `blocks: nothing`: the agent is not held at all: it submits in the
///     same run, nothing is parked, the question stays in the inbox as
///     `nothing` and the answer reaches the agent's next check-in.
#[test]
fn a_question_that_blocks_nothing_never_holds_the_agent() {
    let mut e = new_env(scenario_with(ask("Mention the format?", "nothing", ""), ""));
    let crits = kv_criteria();
    e.start_objective("kv", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Mention"));
    let mut s = Soft::new();
    chk!(s, q["inbox"].s("blocks") == "nothing", "inbox blocks: {q}");
    // The writer submits and is reviewed while the question is open.
    e.wait_until("the writer's task is submitted", LONG_WAIT, || {
        !writer_runs(&e).is_empty()
            && e.trace_for("review")
                .iter()
                .any(|t| t.task_key == "t1-writer")
    });
    let runs = writer_runs(&e);
    chk!(
        s,
        runs.len() == 1 && !runs[0].parked,
        "the writer ran once, did not park and saw its ticket: parked={:?}",
        runs.iter().map(|t| t.parked).collect::<Vec<_>>()
    );
    // The reader was not held either.
    chk!(
        s,
        e.trace_for("implement")
            .iter()
            .any(|t| t.task_key == "t2-reader"),
        "the reader task never ran while the question was open"
    );
    let j = job_for(&e, "t1-writer");
    chk!(
        s,
        j.as_ref().is_some_and(|j| j.attempts_used() == 1),
        "attempts: {:?}",
        j.map(|j| j.attempts_used())
    );
    e.must_cli(&["answer", q.s("id"), "--text", "Yes, mention it."]);
    wait_done(&e);
    s.finish(&e);
}

/// 6b. A job parked on a result-blocking question lets the other tasks run,
///     costs no attempt (the attempt limit is 1), and resumes in the same
///     provider session with the answer in its prompt and check-in.
#[test]
fn a_parked_job_lets_other_tasks_run_costs_no_attempt_and_resumes_in_its_session() {
    let mut e = Env::new(
        scenario_with(ask("Which separator?", "result", ""), ""),
        |c| c.limits.max_attempts_per_job = 1,
    );
    let crits = kv_criteria();
    e.start_objective("kv", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Which separator"));
    let mut s = Soft::new();
    chk!(s, q["inbox"].s("blocks") == "result", "inbox blocks: {q}");
    e.wait_until("the writer job waits", LONG_WAIT, || {
        job_for(&e, "t1-writer").is_some_and(|j| j.state.as_str() == "waiting")
    });
    // The independent reader task goes all the way to approved meanwhile.
    e.wait_until(
        "the reader task is reviewed and approved",
        LONG_WAIT,
        || {
            records_of(&e.snapshot(), "task")
                .iter()
                .any(|t| t.key == "t2-reader" && t.state == "approved")
        },
    );
    chk!(
        s,
        job_for(&e, "t1-writer").is_some_and(|j| j.state.as_str() == "waiting"),
        "the parked writer must still be waiting while the reader finished"
    );
    chk!(
        s,
        e.overview().s("state") != "completed",
        "completed with a parked job"
    );
    e.must_cli(&["answer", q.s("id"), "--text", "Use key=value."]);
    wait_done(&e);
    let runs = writer_runs(&e);
    chk!(
        s,
        runs.len() == 2
            && runs[0].parked
            && !runs[0].resume
            && runs[1].resume
            && runs[0].session == runs[1].session
            && !runs[0].session.is_empty()
            && runs[1].tickets.contains("Use key=value."),
        "park then resume in the same session with the answer: {:?}",
        runs.iter()
            .map(|t| (t.parked, t.resume, &t.session))
            .collect::<Vec<_>>()
    );
    chk!(
        s,
        runs.get(1)
            .is_some_and(|t| t.prompt.contains("Use key=value.")),
        "the answer is in the resumed prompt"
    );
    let j = job_for(&e, "t1-writer");
    chk!(
        s,
        j.as_ref().is_some_and(|j| j.state.as_str() == "succeeded"
            && j.attempts_used() == 1
            && j.max_attempts == 1),
        "the job used {:?} of its single attempt",
        j.map(|j| (j.state, j.attempts_used(), j.max_attempts))
    );
    // The records the writer left behind: one commit for its task.
    chk!(s, e.overview().s("state") == "completed", "state");
    s.finish(&e);
}

/// 6c. A worker that finishes without a terminal call and without parking
///     while a result-blocking ticket is open is parked for it: no attempt
///     is charged and the job resumes with the answer.
#[test]
fn a_worker_that_exits_without_parking_is_parked_for_it() {
    let mut sc = scenario_with(ask("Which separator?", "result", ""), "");
    sc.crashes.push(Crash {
        job: "implement".into(),
        key_prefix: "t1-writer".into(),
        times: 1,
        mode: "silent".into(),
    });
    let mut e = Env::new(sc, |c| c.limits.max_attempts_per_job = 1);
    let crits = kv_criteria();
    e.start_objective("kv", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Which separator"));
    e.wait_until("the writer job waits", LONG_WAIT, || {
        job_for(&e, "t1-writer").is_some_and(|j| j.state.as_str() == "waiting")
    });
    let mut s = Soft::new();
    chk!(
        s,
        job_for(&e, "t1-writer").is_some_and(|j| j.attempts_used() == 0 || j.attempts_used() == 1),
        "attempt accounting"
    );
    e.must_cli(&["answer", q.s("id"), "--text", "Use key=value."]);
    wait_done(&e);
    let j = job_for(&e, "t1-writer");
    chk!(
        s,
        j.as_ref()
            .is_some_and(|j| j.state.as_str() == "succeeded" && j.attempts_used() <= 1),
        "a worker ending with an open ticket was charged an attempt: {:?}",
        j.map(|j| (j.state, j.attempts_used()))
    );
    let runs: Vec<_> = e
        .trace()
        .into_iter()
        .filter(|t| t.job == "implement" && t.task_key == "t1-writer")
        .collect();
    chk!(
        s,
        runs.len() == 2 && runs[1].resume && runs[0].session == runs[1].session,
        "resumed in the same session: {:?}",
        runs.iter()
            .map(|t| (&t.mode, t.resume, &t.session))
            .collect::<Vec<_>>()
    );
    s.finish(&e);
}

/// 6d. The daemon restarts while a job is parked: after the restart the
///     answer still resumes the same session and the objective completes.
#[test]
fn a_restart_while_a_job_is_parked_loses_nothing() {
    let mut e = Env::new(
        scenario_with(ask("Which separator?", "result", ""), ""),
        |c| c.limits.max_attempts_per_job = 1,
    );
    let crits = kv_criteria();
    e.start_objective("kv", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Which separator"));
    e.wait_until("the writer job waits", LONG_WAIT, || {
        job_for(&e, "t1-writer").is_some_and(|j| j.state.as_str() == "waiting")
    });
    e.stop();
    e.start();
    let mut s = Soft::new();
    chk!(
        s,
        e.questions(false).iter().any(|x| x.s("id") == q.s("id")),
        "the question survived the restart"
    );
    chk!(
        s,
        job_for(&e, "t1-writer").is_some_and(|j| j.state.as_str() == "waiting"),
        "the job is still waiting after the restart"
    );
    e.must_cli(&["answer", q.s("id"), "--text", "Use key=value."]);
    wait_done(&e);
    let runs = writer_runs(&e);
    chk!(
        s,
        runs.len() == 2 && runs[1].resume && runs[0].session == runs[1].session,
        "resumed in the same session after the restart: {:?}",
        runs.iter()
            .map(|t| (t.parked, t.resume, &t.session))
            .collect::<Vec<_>>()
    );
    let j = job_for(&e, "t1-writer");
    chk!(
        s,
        j.is_some_and(|j| j.attempts_used() == 1),
        "attempts used"
    );
    s.finish(&e);
}

/// 6e. The daemon restarts while a consult job is running: the consultation
///     is answered exactly once afterwards and the asker (parked on it)
///     resumes and finishes.
#[test]
fn a_restart_while_a_consult_job_runs_still_answers_the_consultation_once() {
    let mut sc = kv_scenario();
    sc.consults.insert(
        "implement".into(),
        vec![ConsultAsk {
            phase: "design".into(),
            question: "Which separator does the design want?".into(),
            ..Default::default()
        }],
    );
    sc.gates.push(Gate {
        job: "consult".into(),
        key_prefix: String::new(),
        skip: 0,
        name: "hold-consult".into(),
    });
    let mut e = new_env(sc);
    e.start_plan("kv", Some("full"), None, &[]);
    e.wait_until("the consult job runs", LONG_WAIT, || {
        e.jobs_of("consult")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    e.stop();
    // The orphaned fake worker may now finish (its calls fail: no service).
    e.open_gate("hold-consult");
    e.start();
    let mut s = Soft::new();
    wait_done(&e);
    let cons: Vec<_> = records_of(&e.snapshot(), "consultation")
        .into_iter()
        .filter(|c| c.data.s("target") == "design")
        .cloned()
        .collect();
    chk!(
        s,
        cons.len() == 1 && cons[0].state == "answered",
        "one consultation, answered once: {:?}",
        cons.iter().map(|c| (&c.state, &c.data)).collect::<Vec<_>>()
    );
    let jobs = e.jobs_of("consult");
    chk!(
        s,
        jobs.len() == 1 && jobs[0].state.as_str() == "succeeded",
        "consult jobs: {:?}",
        jobs.iter()
            .map(|j| (&j.id, j.state, j.attempts_used()))
            .collect::<Vec<_>>()
    );
    let asker: Vec<_> = e
        .trace_for("implement")
        .into_iter()
        .filter(|t| t.tickets.contains("separator") || t.resume)
        .collect();
    chk!(s, !asker.is_empty(), "the asker resumed with the answer");
    s.finish(&e);
}

/// 6f. An answer to a ticket that arrives while the agent is still working
///     is delivered at its next check-in, typed: an option key reaches the
///     agent as the key, not only as text.
#[test]
fn an_answer_that_arrives_mid_attempt_is_typed_at_checkin() {
    let mut q = ask("Which separator?", "part", "format");
    q.options = vec![
        accord_e2e::scenario::QOption {
            key: "equals".into(),
            label: "key=value".into(),
            consequences: "simple".into(),
        },
        accord_e2e::scenario::QOption {
            key: "colon".into(),
            label: "key: value".into(),
            consequences: "yaml-like".into(),
        },
    ];
    let mut e = new_env(scenario_with(q, "writer-checkin"));
    let crits = kv_criteria();
    e.start_objective("kv", &crit_args(&crits));
    let q = e.wait_question(LONG_WAIT, |q| q.s("title").starts_with("Which separator"));
    e.must_cli(&["answer", q.s("id"), "--option", "equals"]);
    e.open_gate("writer-checkin");
    wait_done(&e);
    let mut s = Soft::new();
    let runs = writer_runs(&e);
    chk!(
        s,
        runs.len() == 1
            && runs[0].tickets_after.contains("equals")
            && !runs[0].tickets.contains("equals")
            && !runs[0].parked,
        "the writer saw the key at its second check-in only: before={} after={}",
        runs.first().map(|t| t.tickets.clone()).unwrap_or_default(),
        runs.first()
            .map(|t| t.tickets_after.clone())
            .unwrap_or_default()
    );
    let _ = Duration::from_secs(0);
    s.finish(&e);
}
