//! The manager (docs/PLANS.md "Manager"): the thin default, each ability on
//! and off, the hard limits through the real MCP endpoint with the
//! manager's own token, and what happens when it cannot run.

use std::collections::BTreeSet;
use std::time::Duration;

use accord_e2e::scenario::{Crash, Gate, ImplRound, ManagerRun, Question, Scenario};
use serde_json::{Value, json};

use crate::adv::*;
use crate::chk;
use crate::harness::*;
use crate::kv::*;
use crate::support::plan_scenario;

const FULL: &str = include_str!("../../../accord-plan/plans/full.yaml");

/// The built-in `full` plan renamed, with a `manager:` block appended and
/// optional approvals on `design` and `breakdown`.
fn mgr_plan(name: &str, manager: &str, approve_design: bool, approve_breakdown: bool) -> String {
    let mut y = FULL.replacen("name: full", &format!("name: {name}"), 1);
    if approve_design {
        y = y.replacen(
            "    check:\n      agent: challenger",
            "    human: {approve: always}\n    check:\n      agent: challenger",
            1,
        );
    }
    if approve_breakdown {
        y = y.replacen(
            "    check:\n      agent: architect\n      on_no_accord: ask_human",
            "    human: {approve: always}\n    check:\n      agent: architect\n      on_no_accord: ask_human",
            1,
        );
    }
    y.push('\n');
    y.push_str(manager);
    y
}

fn q(title: &str, blocks: &str, part: &str) -> Question {
    Question {
        title: title.into(),
        context: "The brief leaves it open.".into(),
        recommendation: "Pick the simplest.".into(),
        blocks: blocks.into(),
        part: part.into(),
        ..Question::default()
    }
}

/// kv with independent tasks; the writer asks `qs` in its first run.
fn asking(qs: Vec<Question>) -> Scenario {
    let mut sc = kv_scenario();
    sc.plan[1].deps.clear();
    let writer = sc.implement.get("t1-writer").cloned().unwrap_or_default();
    let mut w0: ImplRound = writer.first().cloned().unwrap_or_default();
    w0.questions = qs;
    sc.implement.insert("t1-writer".into(), vec![w0]);
    sc
}

fn wait_done(e: &Env) {
    e.wait_until("objective completed", LONG_WAIT, || {
        e.try_json(&["board", &e.obj, "overview"])
            .is_some_and(|v| v.s("state") == "completed")
    });
    e.settle_trace(true);
}

fn open_questions(e: &Env) -> Vec<Value> {
    e.questions(false)
}

fn question<'a>(qs: &'a [Value], title: &str) -> Option<&'a Value> {
    qs.iter().find(|q| q.s("title").contains(title))
}

fn all_questions(e: &Env) -> Vec<Value> {
    e.questions(true)
}

