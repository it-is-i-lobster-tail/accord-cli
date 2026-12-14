//! Area A (communication): the user's inbox. A plan that raises every kind
//! of item (design rounds `ask_human`, phase approval, agent questions that
//! block the result or nothing, an interface request, a review `ask_human`,
//! final acceptance) is driven by an app that has only the tools: it must be
//! able to read each item, act on it and see the answer reach the agent.

mod common;
mod comms;

use std::time::Duration;

use comms::*;
use serde_json::{Value, json};

use common::App;

fn scripted_control() -> Value {
    json!({
        "data": {"design": {"risk": "low"}},
        "verdicts": {"challenge": "challenge", "review": "challenge"},
        "questions": {"implement": [
            {"title": "Which flavour?", "context": "The repository could go either way.",
             "recommendation": "v: safest",
             "options": [
                {"key": "v", "label": "Vanilla", "consequences": "boring but safe"},
                {"key": "c", "label": "Chocolate", "consequences": "tastier"}]},
            {"title": "Naming convention for the new file?", "context": "Only cosmetic.",
             "recommendation": "any", "blocks": "nothing"}
        ]},
        "interface_requests": {"implement": [{
            "kind": "field", "from_phase": "design", "name": "owner",
            "field": {"type": "str", "description": "team that owns the change"},
            "why": "the commit message names the owner", "without_it": "leave it out"
        }]},
    })
}

