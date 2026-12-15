//! Area B (communication): asking the objective's manager. The user's
//! app and the CLI ask; the manager answers from the board without touching
//! a working agent, says so when it cannot run, and is a separate worker
//! (own assignment, session and read-only checkout).

mod common;
mod comms;

use std::time::Duration;

use accord_systest::wait_until;
use comms::*;
use serde_json::{Value, json};

fn plan_with_manager(name: &str, manager: &str) -> String {
    format!(
        "version: 1
name: {name}
description: Plan with a manager setting.
use_when: system tests of the manager
acceptance: user
agents:
  dev: {{profile: claude}}
  mgr: {{profile: claude}}
{manager}
phases:
  - id: implement
    kind: implement
    agent: dev
"
    )
}

async fn wait_runs(rig: &Rig, kind: &str, n: usize) {
    for _ in 0..600 {
        if rig.fe.runs_of(kind).len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("fewer than {n} runs of {kind}: {:?}", rig.fe.runs());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_with_wait_answers_and_never_touches_the_working_agent() {
    let rig = Rig::new().await;
    rig.save_plan(SOLO_PLAN).await;
    // The implementer is busy (hung) for the whole test.
    rig.fe.set_control(&json!({"hang_kinds": ["implement"]}));
    let obj = rig.start("solo", "mgr-1").await;
    wait_runs(&rig, "implement", 1).await;
    let before = rig.user.activity(&obj).await;
    let impl_job = before["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "implement")
        .unwrap()
        .clone();
    assert_eq!(impl_job["state"], "running");

    let mut apps = rig.apps().await;
    for (i, app) in apps.iter_mut().enumerate() {
        let t = app.name();
        let q = format!("how far along are we? ({t})");
        let r = app
            .call("accord_ask_manager", json!({"objective_id": obj, "question": q, "wait_seconds": 20, "request_id": format!("ask-{i}")}))
            .await;
        let r = r.ok("ask").clone();
        assert_eq!(r["status"], "answered", "[{t}] {r}");
        assert!(
            r["answer"].as_str().unwrap().contains(&q),
            "[{t}] the manager saw this question: {r}"
        );
        assert_eq!(r["based_on"], json!([]));
        assert_eq!(r["objective_id"], json!(obj));
        assert_eq!(r["question"], json!(q));
        assert!(
            r["ticket"].as_str().unwrap().starts_with("mreq_"),
            "[{t}] {r}"
        );
        assert_eq!(r["request_id"], format!("ask-{i}"));
    }
    // The CLI.
    let c = rig
        .cli(&["ask", &obj, "status please", "--wait", "20"])
        .await;
    assert_eq!(c.code, 0, "{}", c.stderr);
    let j = c.json();
    assert_eq!(j["status"], "answered");
    assert!(
        j["answer"].as_str().unwrap().contains("status please"),
        "{j}"
    );
    assert!(
        j["request_id"].as_str().unwrap().starts_with("req_"),
        "the generated request id is printed: {j}"
    );

    // The working agent was never involved: same running attempt, one run.
    let after = rig.user.activity(&obj).await;
    let impl_job_after = after["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "implement")
        .unwrap()
        .clone();
    assert_eq!(impl_job_after["state"], "running");
    assert_eq!(
        impl_job_after["attempts"], impl_job["attempts"],
        "no new attempt of the working job"
    );
    assert_eq!(impl_job_after["id"], impl_job["id"]);
    assert_eq!(
        rig.fe.runs_of("implement").len(),
        1,
        "the implementer was not restarted or re-prompted"
    );
    let running_impl: Vec<&Value> = after["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["job_id"] == impl_job["id"])
        .collect();
    assert_eq!(running_impl.len(), 1);
    assert_eq!(running_impl[0]["state"], "running");
    // The manager is its own assignment with its own session and a read-only checkout.
    let mgr_asg: Vec<&Value> = after["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["persona"] == "manager")
        .collect();
    assert_eq!(
        mgr_asg.len(),
        1,
        "one persistent manager assignment per objective: {after}"
    );
    let dev_asg = after["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["persona"] == "implementer")
        .unwrap();
    assert_ne!(mgr_asg[0]["session_id"], dev_asg["session_id"]);
    assert_eq!(mgr_asg[0]["subject_id"], json!(obj));
    let mruns = rig.fe.runs_of("manage");
    assert!(mruns.len() >= 3, "{mruns:?}");
    for r in &mruns {
        assert_eq!(r["persona"], "manager");
        assert_eq!(
            r["session"], mgr_asg[0]["session_id"],
            "the manager keeps one session"
        );
        let wd = r["work_dir"].as_str().unwrap();
        assert!(
            wd.contains("read-"),
            "read-only checkout, not the task worktree: {wd}"
        );
        assert!(!wd.contains("task-"));
    }
    assert!(
        mruns[1..].iter().all(|r| r["resume"] == true),
        "later asks resume the session"
    );
    // Everything is on the board: the decisions view lists each request, answered.
    let dv = app_board(&rig, &obj, "decisions").await;
    let reqs = manager_requests(&dv);
    assert_eq!(reqs.len(), 3, "{dv}");
    assert!(reqs.iter().all(|r| r["state"] == "answered"), "{reqs:?}");
    let notes: Vec<&Value> = dv["manager"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "reply")
        .collect();
    assert_eq!(notes.len(), 3, "each reply is recorded as a note: {dv}");
}

/// The manager's requests in the decisions view (it also lists its notes).
fn manager_requests(dv: &Value) -> Vec<Value> {
    dv["manager"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["trigger"].is_string())
        .cloned()
        .collect()
}

async fn app_board(rig: &Rig, obj: &str, view: &str) -> Value {
    rig.user
        .ok("accord_board", json!({"objective_id": obj, "view": view}))
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_without_waiting_returns_a_ticket_to_fetch_later() {
    let rig = Rig::new().await;
    rig.save_plan(SOLO_PLAN).await;
    rig.fe
        .set_control(&json!({"hang_kinds": ["manage", "implement"]}));
    let obj = rig.start("solo", "mgr-2").await;
    wait_runs(&rig, "implement", 1).await;
    let t0 = std::time::Instant::now();
    let r = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "where are we?", "wait_seconds": 0}),
        )
        .await;
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "wait_seconds 0 returns at once"
    );
    assert_eq!(r["status"], "pending", "{r}");
    let ticket = r["ticket"].as_str().unwrap().to_owned();
    assert!(
        r["note"].as_str().unwrap().contains(&ticket)
            || r["note"].as_str().unwrap().contains("ticket"),
        "{r}"
    );
    // Fetching with the ticket (no question) while the manager is busy: still pending.
    let again = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"ticket": ticket, "wait_seconds": 1}),
        )
        .await;
    assert_eq!(again["status"], "pending");
    assert_eq!(again["question"], "where are we?");
    // Asking the identical question again with a new request id is a new ticket.
    let other = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "where are we?", "wait_seconds": 0}),
        )
        .await;
    assert_ne!(other["ticket"], json!(ticket));
    // The manager finishes (the hung run dies, the next one answers).
    wait_until(Duration::from_secs(20), "the manager run to hang", || {
        let fe = &rig.fe;
        async move { fe.hung_pid("manage") > 0 }
    })
    .await;
    let pid = rig.fe.hung_pid("manage");
    rig.fe.set_control(&json!({"hang_kinds": ["implement"]}));
    rig.fe.clear_hung("manage");
    accord_systest::kill_process(pid);
    let done = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"ticket": ticket, "wait_seconds": 30}),
        )
        .await;
    assert_eq!(done["status"], "answered", "{done}");
    assert!(
        done["answer"].as_str().unwrap().contains("where are we?"),
        "{done}"
    );
    // Over the CLI the same ticket fetch is not available; the board shows it.
    let again = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"ticket": ticket, "wait_seconds": 0}),
        )
        .await;
    assert_eq!(
        again["status"], "answered",
        "an answered ticket stays readable: {again}"
    );
    let other = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"ticket": other["ticket"], "wait_seconds": 30}),
        )
        .await;
    assert_eq!(other["status"], "answered", "{other}");
    // The ticket of a record that is not a manager request is refused.
    let q = rig
        .user
        .err(
            "accord_ask_manager",
            json!({"ticket": obj, "wait_seconds": 0}),
        )
        .await;
    assert!(
        q.message.contains("manager_request") || q.message.contains("not a"),
        "{q}"
    );
    let q = rig
        .user
        .err(
            "accord_ask_manager",
            json!({"ticket": "mreq_nope", "wait_seconds": 0}),
        )
        .await;
    assert_eq!(q.code, "not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_asks_each_get_an_answer_and_none_is_lost() {
    let rig = Rig::new().await;
    rig.save_plan(SOLO_PLAN).await;
    rig.fe.set_control(&json!({"hang_kinds": ["implement"]}));
    let obj = rig.start("solo", "mgr-3").await;
    wait_runs(&rig, "implement", 1).await;
    let mut tasks = Vec::new();
    for i in 0..6 {
        let api = rig.d.api().await;
        let obj = obj.clone();
        tasks.push(tokio::spawn(async move {
            let q = format!("question number {i}");
            let r = api
                .ok(
                    "accord_ask_manager",
                    json!({"objective_id": obj, "question": q, "wait_seconds": 40}),
                )
                .await;
            (q, r)
        }));
    }
    let mut tickets = std::collections::BTreeSet::new();
    for t in tasks {
        let (q, r) = t.await.unwrap();
        assert_eq!(r["status"], "answered", "{q}: {r}");
        assert!(
            r["answer"].as_str().unwrap().contains(&q),
            "an answer addresses its own question ({q}): {r}"
        );
        assert!(
            tickets.insert(r["ticket"].as_str().unwrap().to_owned()),
            "tickets are distinct"
        );
    }
    let dv = app_board(&rig, &obj, "decisions").await;
    let reqs = manager_requests(&dv);
    assert_eq!(
        reqs.len(),
        6,
        "every ask is on the board exactly once: {dv}"
    );
    assert!(reqs.iter().all(|r| r["state"] == "answered"));
    // The final reply is visible before the worker exits. Wait only for
    // manager cleanup, since the implementer deliberately remains active.
    wait_until(Duration::from_secs(20), "manager workers to finish", || {
        let api = rig.user.clone();
        let obj = obj.clone();
        async move {
            api.activity(&obj).await["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|j| j["kind"] == "manage")
                .all(|j| j["state"] != "running" && j["state"] != "queued")
        }
    })
    .await;
    // One manage job at a time (a reply answers every request its job was created for).
    let act = rig.user.activity(&obj).await;
    let manage: Vec<&Value> = act["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "manage")
        .collect();
    assert!(!manage.is_empty() && manage.len() <= 6, "{}", manage.len());
    assert!(
        manage.iter().all(|j| j["state"] == "succeeded"),
        "{manage:?}"
    );
    let events = rig.user.all_events(&obj).await;
    accord_systest::check_no_duplicate_records(&events);
    assert_eq!(
        rig.fe.runs_of("implement").len(),
        1,
        "working agent untouched"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_errors_are_clear() {
    let rig = Rig::new().await;
    rig.save_plan(SOLO_PLAN).await;
    let mut app = rig.stdio().await;
    // unknown objective
    let o = app
        .call(
            "accord_ask_manager",
            json!({"objective_id": "obj_doesnotexist", "question": "hi", "wait_seconds": 0}),
        )
        .await;
    assert_eq!(o.code("unknown objective"), "not_found", "{}", o.body);
    let c = rig.cli(&["ask", "obj_doesnotexist", "hi"]).await;
    assert_eq!(c.code, 1);
    assert!(c.stderr.contains("not_found"), "{}", c.stderr);
    // no question, no ticket
    let o = app
        .call("accord_ask_manager", json!({"objective_id": "obj_x"}))
        .await;
    assert!(o.is_error);
    assert!(
        o.body["message"].as_str().unwrap().contains("question"),
        "{}",
        o.body
    );
    // blank question
    rig.fe.set_control(&json!({"hang_kinds": ["implement"]}));
    let obj = rig.start("solo", "mgr-4").await;
    let o = app
        .call(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "   ", "wait_seconds": 0}),
        )
        .await;
    assert!(o.is_error, "{}", o.body);
    // an objective that is a record of another kind
    let o = app
        .call(
            "accord_ask_manager",
            json!({"objective_id": "crit_nope", "question": "x", "wait_seconds": 0}),
        )
        .await;
    assert!(o.is_error, "{}", o.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_that_cannot_run_says_so_and_returns_the_status() {
    let rig = Rig::new().await;
    rig.fe.set_control(&json!({}));
    rig.save_plan(&plan_with_manager("mgr-off", "manager: {enabled: false}"))
        .await;
    rig.save_plan(&plan_with_manager("mgr-one", "manager: {max_turns: 1}"))
        .await;
    rig.save_plan(&plan_with_manager("mgr-agent", "manager: {agent: mgr}"))
        .await;

    // --- disabled
    rig.fe.set_control(&json!({"hang_kinds": ["implement"]}));
    let obj = rig.start("mgr-off", "mgr-off-1").await;
    let r = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "status?", "wait_seconds": 5}),
        )
        .await;
    assert_eq!(r["status"], "failed", "{r}");
    let a = r["answer"].as_str().unwrap();
    assert!(
        a.contains("cannot answer") && a.contains("manager") && a.contains("off"),
        "says why: {a}"
    );
    assert_eq!(
        r["board"]["objective_id"],
        json!(obj),
        "returns the board status: {r}"
    );
    assert!(r["board"]["state"].is_string() && r["board"]["phase"].is_string());
    assert!(a.contains("accord_questions"), "points at the inbox: {a}");
    let c = rig.cli(&["ask", &obj, "status?"]).await;
    assert_eq!(c.code, 0, "{}", c.stderr);
    assert_eq!(c.json()["status"], "failed");
    assert!(
        rig.fe.runs_of("manage").is_empty(),
        "no manager job for a disabled manager"
    );
    let act = rig.user.activity(&obj).await;
    assert!(
        act["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["kind"] != "manage")
    );

    // --- out of turns (max_turns: 1)
    let obj = rig.start("mgr-one", "mgr-one-1").await;
    let r1 = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "first", "wait_seconds": 20}),
        )
        .await;
    assert_eq!(r1["status"], "answered", "{r1}");
    let r2 = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "second", "wait_seconds": 20}),
        )
        .await;
    assert_eq!(r2["status"], "failed", "{r2}");
    let a = r2["answer"].as_str().unwrap();
    assert!(
        a.contains("max_turns") && a.contains('1'),
        "says it is out of turns: {a}"
    );
    assert!(r2["board"].is_object());
    assert_eq!(rig.fe.runs_of("manage").len(), 1);
    // an item for the user still reaches the user: the inbox works without a manager
    let qs = rig.questions(&obj).await;
    assert!(qs.is_empty() || qs.iter().all(|q| q["inbox"].is_object()));

    // --- the manager agent's provider is broken: its job fails, the ask says so
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_whose_worker_cannot_start_fails_the_ask_not_the_objective() {
    // The manager's agent runs on a provider whose binary does not exist
    // (the other agents use another provider).
    let sb = accord_systest::Sandbox::new();
    let home = sb.home();
    let fe = accord_systest::FakeEnv::install(&sb, &home);
    let mut cfg: Value =
        serde_json::from_slice(&std::fs::read(home.join("config.json")).unwrap()).unwrap();
    cfg["providers"]["claude"]["binary"] = json!("/nonexistent/accord-no-such-worker");
    std::fs::write(home.join("config.json"), serde_json::to_vec(&cfg).unwrap()).unwrap();
    let d = accord_systest::Daemon::start(&home, &[]).await;
    let user = d.api().await;
    let plan = SOLO_PLAN.replace("dev: {profile: claude}", "dev: {profile: codex}");
    user.ok("accord_save_plan", json!({"yaml": plan})).await;
    fe.set_control(&json!({"hang_kinds": ["implement"]}));
    let (obj, _) = user
        .start_objective(&sb.trusted_repo(&home).await, "mgr-broken", &["c"])
        .await;
    // (start_objective uses the default plan; switch to the broken-manager plan)
    user.ok(
        "accord_set_plan",
        json!({"objective_id": obj, "plan": "solo"}),
    )
    .await;
    let r = user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "status?", "wait_seconds": 40}),
        )
        .await;
    assert_eq!(r["status"], "failed", "{r}");
    assert!(
        r["answer"].as_str().unwrap().contains("cannot answer"),
        "{r}"
    );
    assert!(r["board"].is_object(), "{r}");
    // The objective itself is not failed by it.
    let (state, _, _) = user.objective_state(&obj).await;
    assert!(
        !matches!(state.as_str(), "failed" | "cancelled"),
        "state {state}"
    );
    // A widened manager that cannot run does not hold items back: the
    // agent's question reaches the user unedited and its answer reaches the agent.
    let widened = plan_with_manager(
        "mgr-wide",
        "manager: {can: [add_context, answer_from_record]}",
    )
    .replace("dev: {profile: claude}", "dev: {profile: codex}");
    user.ok("accord_save_plan", json!({"yaml": widened})).await;
    fe.set_control(&json!({"questions": {"implement": [
        {"title": "Tabs or spaces?", "context": "c", "recommendation": "spaces", "blocks": "result"}]}}));
    let (obj2, _) = user
        .start_objective(&sb.trusted_repo(&home).await, "mgr-broken-2", &["c"])
        .await;
    user.ok(
        "accord_set_plan",
        json!({"objective_id": obj2, "plan": "mgr-wide"}),
    )
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    let q = loop {
        let qs = user
            .ok("accord_questions", json!({"objective_id": obj2}))
            .await["questions"]
            .as_array()
            .unwrap()
            .clone();
        if let Some(q) = qs.into_iter().find(|q| q["title"] == "Tabs or spaces?") {
            break q;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the question never reached the inbox"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // Give the failing manager time to try and fail; the item is unchanged.
    let _ = user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj2, "question": "status?", "wait_seconds": 40}),
        )
        .await;
    let qs = user
        .ok("accord_questions", json!({"objective_id": obj2}))
        .await["questions"]
        .as_array()
        .unwrap()
        .clone();
    let q2 = qs
        .iter()
        .find(|x| x["id"] == q["id"])
        .expect("still in the inbox");
    assert!(q2["inbox"]["manager_summary"].is_null(), "{q2}");
    assert_eq!(q2["state"], "open");
    user.ok(
        "accord_answer_question",
        json!({"question_id": q["id"], "text": "spaces", "request_id": "mgr-broken-ans"}),
    )
    .await;
    let _ = d;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_after_the_objective_ended_fails_at_once_with_the_status() {
    let rig = Rig::new().await;
    rig.save_plan(&SOLO_PLAN.replace("acceptance: user", "acceptance: none"))
        .await;
    let obj = rig.start("solo", "mgr-done").await;
    rig.user.wait_completed(&obj, Duration::from_secs(40)).await;
    let t0 = std::time::Instant::now();
    let r = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "anything?", "wait_seconds": 30}),
        )
        .await;
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "fails at once, does not wait: {:?}",
        t0.elapsed()
    );
    assert_eq!(r["status"], "failed");
    assert!(r["answer"].as_str().unwrap().contains("completed"), "{r}");
    assert_eq!(r["board"]["state"], "completed");
    // Paused objectives: same.
    rig.fe.set_control(&json!({"hang_kinds": ["implement"]}));
    let obj2 = rig.start("solo", "mgr-paused").await;
    rig.user
        .ok(
            "accord_control",
            json!({"objective_id": obj2, "action": "pause"}),
        )
        .await;
    let r = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj2, "question": "anything?", "wait_seconds": 30}),
        )
        .await;
    assert_eq!(r["status"], "failed", "{r}");
    assert!(r["answer"].as_str().unwrap().contains("paused"), "{r}");
}