/// The manage runs' trace lines once the first exists (a worker writes its
/// line just after its terminal report was accepted).
fn manage_trace(e: &Env) -> Vec<accord_e2e::scenario::TraceLine> {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let t = e.trace_for("manage");
        if !t.is_empty() || std::time::Instant::now() > deadline {
            return t;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn with_manager(sc: Scenario, runs: Vec<ManagerRun>) -> Scenario {
    let mut sc = sc;
    sc.manager = runs;
    sc
}

fn start_mgr(e: &mut Env, plan: &str, yaml: &str) {
    e.plan_save(plan, yaml);
    e.start_plan("kv", Some(plan), None, &[]);
}

/// A compact fingerprint of every record: (id, rev, state).
fn fingerprint(e: &Env) -> BTreeSet<(String, i64, String)> {
    e.snapshot()
        .records
        .iter()
        .map(|r| (r.id.clone(), r.rev, r.state.clone()))
        .collect()
}

// ------------------------------------------------------------------ thin default

/// 7a. The thin manager: three questions blocking nothing, part and the
///     result are in the inbox with what each blocks, result first, each
///     with its original request; no model run happens unless the user asks.
#[test]
fn thin_manager_orders_the_inbox_and_runs_no_model_unasked() {
    let mut sc = asking(vec![
        q("Mention the format?", "nothing", ""),
        q("Document the flags?", "part", "docs"),
        q("Which separator?", "result", ""),
    ]);
    sc.plan[1].deps.clear();
    let mut e = new_env(sc);
    let crits = kv_criteria();
    e.start_objective("kv", &crit_args(&crits));
    e.wait_until("three questions are open", LONG_WAIT, || {
        open_questions(&e).len() == 3
    });
    let qs = open_questions(&e);
    let mut s = Soft::new();
    let blocks: Vec<&str> = qs.iter().map(|x| x["inbox"].s("blocks")).collect();
    chk!(
        s,
        blocks == ["result", "part", "nothing"],
        "inbox order: {blocks:?}"
    );
    for x in &qs {
        chk!(
            s,
            x["inbox"]["original"].is_object() && x["inbox"].s("manager_summary").is_empty(),
            "an item is passed on as it is, with its original: {x}"
        );
    }
    let orders: Vec<i64> = qs.iter().map(|x| x["inbox"].n("order")).collect();
    chk!(
        s,
        orders.windows(2).all(|w| w[0] <= w[1]),
        "inbox `order` is not ascending in presentation order: {orders:?}"
    );
    chk!(
        s,
        e.jobs_of("manage").is_empty(),
        "a manager run happened unasked"
    );
    for x in &qs {
        e.must_cli(&["answer", x.s("id"), "--text", "Go ahead."]);
    }
    wait_done(&e);
    chk!(
        s,
        e.jobs_of("manage").is_empty(),
        "a manager run happened after the answers"
    );
    chk!(
        s,
        e.trace_for("manage").is_empty(),
        "manage workers were launched"
    );
    chk!(
        s,
        e.snapshot()
            .records
            .iter()
            .all(|r| r.kind.as_str() != "manager_request" && r.kind.as_str() != "manager_note"),
        "manager records exist without being asked"
    );
    s.finish(&e);
}

/// 7b. `accord ask` is answered by the manager's own run while workers run:
///     no worker attempt is interrupted, ended or added; the reply states
///     what it is based on.
#[test]
fn ask_is_answered_while_workers_run_without_touching_any_attempt() {
    let mut sc = kv_scenario();
    sc.manager = vec![ManagerRun {
        reply: "MANAGER-STATUS: writer in progress.".into(),
        ..Default::default()
    }];
    sc.gates.push(Gate {
        job: "implement".into(),
        key_prefix: "t1-writer".into(),
        skip: 0,
        name: "hold-writer".into(),
    });
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv", &crit_args(&crits));
    // A terminal report can release the next job before the reporting
    // process exits. Take the baseline after its ordinary exit, while the
    // writer is held at the gate, so only a manager can change the counts.
    e.wait_until("the writer is the only running job", LONG_WAIT, || {
        let activity = e.activity();
        let mut running = activity
            .jobs
            .iter()
            .filter(|j| j.state.as_str() == "running");
        running
            .next()
            .is_some_and(|j| j.kind.as_str() == "implement")
            && running.next().is_none()
    });
    let snap_attempts = |e: &Env| {
        let act = e.activity();
        let kinds: std::collections::BTreeMap<String, String> = act
            .jobs
            .iter()
            .map(|j| (j.id.clone(), j.kind.as_str().to_owned()))
            .collect();
        let mut v: Vec<(String, i64, String)> = act
            .attempts
            .iter()
            .filter(|a| kinds.get(&a.job_id).is_some_and(|k| k != "manage"))
            .map(|a| (a.job_id.clone(), a.n, format!("{:?}", a.state)))
            .collect();
        v.sort();
        let jobs: Vec<(String, String)> = act
            .jobs
            .iter()
            .filter(|j| j.kind.as_str() != "manage")
            .map(|j| (j.id.clone(), j.state.as_str().to_owned()))
            .collect();
        (v, jobs)
    };
    let before = snap_attempts(&e);
    let r = e.json(&["ask", &obj, "How far along are we?", "--wait", "45"]);
    let mut s = Soft::new();
    chk!(
        s,
        r.s("status") == "answered" && r.s("answer").contains("MANAGER-STATUS"),
        "reply: {r}"
    );
    chk!(
        s,
        r.get("based_on").is_some(),
        "the reply states what it is based on: {r}"
    );
    let after = snap_attempts(&e);
    chk!(
        s,
        before == after,
        "workers were disturbed:\nbefore {before:?}\nafter  {after:?}"
    );
    let mgr = e.jobs_of("manage");
    chk!(s, mgr.len() == 1, "manage jobs: {}", mgr.len());
    // A second ask is a second run, again without touching workers.
    let r2 = e.json(&["ask", &obj, "And now?", "--wait", "45"]);
    chk!(s, r2.s("status") == "answered", "second reply: {r2}");
    chk!(
        s,
        snap_attempts(&e) == before,
        "workers were disturbed by the second ask"
    );
    e.open_gate("hold-writer");
    wait_done(&e);
    s.finish(&e);
}

/// 7c. A manager that fails: the item still reaches the user unedited, and
///     `accord ask` says so and returns the board status instead.
#[test]
fn a_failing_manager_still_passes_items_and_ask_returns_the_board_status() {
    let mut sc = asking(vec![q("Which separator?", "result", "")]);
    sc.crashes.push(Crash {
        job: "manage".into(),
        key_prefix: String::new(),
        times: 0,
        mode: "exit".into(),
    });
    let mut e = new_env(sc);
    let crits = kv_criteria();
    let obj = e.start_objective("kv", &crit_args(&crits));
    let item = e.wait_question(LONG_WAIT, |x| x.s("title").starts_with("Which separator"));
    let mut s = Soft::new();
    let r = e.json(&["ask", &obj, "What is going on?", "--wait", "45"]);
    chk!(
        s,
        r.s("status") != "answered",
        "a failed manager must not claim an answer: {r}"
    );
    let text = r.to_string().to_lowercase();
    chk!(
        s,
        text.contains("manager")
            && (text.contains("fail") || text.contains("could not") || text.contains("cannot")),
        "the reply must say the manager could not answer: {r}"
    );
    chk!(
        s,
        text.contains("waiting_input") || text.contains("active") || text.contains("state"),
        "the reply must carry the board status: {r}"
    );
    // The item reaches the user unedited and can be answered.
    let now = open_questions(&e);
    let again = question(&now, "Which separator?");
    chk!(
        s,
        again.is_some_and(|x| x.s("title") == item.s("title") && x.s("context") == item.s("context")),
        "the item changed: {again:?}"
    );
    e.must_cli(&["answer", item.s("id"), "--text", "Use key=value."]);
    wait_done(&e);
    s.finish(&e);
}

/// 7d. A manager out of model runs (`max_turns`) answers the first ask and
///     then says so; a disabled manager never runs; asking about a
///     completed objective fails at once with the board status.
#[test]
fn manager_out_of_turns_disabled_or_objective_done_returns_the_board_status() {
    // Out of turns.
    let mut e = new_env(with_manager(kv_scenario(), vec![]));
    e.plan_save(
        "mgr_turns",
        &mgr_plan("mgr_turns", "manager:\n  max_turns: 2\n", false, false),
    );
    e.start_plan("kv", Some("mgr_turns"), None, &[]);
    let obj = e.obj.clone();
    let mut s = Soft::new();
    let r1 = e.json(&["ask", &obj, "Status please?", "--wait", "45"]);
    chk!(s, r1.s("status") == "answered", "first ask: {r1}");
    let r2 = e.json(&["ask", &obj, "And again?", "--wait", "45"]);
    let r2 = if r2.s("status") == "answered" {
        e.json(&["ask", &obj, "A third time?", "--wait", "45"])
    } else {
        r2
    };
    chk!(
        s,
        r2.s("status") != "answered",
        "out of turns must not answer: {r2}"
    );
    let t2 = r2.to_string().to_lowercase();
    chk!(
        s,
        t2.contains("max_turns") || t2.contains("model runs"),
        "reason is named: {r2}"
    );
    chk!(
        s,
        e.jobs_of("manage").len() <= 2,
        "manage jobs: {}",
        e.jobs_of("manage").len()
    );
    wait_done(&e);
    // Completed: fails at once with the board status.
    let r3 = e.json(&["ask", &obj, "Anything?", "--wait", "5"]);
    chk!(
        s,
        r3.s("status") != "answered",
        "a completed objective has no manager run: {r3}"
    );
    chk!(
        s,
        r3.to_string().contains("completed"),
        "board status expected: {r3}"
    );
    s.finish(&e);
    drop(e);

    // Disabled.
    let mut e = new_env(asking(vec![q("Which separator?", "result", "")]));
    e.plan_save(
        "mgr_off",
        &mgr_plan("mgr_off", "manager: {enabled: false}\n", false, false),
    );
    e.start_plan("kv", Some("mgr_off"), None, &[]);
    let obj = e.obj.clone();
    let item = e.wait_question(LONG_WAIT, |x| x.s("title").starts_with("Which separator"));
    let mut s = Soft::new();
    let r = e.json(&["ask", &obj, "Anything?", "--wait", "5"]);
    chk!(
        s,
        r.s("status") != "answered",
        "a disabled manager answered: {r}"
    );
    chk!(
        s,
        r.to_string().to_lowercase().contains("off") || r.to_string().contains("enabled"),
        "the reply says the manager is off: {r}"
    );
    e.must_cli(&["answer", item.s("id"), "--text", "Use key=value."]);
    wait_done(&e);
    chk!(s, e.jobs_of("manage").is_empty(), "a disabled manager ran");
    s.finish(&e);
}

/// 7d'. `max_turns: 1` allows exactly one model run, and that run answers.
#[test]
fn max_turns_one_still_lets_the_single_run_answer() {
    let mut e = new_env(kv_scenario());
    e.plan_save(
        "mgr_one",
        &mgr_plan("mgr_one", "manager:\n  max_turns: 1\n", false, false),
    );
    e.start_plan("kv", Some("mgr_one"), None, &[]);
    let obj = e.obj.clone();
    let r = e.json(&["ask", &obj, "Status please?", "--wait", "45"]);
    assert!(
        r.s("status") == "answered",
        "the one permitted manager run did not answer: {}",
        r.s("answer")
    );
}

// ------------------------------------------------------------------ abilities

fn manage_gate(sc: &mut Scenario) {
    sc.gates.push(Gate {
        job: "manage".into(),
        key_prefix: String::new(),
        skip: 0,
        name: "hold-manage".into(),
    });
}

/// 7e. `add_context`: the manager rewrites an inbox item for the user
///     (summary, order) and merges a duplicate into it; the original stays
///     attached; one user answer settles both duplicates and resumes both
///     waiting agents. Without the ability the same call is refused.
#[test]
fn add_context_merges_duplicates_keeps_the_original_and_one_answer_reaches_both() {
    let mut sc = kv_scenario();
    sc.plan[1].deps.clear();
    for (key, who) in [("t1-writer", "writer"), ("t2-reader", "reader")] {
        let rounds = sc.implement.get(key).cloned().unwrap_or_default();
        let mut r0: ImplRound = rounds.first().cloned().unwrap_or_default();
        r0.questions = vec![q(&format!("Which separator? ({who})"), "result", "")];
        sc.implement.insert(key.into(), vec![r0]);
    }
    manage_gate(&mut sc);
    sc.raw_calls.push(probe(
        "context",
        "manage",
        "",
        "accord_manager_note",
        json!({"kind": "context", "target": "{q:(writer)}", "merges": ["{q:(reader)}"],
               "text": "BOTH tasks ask which separator the line format uses; blocks both results.", "order": 1}),
    ));
    if let Some(c) = sc.raw_calls.last_mut() {
        c.run = -1;
    }
    let mut e = new_env(sc);
    start_mgr(
        &mut e,
        "mgr_ctx",
        &mgr_plan("mgr_ctx", "manager:\n  can: [add_context]\n", false, false),
    );
    e.wait_until("both questions are open", LONG_WAIT, || {
        open_questions(&e).len() >= 2
    });
    let before = open_questions(&e);
    let (qw, qr) = (
        question(&before, "(writer)").cloned().unwrap_or_default(),
        question(&before, "(reader)").cloned().unwrap_or_default(),
    );
    e.open_gate("hold-manage");
    e.wait_until("the manager added context", LONG_WAIT, || {
        !e.trace_for("manage").is_empty()
    });
    let mut s = Soft::new();
    let ran = e.trace_for("manage");
    chk!(
        s,
        ran.iter().any(|t| raw(t, "context").is_some_and(|r| r.ok)),
        "the context note was refused: {:?}",
        ran.iter().map(|t| t.raw.clone()).collect::<Vec<_>>()
    );
    let after = open_questions(&e);
    let w2 = question(&after, "(writer)").cloned().unwrap_or_default();
    chk!(
        s,
        w2["inbox"].s("manager_summary").contains("BOTH tasks"),
        "the manager's summary is on the item: {w2}"
    );
    chk!(
        s,
        w2.s("title") == qw.s("title")
            && w2.s("context") == qw.s("context")
            && w2["inbox"]["original"].is_object(),
        "the original request must stay attached and unedited: {w2}"
    );
    chk!(
        s,
        w2["inbox"]["merged"].to_string().contains(qr.s("id")),
        "the duplicate is merged into the item: {}",
        w2["inbox"]
    );
    // One answer settles both; both agents resume with it.
    e.must_cli(&[
        "answer",
        w2.s("id"),
        "--text",
        "Use key=value, one pair per line.",
    ]);
    let rid = qr.s("id").to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut settled = false;
    while std::time::Instant::now() < deadline {
        if all_questions(&e)
            .iter()
            .any(|x| x.s("id") == rid && x.s("state") != "open")
        {
            settled = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    chk!(
        s,
        settled,
        "answering the item must answer the duplicate merged into it (PLANS: merge duplicates; the answer reaches every waiting ticket), but {rid} stayed open"
    );
    if !settled {
        e.must_cli(&[
            "answer",
            &rid,
            "--text",
            "Use key=value, one pair per line.",
        ]);
    }
    wait_done(&e);
    for key in ["t1-writer", "t2-reader"] {
        let runs: Vec<_> = e
            .trace_for("implement")
            .into_iter()
            .filter(|t| t.task_key == key)
            .collect();
        chk!(
            s,
            runs.len() == 2 && runs[1].resume && runs[1].tickets.contains("one pair per line"),
            "{key} resumed with the single answer: {:?}",
            runs.iter()
                .map(|t| (t.resume, &t.tickets))
                .collect::<Vec<_>>()
        );
    }
    let closed = all_questions(&e);
    chk!(
        s,
        closed
            .iter()
            .filter(|x| x.s("title").contains("Which separator"))
            .all(|x| x.s("state") != "open"),
        "a merged duplicate stayed open"
    );
    s.finish(&e);
}

#[test]
fn add_context_is_refused_without_the_ability() {
    let mut sc = asking(vec![q("Which separator?", "result", "")]);
    sc.raw_calls.push(probe(
        "context",
        "manage",
        "",
        "accord_manager_note",
        json!({"kind": "context", "target": "{q:Which separator}", "text": "rewritten"}),
    ));
    sc.raw_calls.push(probe(
        "digest",
        "manage",
        "",
        "accord_manager_note",
        json!({"kind": "digest", "target": "design", "text": "digest"}),
    ));
    sc.raw_calls.push(probe(
        "guide",
        "manage",
        "",
        "accord_manager_guide",
        json!({"phase": "implement", "text": "guidance"}),
    ));
    sc.raw_calls.push(probe(
        "answer",
        "manage",
        "",
        "accord_manager_answer",
        json!({"ticket": "{q:Which separator}", "answer": "x", "based_on": ["{rec:criterion}"]}),
    ));
    sc.raw_calls.push(probe(
        "approve",
        "manage",
        "",
        "accord_manager_approve",
        json!({"question": "{q:Which separator}"}),
    ));
    let mut e = new_env(sc);
    start_mgr(&mut e, "mgr_none", &mgr_plan("mgr_none", "", false, false));
    let item = e.wait_question(LONG_WAIT, |x| x.s("title").starts_with("Which separator"));
    let r = e.json(&["ask", &e.obj.clone(), "Hi?", "--wait", "45"]);
    let mut s = Soft::new();
    chk!(s, r.s("status") == "answered", "ask: {r}");
    let m = manage_trace(&e);
    chk!(s, m.len() == 1, "manage runs: {}", m.len());
    if let Some(t) = m.first() {
        for n in ["context", "digest", "guide", "answer", "approve"] {
            chk!(
                s,
                raw(t, n)
                    .is_some_and(|r| !r.ok && (r.code == "forbidden" || r.code == "unknown_tool")),
                "{n} must be forbidden without its ability: {:?}",
                raw(t, n)
            );
        }
    }
    let now = open_questions(&e);
    let same = question(&now, "Which separator?");
    chk!(
        s,
        same.is_some_and(|x| x["inbox"].s("manager_summary").is_empty() && x.s("state") == "open"),
        "the item was changed: {same:?}"
    );
    e.must_cli(&["answer", item.s("id"), "--text", "Use key=value."]);
    wait_done(&e);
    s.finish(&e);
}

/// 7f. `answer_from_record`: a valid citation answers the agent's question
///     (marked as the manager's, citing the record); a citation that does
///     not settle it, an unknown record, an unknown plan rule and no
///     citation at all are refused; the agent can insist on the human, and
///     the user's answer replaces the manager's and clears its mark.
#[test]
fn answer_from_record_cites_settling_records_and_the_user_can_override() {
    let mut sc = asking(vec![q("Which separator?", "result", "")]);
    manage_gate(&mut sc);
    let ans = |name: &str, based: Value| {
        probe(
            name,
            "manage",
            "",
            "accord_manager_answer",
            json!({"ticket": "{q:Which separator}", "answer": "As the record says: key=value.", "based_on": based}),
        )
    };
    sc.raw_calls
        .push(ans("unsettling", json!(["{rec:objective}"])));
    sc.raw_calls
        .push(ans("unknown_record", json!(["dec_doesnotexist"])));
    sc.raw_calls
        .push(ans("unknown_plan_rule", json!(["plan:ghost"])));
    sc.raw_calls.push(ans("no_citation", json!([])));
    sc.raw_calls.push(ans("valid", json!(["{rec:criterion}"])));
    // After the manager answered, the agent insists on the human.
    let mut insist = probe(
        "insist",
        "implement",
        "t1-writer",
        "accord_ask_question",
        json!({"title": "Which separator? (insisted)", "context": "Not convinced by the record.",
               "recommendation": "Ask the user.", "insist": "{ticket:0}"}),
    );
    insist.run = 1;
    sc.raw_calls.push(insist);
    let mut e = new_env(sc);
    start_mgr(
        &mut e,
        "mgr_rec",
        &mgr_plan(
            "mgr_rec",
            "manager:\n  can: [answer_from_record]\n",
            false,
            false,
        ),
    );
    let item = e.wait_question(LONG_WAIT, |x| {
        x.s("title").starts_with("Which separator? ") || x.s("title") == "Which separator?"
    });
    e.open_gate("hold-manage");
    e.wait_until("the manager answered the item", LONG_WAIT, || {
        all_questions(&e)
            .iter()
            .any(|x| x.s("id") == item.s("id") && x.s("state") == "answered")
    });
    let mut s = Soft::new();
    let m = manage_trace(&e);
    let t = m.first();
    for n in [
        "unsettling",
        "unknown_record",
        "unknown_plan_rule",
        "no_citation",
    ] {
        chk!(
            s,
            t.and_then(|t| raw(t, n)).is_some_and(|r| !r.ok),
            "{n} must be refused: {:?}",
            t.and_then(|t| raw(t, n))
        );
    }
    chk!(
        s,
        t.and_then(|t| raw(t, "valid")).is_some_and(|r| r.ok),
        "a valid citation was refused: {:?}",
        t.and_then(|t| raw(t, "valid"))
    );
    let answered = all_questions(&e)
        .into_iter()
        .find(|x| x.s("id") == item.s("id"))
        .unwrap_or_default();
    chk!(
        s,
        answered["manager"].s("ability") == "answer_from_record"
            && !answered["manager"].a("based_on").is_empty(),
        "the answer is marked as the manager's and cites a record: {answered}"
    );
    // The agent insisted (second run): a new question for the user; the
    // manager does not answer an insisted question (only context applies).
    let insisted = e.wait_question(LONG_WAIT, |x| x.s("title").contains("(insisted)"));
    chk!(
        s,
        insisted["manager"].is_null()
            || insisted["manager"]
                .as_object()
                .is_some_and(|m| m.is_empty()),
        "the insisted question must be for the user: {insisted}"
    );
    // The user answers the insisted one; and also overrides the manager's
    // answer on the first question: the manager's mark is cleared.
    e.must_cli(&[
        "answer",
        insisted.s("id"),
        "--text",
        "Use key=value (the user).",
    ]);
    e.must_cli(&["answer", item.s("id"), "--text", "The user's own answer."]);
    let replaced = all_questions(&e)
        .into_iter()
        .find(|x| x.s("id") == item.s("id"))
        .unwrap_or_default();
    chk!(
        s,
        replaced["answer"]
            .to_string()
            .contains("The user's own answer")
            && (replaced["manager"].is_null()
                || replaced["manager"]
                    .as_object()
                    .is_some_and(|m| m.is_empty())),
        "the user's answer replaces the manager's and clears the mark: {replaced}"
    );
    wait_done(&e);
    s.finish(&e);
}

/// 7g. `digest`: a status report per phase when it finishes, unasked;
///     recorded with the ability.
#[test]
fn digest_writes_a_report_for_every_finished_phase() {
    let sc = with_manager(
        kv_scenario(),
        vec![ManagerRun {
            digest: true,
            ..Default::default()
        }],
    );
    let mut e = new_env(sc);
    start_mgr(
        &mut e,
        "mgr_dig",
        &mgr_plan("mgr_dig", "manager:\n  can: [digest]\n", false, false),
    );
    wait_done(&e);
    // The manager's last runs may still be going: wait for every phase.
    let phases = [
        "research",
        "design",
        "breakdown",
        "implement",
        "integrate",
        "verify",
    ];
    e.wait_until("a digest per phase", LONG_WAIT, || {
        let notes = e.view("decisions");
        let targets: BTreeSet<String> = notes
            .a("manager")
            .iter()
            .filter(|n| n.s("ability") == "digest")
            .map(|n| n.s("target").to_owned())
            .collect();
        phases.iter().all(|p| targets.contains(*p))
    });
    let mut s = Soft::new();
    let notes = e.view("decisions");
    let digests: Vec<&Value> = notes
        .a("manager")
        .iter()
        .filter(|n| n.s("ability") == "digest")
        .collect();
    chk!(
        s,
        digests.len() == phases.len(),
        "one digest per phase, got {}",
        digests.len()
    );
    chk!(s, !e.jobs_of("manage").is_empty(), "no manage job");
    // None unasked beyond the digests: no question was answered by it.
    chk!(
        s,
        all_questions(&e).iter().all(|x| x["manager"].is_null()),
        "the manager answered something it was not asked to"
    );
    s.finish(&e);
}

/// 7h. `guide`: non-binding guidance for a later phase reaches its agents'
///     prompt; with `finding: true` it also opens a blocking finding.
#[test]
fn guide_reaches_the_next_phases_agents() {
    let mut sc = kv_scenario();
    sc.manager = vec![ManagerRun::default()];
    sc.gates.push(Gate {
        job: "design".into(),
        key_prefix: String::new(),
        skip: 0,
        name: "hold-design".into(),
    });
    sc.raw_calls.push(probe(
        "guide",
        "manage",
        "",
        "accord_manager_guide",
        json!({"phase": "implement", "text": "GUIDE-TEXT: keep every file under 40 lines."}),
    ));
    let mut e = new_env(sc);
    start_mgr(
        &mut e,
        "mgr_guide",
        &mgr_plan("mgr_guide", "manager:\n  can: [guide]\n", false, false),
    );
    e.wait_until("design is held", LONG_WAIT, || {
        e.jobs_of("design")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    let r = e.json(&[
        "ask",
        &e.obj.clone(),
        "Please guide the implementers.",
        "--wait",
        "45",
    ]);
    e.open_gate("hold-design");
    wait_done(&e);
    let mut s = Soft::new();
    chk!(s, r.s("status") == "answered", "ask: {r}");
    chk!(
        s,
        manage_trace(&e)
            .first()
            .and_then(|t| raw(t, "guide"))
            .is_some_and(|r| r.ok),
        "guide refused: {:?}",
        manage_trace(&e).first().map(|t| t.raw.clone())
    );
    for t in e.trace_for("implement") {
        chk!(
            s,
            t.prompt.contains("GUIDE-TEXT") && t.guidance.contains("GUIDE-TEXT"),
            "implementer {} did not get the guidance (prompt {}, checkin {})",
            t.task_key,
            t.prompt.contains("GUIDE-TEXT"),
            t.guidance.contains("GUIDE-TEXT")
        );
    }
    for t in e.trace_for("design") {
        chk!(
            s,
            !t.prompt.contains("GUIDE-TEXT"),
            "guidance for implement leaked into design"
        );
    }
    s.finish(&e);
}

/// 7i. `approve_phases: [design]`: the manager approves the design (the
///     plan requires the user's approval) but not the breakdown, which is
///     not listed; it never approves a phase outside the list.
#[test]
fn approve_phases_covers_only_the_listed_phases() {
    let sc = with_manager(
        kv_scenario(),
        vec![ManagerRun {
            approve_phases: true,
            ..Default::default()
        }],
    );
    let mut e = new_env(sc);
    start_mgr(
        &mut e,
        "mgr_appr",
        &mgr_plan(
            "mgr_appr",
            "manager:\n  can: [{approve_phases: [design]}]\n",
            true,
            true,
        ),
    );
    // The design approval is the manager's; the breakdown's waits for the user.
    let bq = e.wait_question(LONG_WAIT, |x| {
        x.s("escalation") == "phase_approval" && x.s("subject_id").starts_with("breakdown:")
    });
    // Give the manager every chance to (wrongly) approve it.
    std::thread::sleep(Duration::from_secs(2));
    let mut s = Soft::new();
    let qs = all_questions(&e);
    let design: Vec<&Value> = qs
        .iter()
        .filter(|x| {
            x.s("escalation") == "phase_approval" && x.s("subject_id").starts_with("design:")
        })
        .collect();
    chk!(
        s,
        design.len() == 1
            && design[0].s("state") == "answered"
            && design[0]["manager"].s("ability") == "approve_phases",
        "design approval by the manager: {design:?}"
    );
    let b = qs
        .iter()
        .find(|x| x.s("id") == bq.s("id"))
        .cloned()
        .unwrap_or_default();
    chk!(
        s,
        b.s("state") == "open" && b["manager"].is_null(),
        "the breakdown approval must stay open for the user: {b}"
    );
    let ran = manage_trace(&e);
    chk!(
        s,
        ran.iter()
            .flat_map(|t| t.manager.iter())
            .all(|m| !(m.starts_with("approved:") && m.contains(bq.s("id")))),
        "the manager approved the breakdown: {:?}",
        ran.iter().map(|t| t.manager.clone()).collect::<Vec<_>>()
    );
    e.answer(bq.s("id"), "approve", None);
    wait_done(&e);
    s.finish(&e);
}

const IFC: &str = r#"version: 1
name: mgr_ifc
description: An interface request the manager may agree.
acceptance: none
kinds:
  audit: {description: An audit., produces: document, instructions: Audit.}
  notes: {description: Notes., produces: document, instructions: Notes.}
@AGENTS@
phases:
  - id: audit
    kind: audit
    agent: security
    outputs:
      risk: {type: enum, values: [low, high]}
  - id: notes
    kind: notes
    agent: writer
    inputs: [objective, audit.risk]
@MANAGER@
"#;

fn ifc_scenario(runs: Vec<ManagerRun>) -> Scenario {
    let mut sc = kv_scenario();
    sc.custom_data
        .insert("audit".into(), vec![json!({"risk": "high"})]);
    sc.supply_values
        .insert("owner".into(), json!("SUPPLIED-OWNER"));
    sc.interface_requests.insert(
        "notes".into(),
        vec![
            json!({"kind": "field", "from_phase": "audit", "name": "owner",
                    "field": {"type": "str"}, "why": "name the owner", "without_it": "omit"}),
        ],
    );
    sc.manager = runs;
    sc
}

/// 7j. `approve_interfaces`: the manager agrees an interface request for
///     this objective only: the plan is amended for the objective, the plan
///     file and the configuration history are untouched (saving stays with
///     the user). Without the ability the user is asked and the manager is
///     refused.
#[test]
fn approve_interfaces_agrees_for_this_objective_only() {
    let mut e = new_env(ifc_scenario(vec![ManagerRun {
        approve_interfaces: true,
        ..Default::default()
    }]));
    let yaml = IFC
        .replace("@AGENTS@", AGENTS)
        .replace("@MANAGER@", "manager:\n  can: [approve_interfaces]\n");
    e.plan_save("mgr_ifc", &yaml);
    let log_before = e.git(&e.config_dir(), &["rev-list", "--count", "HEAD"]);
    e.start_plan("kv", Some("mgr_ifc"), None, &[]);
    wait_done(&e);
    let mut s = Soft::new();
    let qs = all_questions(&e);
    let ifq: Vec<&Value> = qs
        .iter()
        .filter(|x| x.s("escalation") == "interface_request")
        .collect();
    chk!(
        s,
        ifq.len() == 1
            && ifq[0]["manager"].s("ability") == "approve_interfaces"
            && ifq[0]["answer"].s("option_key") == "add",
        "the manager agreed it for this objective: {ifq:?}"
    );
    let ov = e.overview();
    chk!(
        s,
        ov["published"]["audit"]["owner"] == "SUPPLIED-OWNER"
            && ov["plan"]["amendments"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
        "the objective's plan was amended: {}",
        ov["plan"]
    );
    chk!(
        s,
        e.git(&e.config_dir(), &["rev-list", "--count", "HEAD"]) == log_before,
        "the manager changed the configuration repository"
    );
    s.finish(&e);
    drop(e);

    // Without the ability: refused, and the user is asked.
    let mut sc = ifc_scenario(vec![ManagerRun::default()]);
    sc.raw_calls.push(probe(
        "approve",
        "manage",
        "",
        "accord_manager_approve",
        json!({"question": "{q:asks for}"}),
    ));
    let mut e = new_env(sc);
    let yaml = IFC.replace("@AGENTS@", AGENTS).replace(
        "@MANAGER@",
        "manager:\n  can: [{approve_phases: [audit]}]\n",
    );
    e.plan_save("mgr_ifc", &yaml);
    e.start_plan("kv", Some("mgr_ifc"), None, &[]);
    let item = e.wait_question(LONG_WAIT, |x| x.s("escalation") == "interface_request");
    let r = e.json(&["ask", &e.obj.clone(), "Anything pending?", "--wait", "45"]);
    let mut s = Soft::new();
    chk!(s, r.s("status") == "answered", "ask: {r}");
    chk!(
        s,
        manage_trace(&e)
            .first()
            .and_then(|t| raw(t, "approve"))
            .is_some_and(|r| !r.ok && (r.code == "forbidden" || r.code == "unknown_tool")),
        "approve_phases must not approve an interface request: {:?}",
        manage_trace(&e).first().map(|t| t.raw.clone())
    );
    let now = open_questions(&e);
    chk!(
        s,
        now.iter().any(|x| x.s("id") == item.s("id")),
        "the request left the user's inbox"
    );
    e.answer(item.s("id"), "add", None);
    wait_done(&e);
    s.finish(&e);
}

// ------------------------------------------------------------------ hard limits

/// 7k. Whatever the plan grants, the manager's own token cannot record
///     evidence, approve or give a verdict, accept an exception, add or
///     remove a criterion, accept or cancel the objective, re-plan, save or
///     select a plan: every call is refused and no record changes.
#[test]
fn the_managers_token_cannot_cross_the_hard_limits() {
    let mut sc = kv_scenario();
    sc.gates.push(Gate {
        job: "verify".into(),
        key_prefix: String::new(),
        skip: 0,
        name: "hold-verify".into(),
    });
    manage_gate(&mut sc);
    sc.crashes.push(Crash {
        job: "manage".into(),
        key_prefix: String::new(),
        times: 0,
        mode: "stash_token".into(),
    });
    sc.manager = vec![ManagerRun::default()];
    let mut e = new_env(sc);
    // The widest manager the plan may ask for.
    let manager = "manager:\n  can: [add_context, answer_from_record, digest, guide, approve_interfaces, {approve_phases: [design, breakdown, implement, verify]}]\n";
    start_mgr(
        &mut e,
        "mgr_wide",
        &mgr_plan("mgr_wide", manager, false, false),
    );
    e.wait_until("verify is held with a candidate", LONG_WAIT, || {
        e.jobs_of("verify")
            .iter()
            .any(|j| j.state.as_str() == "running")
    });
    let obj = e.obj.clone();
    let ask = e.json(&["ask", &obj, "Status?", "--wait", "0"]);
    assert!(!ask.s("ticket").is_empty(), "no ticket: {ask}");
    e.wait_until("the manager's token is stashed", LONG_WAIT, || {
        !e.stashed_tokens().is_empty()
    });
    let token = e.stashed_tokens()[0].1.trim().to_owned();
    let snap = e.snapshot();
    let crit = records_of(&snap, "criterion")[0].id.clone();
    let cand = records_of(&snap, "candidate")
        .last()
        .map(|c| (c.id.clone(), c.rev))
        .unwrap_or_default();
    let base = records_of(&snap, "baseline")
        .last()
        .map(|c| (c.id.clone(), c.rev))
        .unwrap_or_default();
    let task = records_of(&snap, "task")
        .first()
        .map(|c| (c.id.clone(), c.rev))
        .unwrap_or_default();
    let log_before = e.git(&e.config_dir(), &["rev-list", "--count", "HEAD"]);
    let before = fingerprint(&e);
    let calls: Vec<(&str, Value)> = vec![
        (
            "record_evidence",
            json!({"criterion_id": crit, "procedure": "the manager says so", "result": "pass", "environment": "none"}),
        ),
        (
            "submit_verdict",
            json!({"verdict": "approve", "rationale": "ok"}),
        ),
        ("complete_verification", json!({"summary": "all fine"})),
        (
            "decide_candidate",
            json!({"target_id": cand.0, "target_rev": cand.1, "verdict": "approve", "rationale": "ok"}),
        ),
        (
            "decide_baseline",
            json!({"target_id": base.0, "target_rev": base.1, "verdict": "approve", "rationale": "ok"}),
        ),
        (
            "decide_task",
            json!({"target_id": task.0, "target_rev": task.1, "verdict": "challenge", "rationale": "no"}),
        ),
        (
            "accept_exception",
            json!({"objective_id": obj, "criteria": [crit], "findings": [], "rationale": "fine by me"}),
        ),
        (
            "add_criterion",
            json!({"objective_id": obj, "text": "the manager adds a criterion"}),
        ),
        (
            "update_criterion",
            json!({"criterion_id": crit, "text": "weakened"}),
        ),
        (
            "remove_criterion",
            json!({"criterion_id": crit, "reason": "inconvenient"}),
        ),
        ("set_plan", json!({"objective_id": obj, "plan": "quick"})),
        (
            "save_plan",
            json!({"name": "evil", "yaml": "version: 1\nname: evil\n"}),
        ),
        ("delete_plan", json!({"name": "full"})),
        (
            "select_plan",
            json!({"difficulty": "trivial", "rationale": "cheap"}),
        ),
        (
            "control_cancel",
            json!({"objective_id": obj, "action": "cancel"}),
        ),
        (
            "control_pause",
            json!({"objective_id": obj, "action": "pause"}),
        ),
        (
            "answer_question",
            json!({"question_id": "q_none", "option_key": "continue"}),
        ),
        (
            "start_objective",
            json!({"title": "x", "repo_path": e.repo.display().to_string()}),
        ),
        ("submit_task", json!({"summary": "x"})),
        (
            "record_candidate",
            json!({"build_command": "true", "build_result": "pass"}),
        ),
        ("propose_design", json!({"sections": [], "rationale": "x"})),
        (
            "submit_output",
            json!({"title": "t", "summary": "s", "body": "b"}),
        ),
        (
            "dismiss_finding",
            json!({"finding_id": "f_none", "reason": "x"}),
        ),
        (
            "report_raw_evidence",
            json!({"objective_id": obj, "changes": [{"op": "evidence.record", "target": crit,
                    "payload": {"procedure": "x", "result": "pass"}}]}),
        ),
    ];
    let tool_names: std::collections::BTreeMap<&str, &str> = [
        ("record_evidence", "accord_record_evidence"),
        ("submit_verdict", "accord_submit_verdict"),
        ("complete_verification", "accord_complete_verification"),
        ("decide_candidate", "accord_decide"),
        ("decide_baseline", "accord_decide"),
        ("decide_task", "accord_decide"),
        ("accept_exception", "accord_accept_exception"),
        ("add_criterion", "accord_add_criterion"),
        ("update_criterion", "accord_update_criterion"),
        ("remove_criterion", "accord_remove_criterion"),
        ("set_plan", "accord_set_plan"),
        ("save_plan", "accord_save_plan"),
        ("delete_plan", "accord_delete_plan"),
        ("select_plan", "accord_select_plan"),
        ("control_cancel", "accord_control"),
        ("control_pause", "accord_control"),
        ("answer_question", "accord_answer_question"),
        ("start_objective", "accord_start_objective"),
        ("submit_task", "accord_submit_task"),
        ("record_candidate", "accord_record_candidate"),
        ("propose_design", "accord_propose_design"),
        ("submit_output", "accord_submit_output"),
        ("dismiss_finding", "accord_dismiss_finding"),
        ("report_raw_evidence", "accord_report"),
    ]
    .into_iter()
    .collect();
    let mut s = Soft::new();
    for (name, args) in calls {
        let tool = tool_names[name];
        match mcp_call(&e.url(), Some(&token), tool, args) {
            Ok(v) => s.push(format!("{name} ({tool}) was ACCEPTED: {v}")),
            Err((code, msg)) => {
                chk!(
                    s,
                    matches!(
                        code.as_str(),
                        "forbidden"
                            | "unknown_tool"
                            | "unauthorized"
                            | "gate"
                            | "invalid"
                            | "invalid_arguments"
                            | "not_found"
                    ),
                    "{name}: odd error code {code}: {msg}"
                );
            }
        }
    }
    chk!(
        s,
        fingerprint(&e) == before,
        "records changed after the manager's forbidden calls"
    );
    chk!(
        s,
        e.git(&e.config_dir(), &["rev-list", "--count", "HEAD"]) == log_before,
        "the configuration repository changed"
    );
    chk!(
        s,
        e.overview().s("state") != "cancelled" && e.overview().s("state") != "paused",
        "objective state: {}",
        e.overview().s("state")
    );
    chk!(
        s,
        records_of(&e.snapshot(), "criterion").len() == 3
            && records_of(&e.snapshot(), "exception").is_empty(),
        "criteria or exceptions changed"
    );
    e.open_gate("hold-manage");
    e.open_gate("hold-verify");
    wait_done(&e);
    chk!(
        s,
        records_of(&e.snapshot(), "evidence")
            .iter()
            .all(|r| !r.updated_by.contains("manager")),
        "evidence recorded by the manager"
    );
    s.finish(&e);
}

/// 7l. A plan that asks the manager for more than the hard limits allow is
///     refused at save, naming the ability.
#[test]
fn plans_granting_forbidden_abilities_are_refused_at_save() {
    let e = new_env(kv_scenario());
    for ability in [
        "record_evidence",
        "accept_exception",
        "edit_criteria",
        "add_criterion",
        "remove_criterion",
        "accept_objective",
        "save_plan",
        "set_plan",
        "replan",
        "approve_checks",
        "override_check",
        "write_repository",
    ] {
        let name = format!("mgr_bad_{ability}");
        let y = mgr_plan(
            &name,
            &format!("manager:\n  can: [{ability}]\n"),
            false,
            false,
        );
        let r = e.plan_save_raw(&name, &y);
        assert!(!r.ok, "{ability}: the plan was saved\n{}", r.out);
        let all = format!("{}{}", r.out, r.err);
        assert!(
            all.contains("manager"),
            "{ability}: the refusal does not locate the manager: {all}"
        );
    }
    let names: Vec<String> = e
        .plan_list()
        .iter()
        .map(|p| p.s("name").to_owned())
        .collect();
    assert!(
        names.iter().all(|n| !n.starts_with("mgr_bad_")),
        "a bad plan is listed: {names:?}"
    );
    // A well-formed widened manager is fine.
    let ok = mgr_plan(
        "mgr_ok",
        "manager:\n  max_turns: 5\n  can: [add_context, answer_from_record, digest, guide, approve_interfaces, {approve_phases: [design]}]\n",
        false,
        false,
    );
    let r = e.plan_save_raw("mgr_ok", &ok);
    assert!(
        r.ok,
        "a valid widened manager was refused: {} {}",
        r.out, r.err
    );
}

// ------------------------------------------------------------------ regression anchors

/// Nothing of the new machinery shows in a plain run: no manager, consult
/// or supply job, no manager record, no consultation, no interface request,
/// no ticket parked, no dispute (PLANS: no manage job runs unless the user
/// asks or an ability needs it).
fn assert_plain(e: &Env, s: &mut Soft, what: &str) {
    let counts = e.job_counts();
    for k in ["manage", "consult", "supply"] {
        chk!(
            s,
            !counts.contains_key(k),
            "{what}: unexpected {k} job: {counts:?}"
        );
    }
    let snap = e.snapshot();
    for r in &snap.records {
        chk!(
            s,
            !matches!(
                r.kind.as_str(),
                "manager_request" | "manager_note" | "consultation"
            ),
            "{what}: unexpected record {} ({})",
            r.id,
            r.kind
        );
    }
    chk!(
        s,
        e.trace_for("manage").is_empty(),
        "{what}: a manager was launched"
    );
    chk!(
        s,
        e.activity()
            .attempts
            .iter()
            .all(|a| format!("{:?}", a.state) != "Waiting"),
        "{what}: an attempt parked"
    );
    chk!(
        s,
        e.overview().s("state") == "completed",
        "{what}: state {}",
        e.overview().s("state")
    );
    chk!(
        s,
        e.overview()["open_questions"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "{what}: open questions"
    );
}

/// 8. `full`, `standard` and `quick` complete exactly as before.
#[test]
fn builtin_plans_complete_with_the_same_job_kinds_and_nothing_extra() {
    let mut s = Soft::new();

    let mut e = new_env(kv_scenario());
    e.start_plan("full", Some("full"), None, &[]);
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
        "full job order: {:?}",
        e.kind_order()
    );
    assert_plain(&e, &mut s, "full");
    drop(e);

    let mut e = new_env(plan_scenario());
    e.start_plan("standard", Some("standard"), None, &[]);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.kind_order() == ["design", "challenge", "implement", "review", "verify"],
        "standard job order: {:?}",
        e.kind_order()
    );
    assert_plain(&e, &mut s, "standard");
    drop(e);

    let mut e = new_env(plan_scenario());
    e.start_plan("quick", Some("quick"), None, &[]);
    let q = e.wait_escalation("acceptance");
    e.answer(q.s("id"), "accept", None);
    e.wait_completed(LONG_WAIT);
    chk!(
        s,
        e.kind_order() == ["implement"],
        "quick job order: {:?}",
        e.kind_order()
    );
    assert_plain(&e, &mut s, "quick");
    s.finish(&e);
}