/// The whole journey through one app (stdio bridge or HTTP).
async fn journey(rig: &Rig, mut app: App, retry: bool) {
    let t = app.name();
    let mut not_replayed: Vec<String> = Vec::new();
    rig.fe.set_control(&scripted_control());
    rig.save_plan(JOURNEY_PLAN).await;
    let obj = rig.start("journey", &format!("inbox-{t}")).await;

    // 1. design: the checker rejects round 1, the check runs out of rounds.
    let q = app_wait_question(&mut app, &obj, "design rounds ask_human", |q| {
        q["escalation"] == "design_rounds"
    })
    .await;
    assert_eq!(q["inbox"]["blocks"], "phase", "[{t}] {q}");
    let keys: Vec<&str> = q["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        ["continue", "accept", "stop"],
        "[{t}] design_rounds options"
    );
    let r = ans(
        &mut app,
        &mut not_replayed,
        retry,
        "design_rounds accept",
        q["id"].as_str().unwrap(),
        &format!("{t}-a1"),
        json!({"option_key": "accept"}),
    )
    .await;
    r.ok("accept the design");

    // 2. human.approve: always.
    let q = app_wait_question(&mut app, &obj, "phase approval", |q| {
        q["escalation"] == "phase_approval"
    })
    .await;
    assert_eq!(q["inbox"]["blocks"], "phase", "[{t}] {q}");
    assert!(
        q["context"].as_str().unwrap().contains("design"),
        "[{t}] approval names the phase: {q}"
    );
    ans(
        &mut app,
        &mut not_replayed,
        retry,
        "phase_approval approve",
        q["id"].as_str().unwrap(),
        &format!("{t}-a2"),
        json!({"option_key": "approve"}),
    )
    .await
    .ok("approve");

    // 3. the implementer's three requests are in the inbox together.
    let mut items = Vec::new();
    for _ in 0..200 {
        items = app_questions(&mut app, &obj).await;
        if items.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        items.len(),
        3,
        "[{t}] three items at once: {}",
        Value::Array(items.clone())
    );
    let order: Vec<(String, i64)> = items
        .iter()
        .map(|q| {
            (
                q["inbox"]["blocks"].as_str().unwrap().to_owned(),
                q["inbox"]["order"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        order,
        [
            ("result".to_owned(), 1),
            ("result".to_owned(), 2),
            ("nothing".to_owned(), 3)
        ],
        "[{t}] result-blocking items first, `order` counts from 1: {order:?}"
    );
    let flavour = &items[0];
    let iface = &items[1];
    let cosmetic = &items[2];
    assert_eq!(flavour["title"], "Which flavour?");
    assert_eq!(cosmetic["title"], "Naming convention for the new file?");
    // Enough to act without other context.
    for q in &items {
        assert!(q["id"].as_str().unwrap().starts_with("q_"), "[{t}] {q}");
        assert_eq!(q["objective_id"], json!(obj));
        assert!(!q["title"].as_str().unwrap_or_default().is_empty());
        assert!(
            !q["context"].as_str().unwrap_or_default().is_empty(),
            "[{t}] context: {q}"
        );
        assert!(
            q["source"]
                .as_str()
                .unwrap_or_default()
                .starts_with("implementer"),
            "[{t}] who asked: {q}"
        );
        assert_eq!(
            q["inbox"]["original"]["title"], q["title"],
            "[{t}] original request attached"
        );
        assert_eq!(q["inbox"]["original"]["context"], q["context"]);
        assert_eq!(q["inbox"]["merged"], json!([]));
        assert!(
            q["inbox"]["manager_summary"].is_null(),
            "[{t}] thin manager adds nothing: {q}"
        );
    }
    // Across objectives each item says which objective it is about.
    let all = app.call("accord_questions", json!({})).await;
    let all = all.ok("accord_questions without objective")["questions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(all.len(), 3);
    assert!(
        all.iter().all(|q| q["objective_title"]
            .as_str()
            .is_some_and(|x| x.starts_with("Objective inbox-"))),
        "[{t}] {all:?}"
    );
    assert_eq!(flavour["ticket"]["blocks"], "result");
    assert_eq!(cosmetic["ticket"]["blocks"], "nothing");
    let fk: Vec<(&str, &str)> = flavour["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["key"].as_str().unwrap(), o["label"].as_str().unwrap()))
        .collect();
    assert_eq!(fk, [("v", "Vanilla"), ("c", "Chocolate")]);
    assert_eq!(flavour["options"][0]["consequences"], "boring but safe");
    assert_eq!(flavour["recommendation"], "v: safest");
    assert_eq!(
        cosmetic["options"],
        json!([]),
        "[{t}] a free-text question has no options"
    );
    // The interface request: options and the YAML diff.
    assert_eq!(iface["escalation"], "interface_request");
    let ik: Vec<&str> = iface["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap())
        .collect();
    assert_eq!(ik, ["add", "add_and_save", "answer", "decline"], "[{t}]");
    let diff = iface["interface"]["diff"].as_str().unwrap();
    assert!(
        diff.contains("+      owner: {type: str"),
        "[{t}] diff shows the new output: {diff}"
    );
    assert!(
        iface["context"].as_str().unwrap().contains(diff),
        "[{t}] the diff is also in the context text an app shows"
    );
    assert_eq!(
        iface["interface"]["request"]["name"], "owner",
        "[{t}] {iface}"
    );
    assert_eq!(iface["interface"]["asker_phase"], "implement");
    assert_eq!(iface["interface"]["supplier_finished"], true);
    assert_eq!(
        iface["inbox"]["original"]["interface"]["diff"],
        iface["interface"]["diff"]
    );

    // 4. answering: wrong things are refused with a message that helps.
    let iid = iface["id"].as_str().unwrap().to_owned();
    let fid = flavour["id"].as_str().unwrap().to_owned();
    let cid = cosmetic["id"].as_str().unwrap().to_owned();
    let bad = answer(
        &mut app,
        &fid,
        &format!("{t}-b1"),
        json!({"option_key": "strawberry"}),
    )
    .await;
    let msg = bad.body["message"].as_str().unwrap_or_default().to_owned();
    let c = bad.code("unknown option");
    assert!(
        c == "invalid" || c == "invalid_arguments",
        "[{t}] {}",
        bad.body
    );
    assert!(
        msg.contains("strawberry") || msg.contains("v") && msg.contains("c"),
        "[{t}] message names the option or the valid keys: {msg}"
    );
    // typed value of the wrong type
    let bad = answer(
        &mut app,
        &iid,
        &format!("{t}-b2"),
        json!({"option_key": "answer", "value": 7}),
    )
    .await;
    let code = bad.code("a number for a str field");
    let msg = bad.body.to_string();
    assert!(
        code == "invalid" || code == "validation",
        "[{t}] code {code}"
    );
    assert!(
        msg.contains("owner") || msg.contains("str") || msg.contains("string"),
        "[{t}] message says what was expected: {msg}"
    );
    // none of that changed anything
    assert_eq!(
        app_questions(&mut app, &obj).await.len(),
        3,
        "[{t}] refused answers leave the inbox alone"
    );

    // free text for a free-text question; idempotent retry
    let r1 = answer(
        &mut app,
        &cid,
        &format!("{t}-c1"),
        json!({"text": "snake_case please"}),
    )
    .await;
    let r1 = r1.ok("answer free text").clone();
    let r2 = answer(
        &mut app,
        &cid,
        &format!("{t}-c1"),
        json!({"text": "snake_case please"}),
    )
    .await;
    let r2 = r2.ok("same request id again").clone();
    assert_eq!(
        r1["receipt"]["first_seq"], r2["receipt"]["first_seq"],
        "[{t}] replay returns the same receipt: {r1} vs {r2}"
    );
    assert_eq!(r2["receipt"]["replayed"], true, "[{t}] {r2}");
    // the same request id with different content is refused
    let o = answer(
        &mut app,
        &cid,
        &format!("{t}-c1"),
        json!({"text": "camelCase"}),
    )
    .await;
    assert_eq!(
        o.code("reused request id"),
        "request_id_reuse",
        "[{t}] {}",
        o.body
    );
    // an already answered question: a new request is refused, not applied twice
    let o = answer(&mut app, &cid, &format!("{t}-c2"), json!({"text": "again"})).await;
    let _code = o.code("answering an answered question");
    assert!(
        o.body["message"].as_str().unwrap_or_default().len() > 10,
        "[{t}] {}",
        o.body
    );

    // the result-blocking choice and the typed value
    ans(
        &mut app,
        &mut not_replayed,
        retry,
        "agent question option",
        &fid,
        &format!("{t}-d1"),
        json!({"option_key": "v", "text": "keep it plain"}),
    )
    .await
    .ok("flavour");
    ans(
        &mut app,
        &mut not_replayed,
        retry,
        "interface_request answer",
        &iid,
        &format!("{t}-d2"),
        json!({"option_key": "answer", "value": "team-blue"}),
    )
    .await
    .ok("owner value");

    // 5. the parked implementer resumes with all three answers.
    wait_for_runs(rig, "implement", 2).await;
    let runs = rig.runs_of("implement");
    let last = runs.last().unwrap();
    assert_eq!(
        last["resume"], true,
        "[{t}] the parked job resumes in its session: {last}"
    );
    assert_eq!(runs[0]["session"], last["session"]);
    let tickets = last["tickets"].as_array().unwrap();
    assert_eq!(
        tickets.len(),
        3,
        "[{t}] check-in lists the three tickets: {last}"
    );
    let by_title = |needle: &str| {
        tickets
            .iter()
            .find(|x| x.to_string().contains(needle))
            .unwrap_or_else(|| panic!("[{t}] ticket {needle} in {last}"))
    };
    assert!(
        by_title("snake_case please")
            .to_string()
            .contains("answered"),
        "[{t}] {}",
        by_title("snake_case please")
    );
    assert!(
        by_title("keep it plain").to_string().contains("\"v\""),
        "[{t}] option key reaches the agent: {}",
        by_title("keep it plain")
    );
    assert!(
        by_title("team-blue").to_string().contains("answered"),
        "[{t}] typed value reaches the agent: {}",
        by_title("team-blue")
    );
    assert_eq!(
        last["inputs"]["design"]["owner"], "team-blue",
        "[{t}] the answer is an input of the asking phase: {}",
        last["inputs"]
    );

    // 6. review rounds exhausted: ask_human, then acceptance.
    let q = app_wait_question(&mut app, &obj, "review ask_human", |q| {
        q["escalation"] == "review_cycles"
    })
    .await;
    assert_eq!(q["inbox"]["blocks"], "phase");
    ans(
        &mut app,
        &mut not_replayed,
        retry,
        "review_cycles accept",
        q["id"].as_str().unwrap(),
        &format!("{t}-e1"),
        json!({"option_key": "accept"}),
    )
    .await
    .ok("accept review");
    let q = app_wait_question(&mut app, &obj, "acceptance", |q| {
        q["escalation"] == "acceptance"
    })
    .await;
    let keys: Vec<&str> = q["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["accept", "reject"], "[{t}]");
    assert_eq!(q["inbox"]["blocks"], "objective", "[{t}] {q}");
    ans(
        &mut app,
        &mut not_replayed,
        retry,
        "acceptance accept",
        q["id"].as_str().unwrap(),
        &format!("{t}-f1"),
        json!({"option_key": "accept"}),
    )
    .await
    .ok("accept");
    rig.user.wait_completed(&obj, Duration::from_secs(60)).await;
    assert!(
        app_questions(&mut app, &obj).await.is_empty(),
        "[{t}] nothing left in the inbox"
    );
    assert!(
        not_replayed.is_empty(),
        "[{t}] retrying an applied answer with the same request id must replay it: {not_replayed:#?}"
    );
}

/// Answers, and (when `retry`) repeats the identical call: the retry of an
/// applied answer must come back as the stored receipt (`replayed`).
#[allow(clippy::too_many_arguments)]
async fn ans(
    app: &mut App,
    bad: &mut Vec<String>,
    retry: bool,
    kind: &str,
    qid: &str,
    rid: &str,
    extra: Value,
) -> common::Out {
    let o = answer(app, qid, rid, extra.clone()).await;
    if retry && !o.is_error {
        let o2 = answer(app, qid, rid, extra).await;
        if o2.is_error || o2.body["receipt"]["replayed"] != true {
            bad.push(format!("{kind}: second identical call -> {}", o2.body));
        }
    }
    o
}

async fn wait_for_runs(rig: &Rig, kind: &str, n: usize) {
    for _ in 0..800 {
        if rig.runs_of(kind).len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("fewer than {n} runs of {kind}: {:?}", rig.runs_of(kind));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbox_journey_over_stdio() {
    let rig = Rig::new().await;
    let app = rig.stdio().await;
    journey(&rig, app, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbox_journey_over_http() {
    let rig = Rig::new().await;
    let app = App::Http(rig.d.api().await);
    journey(&rig, app, false).await;
}

/// The same journey, repeating every successful answer with its request id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_kind_of_answer_replays_on_retry() {
    let rig = Rig::new().await;
    let app = App::Http(rig.d.api().await);
    journey(&rig, app, true).await;
}

// ---------------------------------------------------------------- interface requests

async fn wait_run_with_inputs(rig: &Rig, min_runs: usize) -> Value {
    wait_for_runs(rig, "implement", min_runs).await;
    rig.runs_of("implement").last().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interface_request_each_answer_does_what_it_says() {
    let rig = Rig::new().await;
    let mut app = rig.stdio().await;
    rig.save_plan(IFACE_PLAN).await;
    let ctl = |name: &str, field: Value, data: Value| {
        rig.fe.set_control(&iface_control(name, field, data))
    };
    let ask_q = |q: &Value| q["escalation"] == "interface_request";
    let mut not_replayed: Vec<String> = Vec::new();

    // --- add: this objective only; the supplier publishes just the field.
    ctl("owner", json!({"type": "str"}), json!({"risk": "low"}));
    let before = config_commits(&rig.home());
    let plan_before = app
        .call("accord_get_plan", json!({"name": "iface"}))
        .await
        .ok("get plan")
        .clone();
    let o1 = rig.start("iface", "if-add").await;
    let q = app_wait_question(&mut app, &o1, "interface request", ask_q).await;
    ans(
        &mut app,
        &mut not_replayed,
        false,
        "add",
        q["id"].as_str().unwrap(),
        "if-add-a",
        json!({"option_key": "add"}),
    )
    .await
    .ok("add");
    let run = wait_run_with_inputs(&rig, 2).await;
    assert_eq!(run["resume"], true);
    assert_eq!(
        run["inputs"]["design"]["owner"], "team-blue",
        "supplied by the design author's supply job: {run}"
    );
    assert!(
        !rig.runs_of("supply").is_empty(),
        "a supply job ran (the supplier had finished)"
    );
    assert_eq!(
        config_commits(&rig.home()),
        before,
        "`add` leaves the plan file alone"
    );
    let plan_now = app
        .call("accord_get_plan", json!({"name": "iface"}))
        .await
        .ok("get plan")
        .clone();
    assert_eq!(plan_before["yaml"], plan_now["yaml"]);
    rig.user.wait_completed(&o1, Duration::from_secs(40)).await;
    let board = app
        .call(
            "accord_board",
            json!({"objective_id": o1, "view": "overview"}),
        )
        .await;
    let board = board.ok("overview").to_string();
    assert!(
        board.contains("team-blue"),
        "overview publishes the supplied value: {board}"
    );

    // --- add_and_save: the plan file changes, one commit naming the objective.
    rig.rearm(&["interface-implement"]);
    rig.fe.clear_hung("implement");
    ctl("owner2", json!({"type": "str"}), json!({"risk": "low"}));
    let before = config_commits(&rig.home());
    let o2 = rig.start("iface", "if-save").await;
    let q = app_wait_question(&mut app, &o2, "interface request", ask_q).await;
    ans(
        &mut app,
        &mut not_replayed,
        false,
        "add_and_save",
        q["id"].as_str().unwrap(),
        "if-save-a",
        json!({"option_key": "add_and_save"}),
    )
    .await
    .ok("add_and_save");
    rig.user.wait_completed(&o2, Duration::from_secs(40)).await;
    assert_eq!(
        config_commits(&rig.home()),
        before + 1,
        "exactly one commit"
    );
    let plan = app
        .call("accord_get_plan", json!({"name": "iface"}))
        .await
        .ok("get plan")
        .clone();
    assert!(plan["yaml"].as_str().unwrap().contains("owner2"), "{plan}");
    let hist = app
        .call("accord_config_history", json!({"file": "plans/iface.yaml"}))
        .await
        .ok("history")
        .to_string();
    assert!(
        hist.contains(&o2) || hist.contains("implement"),
        "commit message names the objective or the asking phase: {hist}"
    );
    common::fsck(&rig.home());
    assert_eq!(common::status(&rig.home()), "", "config work tree is clean");

    // --- answer with a typed value: int; text is parsed as JSON; wrong type refused.
    rig.rearm(&["interface-implement"]);
    ctl(
        "attempts",
        json!({"type": "int", "min": 1, "max": 9}),
        json!({"risk": "low", "owner2": "x"}),
    );
    let before = config_commits(&rig.home());
    let o3 = rig.start("iface", "if-answer").await;
    let q = app_wait_question(&mut app, &o3, "interface request", ask_q).await;
    let qid = q["id"].as_str().unwrap().to_owned();
    for (i, args) in [
        json!({"option_key": "answer", "value": "three"}),
        json!({"option_key": "answer", "value": 42}),
        json!({"option_key": "answer", "text": "not json"}),
        json!({"option_key": "answer", "value": 3.5}),
        json!({"option_key": "answer"}),
    ]
    .into_iter()
    .enumerate()
    {
        let o = answer(&mut app, &qid, &format!("if-ans-bad{i}"), args.clone()).await;
        assert!(o.is_error, "{args} must be refused: {}", o.body);
        assert!(
            o.body.to_string().contains("attempts")
                || o.body.to_string().contains("int")
                || o.body.to_string().contains("value"),
            "useful message for {args}: {}",
            o.body
        );
    }
    assert_eq!(
        app_questions(&mut app, &o3).await.len(),
        1,
        "still open after refusals"
    );
    ans(
        &mut app,
        &mut not_replayed,
        false,
        "answer (text)",
        &qid,
        "if-ans-ok",
        json!({"option_key": "answer", "text": "4"}),
    )
    .await
    .ok("text parsed as JSON");
    rig.user.wait_completed(&o3, Duration::from_secs(40)).await;
    let run = rig
        .runs_of("implement")
        .into_iter()
        .rev()
        .find(|r| r["inputs"]["design"]["attempts"].is_number())
        .expect("an implement run saw the value");
    assert_eq!(run["inputs"]["design"]["attempts"], 4, "{run}");
    assert_eq!(
        config_commits(&rig.home()),
        before,
        "answer directly leaves the plan alone"
    );

    // --- decline with text.
    rig.rearm(&["interface-implement"]);
    ctl(
        "owner3",
        json!({"type": "str"}),
        json!({"risk": "low", "owner2": "x"}),
    );
    let o4 = rig.start("iface", "if-decline").await;
    let q = app_wait_question(&mut app, &o4, "interface request", ask_q).await;
    ans(
        &mut app,
        &mut not_replayed,
        false,
        "decline",
        q["id"].as_str().unwrap(),
        "if-dec",
        json!({"option_key": "decline", "text": "we do not track owners"}),
    )
    .await
    .ok("decline");
    rig.user.wait_completed(&o4, Duration::from_secs(40)).await;
    let run = rig.runs_of("implement").into_iter().last().unwrap();
    let ir = run["interface_requests"].to_string();
    assert!(
        ir.contains("declined") && ir.contains("we do not track owners"),
        "the agent sees the refusal and the reason: {ir}"
    );
    assert!(run["inputs"]["design"].get("owner3").is_none());
}

// ---------------------------------------------------------------- events

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_announce_new_items_and_answers() {
    let rig = Rig::new().await;
    rig.save_plan(SOLO_PLAN).await;
    rig.fe.set_control(&json!({
        "delay_ms": 1500,
        "questions": {"implement": [
            {"title": "Block the result?", "context": "c", "recommendation": "r", "blocks": "result"},
            {"title": "Only nice to know", "context": "c", "recommendation": "r", "blocks": "nothing"},
        ]},
    }));
    let obj = rig.start("solo", "ev-1").await;
    // An app's cursor: everything up to now is known.
    let page = rig
        .user
        .ok(
            "accord_events",
            json!({"consumer": "app", "objective_id": obj, "after": 0, "limit": 500}),
        )
        .await;
    let mut cursor = page["next_seq"].as_i64().unwrap_or(0).max(
        page["events"]
            .as_array()
            .and_then(|e| e.last())
            .and_then(|e| e["seq"].as_i64())
            .unwrap_or(0),
    );
    assert!(
        rig.questions(&obj).await.is_empty(),
        "nothing asked yet (the worker is delayed)"
    );
    let t0 = std::time::Instant::now();
    let page = rig.user.ok("accord_events", json!({"consumer": "app", "objective_id": obj, "after": cursor, "wait_seconds": 30, "limit": 500})).await;
    assert!(
        t0.elapsed() < Duration::from_secs(25),
        "long poll returned on the event, not the timeout: {:?}",
        t0.elapsed()
    );
    let evs = page["events"].as_array().unwrap();
    assert!(!evs.is_empty());
    let mut seen_q: Vec<String> = Vec::new();
    let mut after_poll = evs.clone();
    // Keep reading until both items were announced.
    for _ in 0..100 {
        for e in &after_poll {
            cursor = cursor.max(e["seq"].as_i64().unwrap());
            if e["type"] == "record.created"
                && e["record_id"].as_str().is_some_and(|i| i.starts_with("q_"))
            {
                seen_q.push(e["record_id"].as_str().unwrap().to_owned());
            }
        }
        if seen_q.len() >= 2 {
            break;
        }
        let p = rig.user.ok("accord_events", json!({"consumer": "app", "objective_id": obj, "after": cursor, "wait_seconds": 5, "limit": 500})).await;
        after_poll = p["events"].as_array().cloned().unwrap_or_default();
    }
    let qs = rig.questions(&obj).await;
    let mut want: Vec<String> = qs
        .iter()
        .map(|q| q["id"].as_str().unwrap().to_owned())
        .collect();
    want.sort();
    seen_q.sort();
    assert_eq!(
        seen_q, want,
        "every new inbox item is announced by a record.created event of its q_ record"
    );
    // The event carries enough to tell what it is without another call.
    let created = rig
        .user
        .all_events(&obj)
        .await
        .into_iter()
        .find(|e| e["type"] == "record.created" && e["record_id"] == json!(want[0]))
        .unwrap();
    assert_eq!(created["payload"]["kind"], "question", "{created}");
    assert_eq!(created["payload"]["state"], "open", "{created}");
    // An answer is announced too: record.updated of the question, state answered.
    let first = qs
        .iter()
        .find(|q| q["inbox"]["blocks"] == "result")
        .unwrap();
    answer_with(
        &rig,
        first["id"].as_str().unwrap(),
        "ev-a1",
        json!({"text": "yes"}),
    )
    .await;
    let mut announced = false;
    for _ in 0..40 {
        let p = rig.user.ok("accord_events", json!({"consumer": "app", "objective_id": obj, "after": cursor, "wait_seconds": 3, "limit": 500})).await;
        for e in p["events"].as_array().cloned().unwrap_or_default() {
            cursor = cursor.max(e["seq"].as_i64().unwrap());
            if e["type"] == "record.updated" && e["record_id"] == first["id"] {
                assert_eq!(e["payload"]["state"], "answered", "{e}");
                announced = true;
            }
        }
        if announced {
            break;
        }
    }
    assert!(announced, "the answer is announced");
    // Acking moves the consumer's cursor; the next default read starts after it.
    rig.user
        .ok(
            "accord_ack",
            json!({"consumer": "app", "objective_id": obj, "seq": cursor}),
        )
        .await;
    let p = rig
        .user
        .ok(
            "accord_events",
            json!({"consumer": "app", "objective_id": obj}),
        )
        .await;
    assert!(
        p["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["seq"].as_i64().unwrap() > cursor),
        "{p}"
    );
}

async fn answer_with(rig: &Rig, qid: &str, rid: &str, extra: Value) -> Value {
    let mut a = extra;
    a["question_id"] = json!(qid);
    a["request_id"] = json!(rid);
    rig.user.ok("accord_answer_question", a).await
}

// ---------------------------------------------------------------- ordering across objectives

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbox_across_objectives_puts_result_blocking_items_first() {
    // README: "Everything waiting on you is in `accord_questions` (the manager's
    // inbox), result-blocking items first." Objectives A (items that block
    // nothing) and B (items that block the result), several of each so that no
    // ordering by objective id can look right by luck.
    let rig = Rig::new().await;
    rig.save_plan(SOLO_PLAN).await;
    rig.fe.set_control(&json!({"questions": {"implement": [
        {"title": "FYI", "context": "c", "recommendation": "r", "blocks": "nothing"}]}}));
    let mut a = Vec::new();
    for i in 0..3 {
        a.push(rig.start("solo", &format!("ord-a{i}")).await);
    }
    for o in &a {
        rig.wait_question(o, "the FYI question", |q| q["title"] == "FYI")
            .await;
    }
    rig.fe.set_control(&json!({"questions": {"implement": [
        {"title": "Needed", "context": "c", "recommendation": "r", "blocks": "result"}]}}));
    let mut b = Vec::new();
    for i in 0..3 {
        b.push(rig.start("solo", &format!("ord-b{i}")).await);
    }
    for o in &b {
        rig.wait_question(o, "a result-blocking question", |q| q["title"] == "Needed")
            .await;
    }
    let all = rig.user.ok("accord_questions", json!({})).await["questions"]
        .as_array()
        .unwrap()
        .clone();
    let rank = |b: &str| match b {
        "result" => 0,
        "objective" => 1,
        "phase" => 2,
        "part" => 3,
        _ => 4,
    };
    let ranks: Vec<(usize, String)> = all
        .iter()
        .map(|q| {
            (
                rank(q["inbox"]["blocks"].as_str().unwrap()),
                q["title"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    // A `blocks: nothing` question holds no completion step, so objectives A
    // also ask for acceptance (blocks: objective) meanwhile.
    let asked = ranks
        .iter()
        .filter(|(_, t)| t == "FYI" || t == "Needed")
        .count();
    assert_eq!(asked, 6, "{ranks:?}");
    let sorted = ranks.windows(2).all(|w| w[0].0 <= w[1].0);
    assert!(
        sorted,
        "result-blocking items must come first across objectives too: {ranks:?}"
    );
}

// ---------------------------------------------------------------- the CLI as the user

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_lists_and_answers_every_kind() {
    let rig = Rig::new().await;
    rig.save_plan(IFACE_PLAN).await;
    let mut ctl = iface_control(
        "attempts",
        json!({"type": "int", "min": 1}),
        json!({"risk": "low"}),
    );
    ctl["questions"] = json!({"implement": [
        {"title": "Which flavour?", "context": "c1", "recommendation": "v", "options": [{"key": "v", "label": "Vanilla"}, {"key": "c", "label": "Chocolate"}]},
        {"title": "Free text please", "context": "c2", "recommendation": "-", "blocks": "nothing"},
    ]});
    rig.fe.set_control(&ctl);
    let obj = rig.start("iface", "cli-1").await;
    rig.wait_question(&obj, "three items", |q| q["title"] == "Free text please")
        .await;
    rig.wait_question(&obj, "interface request", |q| {
        q["escalation"] == "interface_request"
    })
    .await;
    let j = rig.cli(&["questions", &obj]).await;
    assert_eq!(j.code, 0, "{}", j.stderr);
    let list = j.json();
    let list = list
        .as_array()
        .expect("`accord questions` prints a JSON array");
    assert_eq!(list.len(), 3);
    let titles: Vec<&str> = list.iter().map(|q| q["title"].as_str().unwrap()).collect();
    assert_eq!(
        titles[2], "Free text please",
        "nothing-blocking last: {titles:?}"
    );
    // The table form shows what an app would: title, context, option keys, the diff.
    let p = rig.cli(&["--pretty", "questions", &obj]).await;
    assert_eq!(p.code, 0, "{}", p.stderr);
    for needle in [
        "Which flavour?",
        "- v: Vanilla",
        "- c: Chocolate",
        "recommended: v",
        "+      attempts:",
        "- answer:",
        "- decline:",
        "Free text please",
    ] {
        assert!(
            p.stdout.contains(needle),
            "pretty output lacks {needle:?}:\n{}",
            p.stdout
        );
    }
    let qid = |t: &str| {
        list.iter().find(|q| q["title"] == t).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // unknown option / unknown question: exit 1 and a message
    let bad = rig
        .cli(&["answer", &qid("Which flavour?"), "--option", "strawberry"])
        .await;
    assert_eq!(bad.code, 1);
    assert!(
        bad.stderr.contains("strawberry") && bad.stderr.contains("v, c"),
        "{}",
        bad.stderr
    );
    let bad = rig.cli(&["answer", "q_nope", "--option", "v"]).await;
    assert_eq!(bad.code, 1);
    assert!(bad.stderr.contains("not_found"), "{}", bad.stderr);
    // typed value: --text is parsed as JSON for non-string types
    let iq = list
        .iter()
        .find(|q| q["escalation"] == "interface_request")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let bad = rig
        .cli(&["answer", &iq, "--option", "answer", "--text", "\"three\""])
        .await;
    assert_eq!(bad.code, 1, "{}", bad.stdout);
    assert!(
        bad.stderr.contains("attempts") || bad.stderr.contains("int"),
        "{}",
        bad.stderr
    );
    let r = rig
        .cli(&[
            "answer",
            &iq,
            "--option",
            "answer",
            "--text",
            "2",
            "--request-id",
            "cli-iq",
        ])
        .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.json()["request_id"], "cli-iq");
    // an answered question answered again with a new request id
    let again = rig
        .cli(&["answer", &iq, "--option", "answer", "--text", "3"])
        .await;
    assert_eq!(again.code, 1);
    // generated request id is printed when absent
    let r = rig
        .cli(&[
            "answer",
            &qid("Free text please"),
            "--text",
            "go with snake_case",
        ])
        .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.json()["request_id"].as_str().unwrap().starts_with("req_"));
    let r = rig
        .cli(&["answer", &qid("Which flavour?"), "--option", "c"])
        .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    rig.user.wait_completed(&obj, Duration::from_secs(40)).await;
    let run = rig.runs_of("implement").into_iter().last().unwrap();
    assert_eq!(
        run["inputs"]["design"]["attempts"], 2,
        "typed answer through --text: {run}"
    );
    let t = run["tickets"].to_string();
    assert!(
        t.contains("go with snake_case") && t.contains("\"c\""),
        "answers reached the agent: {t}"
    );
    let left = rig.cli(&["questions", &obj]).await;
    assert_eq!(left.json(), json!([]));
    let all = rig.cli(&["questions", &obj, "--all"]).await.json();
    assert_eq!(
        all.as_array().unwrap().len(),
        3,
        "--all includes answered ones: {all}"
    );
}

/// Minimal: an interface answer retried with the same request id (a lost
/// response) must replay, like every other answer. ARCHITECTURE.md "User-tool
/// conveniences": retrying an applied edit re-pins and replays; the CLI says
/// "reuse it only to retry the identical call".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interface_answer_retry_with_the_same_request_id_replays() {
    let rig = Rig::new().await;
    rig.save_plan(IFACE_PLAN).await;
    rig.fe.set_control(&iface_control(
        "owner",
        json!({"type": "str"}),
        json!({"risk": "low"}),
    ));
    let obj = rig.start("iface", "if-retry").await;
    let q = rig
        .wait_question(&obj, "interface request", |q| {
            q["escalation"] == "interface_request"
        })
        .await;
    let args = json!({"question_id": q["id"], "option_key": "decline", "request_id": "retry-1"});
    let first = rig.user.ok("accord_answer_question", args.clone()).await;
    let second = rig.user.call("accord_answer_question", args).await;
    match second {
        Ok(v) => assert_eq!(
            v["receipt"]["first_seq"], first["receipt"]["first_seq"],
            "{v}"
        ),
        Err(e) => panic!(
            "retry of an applied answer: {} {} (first call: {first})",
            e.code, e.message
        ),
    }
}
