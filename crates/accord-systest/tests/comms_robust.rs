//! Area D (communication): robustness. Hostile or malformed `data` through the
//! worker endpoint, and restarts (graceful and kill -9) with items in the
//! inbox, a parked job, a running consultation and a pending manager reply.

mod common;
mod comms;

use std::time::Duration;

use accord_systest::{
    Api, check_no_duplicate_records, http, kill_process, process_alive, wait_until,
};
use comms::*;
use serde_json::{Value, json};

// ---------------------------------------------------------------- hostile data

const TYPED_PLAN: &str = "version: 1
name: typed
description: Typed outputs of every common kind.
use_when: system tests of data validation
acceptance: none
agents:
  arch: {profile: claude}
  dev: {profile: claude}
phases:
  - id: design
    kind: design
    agent: arch
    outputs:
      risk: {type: enum, values: [low, high]}
      note: {type: str, max_len: 20, required: false}
      score: {type: float, required: false}
      count: {type: int, min: 0, max: 100, required: false}
      tags: {type: list, of: str, max_items: 3, required: false}
      meta: {type: object, fields: {a: {type: int}}, required: false}
  - id: implement
    kind: implement
    agent: dev
";

fn design_args(data: Value) -> Value {
    json!({
        "sections": [{"key": "overview", "title": "Overview", "body": "Do the thing."}],
        "rationale": "Meets every criterion.",
        "data": data,
    })
}

fn raw_call(tool: &str, arguments_json: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"{tool}\",\"arguments\":{arguments_json}}}}}"
    )
}

/// Sends a raw JSON-RPC body with the worker's bearer; returns status and body.
async fn post_raw(addr: &str, token: &str, body: &str) -> http::Resp {
    let auth = format!("Bearer {token}");
    http::request(
        addr,
        "POST",
        "/mcp",
        None,
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("Authorization", &auth),
        ],
        Some(body),
    )
    .await
}

/// Whether a raw response is a clean refusal: a tool error or an HTTP/JSON-RPC error, never success.
fn refused(r: &http::Resp) -> bool {
    if r.status != 200 {
        return (400..500).contains(&r.status);
    }
    let Ok(v) = serde_json::from_str::<Value>(r.body.trim()) else {
        // SSE framing: find the data line
        return r
            .body
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .any(|v| v.get("error").is_some() || v["result"]["isError"] == true);
    };
    v.get("error").is_some() || v["result"]["isError"] == true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_data_is_refused_cleanly_and_the_daemon_stays_healthy() {
    let rig = Rig::new().await;
    rig.save_plan(TYPED_PLAN).await;
    rig.fe.set_control(&json!({"hang_kinds": ["design"]}));
    let obj = rig.start("typed", "bad-data").await;
    let tok = {
        let fe = &rig.fe;
        wait_until(Duration::from_secs(30), "design worker", || async move {
            fe.token_of("design").is_some_and(|t| !t.trim().is_empty())
        })
        .await;
        fe.token_of("design").unwrap().trim().to_owned()
    };
    let worker = Api::connect(&rig.d.url(), &tok).await;
    let addr = rig.d.addr();
    let before = rig.user.snapshot(&obj).await["cursor"].as_i64().unwrap();
    let pid = rig.d.pid();

    let healthy = |what: String| {
        let rig = &rig;
        async move {
            let st = rig.user.status().await;
            assert!(st.is_object(), "{what}: status {st}");
            let r = http::rpc(&rig.d.addr(), Some(&rig.d.token()), "ping", json!({}), &[]).await;
            assert_eq!(r.status, 200, "{what}: daemon stopped answering");
        }
    };

    // 1. `data` of the wrong JSON type, through the typed client.
    for (name, data) in [
        ("string", json!("risk=low")),
        ("number", json!(7)),
        ("array", json!([{"risk": "low"}])),
        ("bool", json!(true)),
        ("null with required outputs", Value::Null),
        ("empty object", json!({})),
    ] {
        let r = worker
            .call("accord_propose_design", design_args(data))
            .await;
        let e = r.expect_err(&format!("data as {name} must be refused"));
        assert!(!e.message.is_empty(), "{name}: {e:?}");
        assert!(
            matches!(
                e.code.as_str(),
                "validation" | "invalid" | "invalid_arguments"
            ),
            "{name}: {e:?}"
        );
        healthy(format!("data as {name}")).await;
    }
    // 2. Wrong types and values inside `data`; every problem reported with its path.
    let r = worker
        .call("accord_propose_design", design_args(json!({
            "risk": 5, "note": ["x"], "score": "high", "count": 1000, "tags": "a,b", "meta": {"a": "x"}, "extra": 1,
        })))
        .await;
    let e = r.expect_err("everything wrong");
    assert_eq!(e.code, "validation", "{e:?}");
    let problems: Vec<String> = e.details.as_ref().unwrap()["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["path"].as_str().unwrap().to_owned())
        .collect();
    for want in [
        "data.risk",
        "data.note",
        "data.score",
        "data.count",
        "data.tags",
        "data.meta.a",
        "data.extra",
    ] {
        assert!(
            problems.iter().any(|p| p == want),
            "path {want} reported: {problems:?}"
        );
    }
    for (name, data) in [
        ("enum value", json!({"risk": "extreme"})),
        (
            "list too long",
            json!({"risk": "low", "tags": ["a", "b", "c", "d"]}),
        ),
        ("list of numbers", json!({"risk": "low", "tags": [1, 2]})),
        ("int as float 1.5", json!({"risk": "low", "count": 1.5})),
        (
            "int beyond i64",
            json!({"risk": "low", "count": 9223372036854775808u64}),
        ),
        ("negative", json!({"risk": "low", "count": -1})),
        ("multi-line str", json!({"risk": "low", "note": "a\nb"})),
        (
            "str too long",
            json!({"risk": "low", "note": "x".repeat(21)}),
        ),
        ("object where str", json!({"risk": {"low": true}})),
    ] {
        let r = worker
            .call("accord_propose_design", design_args(data))
            .await;
        assert!(r.is_err(), "{name} must be refused: {r:?}");
        assert_eq!(r.unwrap_err().code, "validation", "{name}");
    }
    healthy("typed variants".into()).await;

    // 3. A huge string (10 MB) in a bounded field, and a 5 MB request body.
    let big = "x".repeat(10 * 1024 * 1024);
    let r = worker
        .call(
            "accord_propose_design",
            design_args(json!({"risk": "low", "note": big})),
        )
        .await;
    assert!(
        r.is_err(),
        "10 MB string accepted: {:?}",
        r.map(|v| v.to_string().len())
    );
    healthy("10 MB string".into()).await;
    let body5 = raw_call(
        "accord_propose_design",
        &design_args(json!({"risk": "low", "note": "y".repeat(5 * 1024 * 1024)})).to_string(),
    );
    assert!(body5.len() > 5 * 1024 * 1024);
    let r = post_raw(&addr, &tok, &body5).await;
    assert!(
        refused(&r),
        "5 MB body: status {} body {}",
        r.status,
        &r.body[..r.body.len().min(300)]
    );
    healthy("5 MB body".into()).await;
    // an unbounded free text may be big, but it must not be silently truncated or crash
    let r = worker
        .call(
            "accord_propose_design",
            design_args(json!({"risk": "low", "tags": vec!["z".repeat(1000); 5]})),
        )
        .await;
    assert!(r.is_err());

    // 4. Deep nesting, 100 000 levels, in `data.meta` and in the arguments.
    let deep_open = "[".repeat(100_000);
    let deep_close = "]".repeat(100_000);
    let body = raw_call(
        "accord_propose_design",
        &format!(
            "{{\"sections\":[],\"rationale\":\"r\",\"data\":{{\"risk\":\"low\",\"meta\":{deep_open}{deep_close}}}}}"
        ),
    );
    let r = post_raw(&addr, &tok, &body).await;
    assert!(
        refused(&r),
        "deep nesting: status {} body {}",
        r.status,
        &r.body[..r.body.len().min(300)]
    );
    healthy("deep nesting".into()).await;
    let mut nested = json!(1);
    for _ in 0..100 {
        nested = json!({"a": nested});
    }
    let r = worker
        .call(
            "accord_propose_design",
            design_args(json!({"risk": "low", "meta": nested})),
        )
        .await;
    assert!(r.is_err(), "100 levels inside meta: {r:?}");
    assert!(r.unwrap_err().code == "validation");

    // 5. Numbers that are not JSON or not finite, as raw text.
    for (name, num) in [
        ("NaN", "NaN"),
        ("Infinity", "Infinity"),
        ("-Infinity", "-Infinity"),
        ("1e999", "1e999"),
        ("-1e999", "-1e999"),
        ("hex", "0x10"),
        ("leading plus", "+1"),
        ("1e400 as int", "1e400"),
    ] {
        let args = format!(
            "{{\"sections\":[{{\"key\":\"overview\",\"title\":\"O\",\"body\":\"b\"}}],\"rationale\":\"r\",\"data\":{{\"risk\":\"low\",\"score\":{num}}}}}"
        );
        let r = post_raw(&addr, &tok, &raw_call("accord_propose_design", &args)).await;
        assert!(
            refused(&r),
            "{name}: status {} body {}",
            r.status,
            &r.body[..r.body.len().min(300)]
        );
    }
    for (name, num) in [
        ("huge int", "123456789012345678901234567890"),
        ("fraction as int", "5.0000001"),
        ("above max", "101"),
    ] {
        let args = format!(
            "{{\"sections\":[{{\"key\":\"overview\",\"title\":\"O\",\"body\":\"b\"}}],\"rationale\":\"r\",\"data\":{{\"risk\":\"low\",\"count\":{num}}}}}"
        );
        let r = post_raw(&addr, &tok, &raw_call("accord_propose_design", &args)).await;
        assert!(
            refused(&r),
            "{name}: status {} body {}",
            r.status,
            &r.body[..r.body.len().min(300)]
        );
        healthy(format!("number {name}")).await;
    }
    // 6. Invalid JSON and wrong shapes of the request itself.
    for (name, body) in [
        (
            "truncated",
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"accord_propose_design\",\"arguments\":{\"data\":",
        ),
        (
            "arguments is a string",
            &raw_call("accord_propose_design", "\"data\""),
        ),
        (
            "arguments is an array",
            &raw_call("accord_propose_design", "[1,2]"),
        ),
        ("arguments null", &raw_call("accord_propose_design", "null")),
        (
            "unicode escape lone surrogate",
            &raw_call(
                "accord_propose_design",
                "{\"rationale\":\"\\ud800\",\"sections\":[],\"data\":{}}",
            ),
        ),
    ] {
        let r = post_raw(&addr, &tok, body).await;
        assert!(
            refused(&r),
            "{name}: status {} body {}",
            r.status,
            &r.body[..r.body.len().min(300)]
        );
        healthy(name.into()).await;
    }

    // Nothing was recorded by any refusal; the daemon never restarted.
    assert_eq!(
        rig.user.snapshot(&obj).await["cursor"].as_i64().unwrap(),
        before,
        "refused data wrote nothing"
    );
    assert_eq!(rig.d.endpoint().unwrap().1, pid);
    assert!(
        !rig.d.log().contains("panicked"),
        "the daemon panicked:\n{}",
        rig.d.log()
    );
    let snap = rig.user.snapshot(&obj).await;
    assert!(accord_systest::records_of(&snap, "baseline").is_empty());

    // 7. Duplicate keys: refused, or last-wins consistently; and the job still works.
    let args = "{\"sections\":[{\"key\":\"overview\",\"title\":\"O\",\"body\":\"b\"}],\"rationale\":\"r\",\"data\":{\"risk\":\"extreme\",\"risk\":\"high\"}}";
    let r = post_raw(&addr, &tok, &raw_call("accord_propose_design", args)).await;
    healthy("duplicate keys".into()).await;
    eprintln!(
        "duplicate keys: {}",
        if refused(&r) { "refused" } else { "last wins" }
    );
    if refused(&r) {
        // refused as ambiguous: the job is still open for a valid call
        let ok = worker
            .call("accord_propose_design", design_args(json!({"risk": "low"})))
            .await;
        assert!(ok.is_ok(), "a valid call after the refusals: {ok:?}");
    } else {
        let board = rig
            .user
            .ok(
                "accord_board",
                json!({"objective_id": obj, "view": "overview"}),
            )
            .await;
        let risk = board["published"]["design"]["risk"].clone();
        assert!(risk == json!("high") || risk == json!("extreme"), "{board}");
        assert_eq!(
            risk,
            json!("high"),
            "the stored value is the one that was validated (last wins): {risk}"
        );
    }
    let snap = rig.user.snapshot(&obj).await;
    assert_eq!(
        accord_systest::records_of(&snap, "baseline").len(),
        1,
        "exactly one baseline"
    );
}

// ---------------------------------------------------------------- restarts

const RESTART_PLAN: &str = "version: 1
name: restart
description: Parked job, consultation and manager.
use_when: system tests of restarts
acceptance: user
agents:
  arch: {profile: claude}
  dev: {profile: claude}
phases:
  - id: design
    kind: design
    agent: arch
    outputs:
      risk: {type: enum, values: [low, high]}
  - id: implement
    kind: implement
    agent: dev
    talk_to: [{phase: design, when: anytime, max: 2}]
";

#[derive(Clone, Copy, Debug)]
enum How {
    Term,
    Kill9,
}

async fn restart(rig: &mut Rig, how: How) {
    let hung: Vec<u32> = ["consult", "manage", "implement"]
        .iter()
        .map(|k| rig.fe.hung_pid(k))
        .filter(|p| *p > 0)
        .collect();
    match how {
        How::Kill9 => rig.d.kill9().await,
        How::Term => {
            rig.d
                .term(Duration::from_secs(20))
                .await
                .expect("accordd exits on SIGTERM");
        }
    }
    for p in &hung {
        kill_process(*p);
    }
    wait_until(Duration::from_secs(10), "hung workers gone", || {
        let hung = hung.clone();
        async move { hung.iter().all(|p| !process_alive(*p)) }
    })
    .await;
    for k in ["consult", "manage", "implement"] {
        rig.fe.clear_hung(k);
    }
    rig.fe.set_control(&json!({}));
    rig.d.restart(&[]).await;
    rig.user = rig.d.api().await;
}

fn control_for_restart() -> Value {
    json!({
        "hang_kinds": ["consult", "manage"],
        "data": {"design": {"risk": "low"}},
        "questions": {"implement": [
            {"title": "Which flavour?", "context": "c", "recommendation": "v", "options": [{"key": "v", "label": "Vanilla"}, {"key": "c", "label": "Choc"}]},
            {"title": "Naming?", "context": "c", "recommendation": "-", "blocks": "nothing"}]},
        "interface_requests": {"implement": [{"kind": "field", "from_phase": "design", "name": "owner", "field": {"type": "str"}, "why": "w", "without_it": "skip"}]},
        "consults": {"implement": [{"phase": "design", "question": "Is the design final?", "blocks": "result"}]},
    })
}

async fn count_records(rig: &Rig, obj: &str, kind: &str) -> usize {
    accord_systest::records_of(&rig.user.snapshot(obj).await, kind).len()
}

async fn restart_scenario(hows: &[How]) {
    let mut rig = Rig::new().await;
    rig.save_plan(RESTART_PLAN).await;
    rig.fe.set_control(&control_for_restart());
    let obj = rig.start("restart", "rs-1").await;
    // wait for: three inbox items, a hung consult, a parked implementer
    for _ in 0..800 {
        if rig.questions(&obj).await.len() == 3 && rig.fe.hung_pid("consult") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rig.questions(&obj).await.len(), 3);
    let t = rig.user.ok("accord_ask_manager", json!({"objective_id": obj, "question": "status before the restart?", "wait_seconds": 0})).await;
    let ticket = t["ticket"].as_str().unwrap().to_owned();
    wait_until(Duration::from_secs(20), "the manager run", || {
        let fe = &rig.fe;
        async move { fe.hung_pid("manage") > 0 }
    })
    .await;
    wait_until(Duration::from_secs(20), "the implementer to park", || {
        let (u, o) = (rig.user.clone(), obj.clone());
        async move {
            u.activity(&o).await["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|j| j["kind"] == "implement" && j["state"] == "waiting")
        }
    })
    .await;

    let items_before: Vec<(String, String, i64)> = {
        let mut v: Vec<_> = rig
            .questions(&obj)
            .await
            .iter()
            .map(|q| {
                (
                    q["id"].as_str().unwrap().to_owned(),
                    q["inbox"]["blocks"].as_str().unwrap().to_owned(),
                    q["rev"].as_i64().unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let impl_session = rig.runs_of("implement")[0]["session"].clone();
    let cons_before = count_records(&rig, &obj, "consultation").await;
    assert_eq!(cons_before, 1);

    for (i, how) in hows.iter().enumerate() {
        restart(&mut rig, *how).await;
        // Everything is where it was.
        let mut items: Vec<_> = rig
            .questions(&obj)
            .await
            .iter()
            .map(|q| {
                (
                    q["id"].as_str().unwrap().to_owned(),
                    q["inbox"]["blocks"].as_str().unwrap().to_owned(),
                    q["rev"].as_i64().unwrap(),
                )
            })
            .collect();
        items.sort();
        assert_eq!(
            items, items_before,
            "after restart {i} ({how:?}): the same three items, none duplicated or lost"
        );
        assert_eq!(
            count_records(&rig, &obj, "question").await,
            3,
            "no question was raised twice"
        );
        assert_eq!(
            count_records(&rig, &obj, "consultation").await,
            1,
            "the consultation was not asked twice"
        );
        if i + 1 < hows.len() {
            // The next restart finds the work of this one in flight again.
            rig.fe.set_control(&control_for_restart());
            for k in ["consult", "manage"] {
                rig.fe.clear_hung(k);
            }
        }
    }
    // Let the restarted consult and manager run normally.
    rig.fe.set_control(&json!({}));
    let done = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"ticket": ticket, "wait_seconds": 40}),
        )
        .await;
    assert_eq!(
        done["status"], "answered",
        "the pending manager reply is answered after the restart: {done}"
    );
    assert!(
        done["answer"]
            .as_str()
            .unwrap()
            .contains("status before the restart?"),
        "{done}"
    );
    // The consultation is answered once; its answer is on the asker's ticket.
    wait_until(Duration::from_secs(40), "the consultation answered", || {
        let (u, o) = (rig.user.clone(), obj.clone());
        async move {
            accord_systest::records_of(&u.snapshot(&o).await, "consultation")
                .iter()
                .all(|c| c["state"] == "answered")
        }
    })
    .await;
    assert_eq!(count_records(&rig, &obj, "consultation").await, 1);
    // The user answers the two blocking items; the parked job resumes in its own session.
    let qs = rig.questions(&obj).await;
    for q in &qs {
        let args = if q["escalation"] == "interface_request" {
            json!({"option_key": "answer", "value": "team-blue"})
        } else if q["title"] == "Which flavour?" {
            json!({"option_key": "v"})
        } else {
            json!({"text": "snake_case"})
        };
        let mut a = args;
        a["question_id"] = q["id"].clone();
        a["request_id"] = json!(format!("rs-ans-{}", q["id"].as_str().unwrap()));
        rig.user.ok("accord_answer_question", a).await;
    }
    let acc = rig
        .wait_question(&obj, "acceptance", |q| q["escalation"] == "acceptance")
        .await;
    let last = rig.runs_of("implement").last().unwrap().clone();
    assert_eq!(last["resume"], true, "resumed after the restart: {last}");
    assert_eq!(
        last["session"], impl_session,
        "in the same provider session"
    );
    let tickets = last["tickets"].to_string();
    assert!(
        tickets.contains("design author says") || tickets.contains("keep to the design"),
        "the consult answer reached the asker: {tickets}"
    );
    assert!(
        tickets.contains("team-blue") && tickets.contains("snake_case"),
        "{tickets}"
    );
    rig.user
        .ok(
            "accord_answer_question",
            json!({"question_id": acc["id"], "option_key": "accept", "request_id": "rs-accept"}),
        )
        .await;
    rig.user.wait_completed(&obj, Duration::from_secs(60)).await;

    // Nothing doubled anywhere.
    let events = rig.user.all_events(&obj).await;
    check_no_duplicate_records(&events);
    let act = rig.user.activity(&obj).await;
    let impls: Vec<&Value> = act["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "implement")
        .collect();
    assert_eq!(impls.len(), 1, "one implement job");
    assert!(
        act["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["state"] == "succeeded"),
        "{}",
        act["jobs"]
    );
    let cons: Vec<&Value> = act["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "consult")
        .collect();
    assert_eq!(cons.len(), 1, "one consult job");
    let mjobs: Vec<&Value> = act["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|j| j["kind"] == "manage")
        .collect();
    assert_eq!(mjobs.len(), 1, "one manage job for the one request");
    let dv = rig
        .user
        .ok(
            "accord_board",
            json!({"objective_id": obj, "view": "decisions"}),
        )
        .await;
    let reqs: Vec<&Value> = dv["manager"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["trigger"].is_string())
        .collect();
    assert_eq!(reqs.len(), 1, "{dv}");
    assert_eq!(reqs[0]["state"], "answered");
    let replies: Vec<&Value> = dv["manager"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "reply")
        .collect();
    assert_eq!(replies.len(), 1, "the manager's reply is recorded once");
    assert!(!rig.d.log().contains("panicked"), "{}", rig.d.log());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn graceful_restart_keeps_inbox_parked_job_consult_and_manager_reply() {
    restart_scenario(&[How::Term]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill9_keeps_inbox_parked_job_consult_and_manager_reply() {
    restart_scenario(&[How::Kill9]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_mixed_restarts_change_nothing() {
    restart_scenario(&[How::Kill9, How::Term, How::Kill9]).await;
}

// ---------------------------------------------------------------- the submit tools take `data`

/// ARCHITECTURE.md "Worker tools": "Every author terminal tool
/// (`accord_submit_brief`, `accord_propose_design`, `accord_submit_plan`,
/// `accord_submit_task`, `accord_record_candidate`,
/// `accord_complete_verification`, `accord_submit_output`) takes an optional
/// `data` object". PLANS.md: implement phases may declare `outputs`, "submitted
/// once per task ... as the `data` argument of their submit tool".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_implement_phase_can_submit_its_declared_outputs() {
    let rig = Rig::new().await;
    rig.save_plan(
        "version: 1
name: implout
description: Implement declares an output.
use_when: system tests
acceptance: none
agents:
  dev: {profile: claude}
phases:
  - id: implement
    kind: implement
    agent: dev
    outputs:
      migration_needed: {type: bool}
",
    )
    .await;
    rig.fe
        .set_control(&json!({"hang_kinds": ["implement"], "dump_token": true}));
    let obj = rig.start("implout", "impl-out").await;
    let tok = {
        let fe = &rig.fe;
        wait_until(Duration::from_secs(30), "implement worker", || async move {
            fe.token_of("implement")
                .is_some_and(|t| !t.trim().is_empty())
        })
        .await;
        fe.token_of("implement").unwrap().trim().to_owned()
    };
    let worker = Api::connect(&rig.d.url(), &tok).await;
    let tools = worker.0.list_rmcp_tools().await.unwrap();
    let submit = tools
        .iter()
        .map(|t| serde_json::to_value(t).unwrap())
        .find(|t| t["name"] == "accord_submit_task")
        .unwrap();
    assert!(
        submit["inputSchema"]["properties"].get("data").is_some(),
        "accord_submit_task offers no `data` argument, so declared implement outputs cannot be submitted: {}",
        submit["inputSchema"]
    );
    let r = worker
        .call(
            "accord_submit_task",
            json!({"summary": "done", "data": {"migration_needed": false}}),
        )
        .await;
    assert!(
        r.is_ok(),
        "submitting declared outputs with the task: {r:?}"
    );
    rig.user.wait_completed(&obj, Duration::from_secs(40)).await;
    let ov = rig
        .user
        .ok(
            "accord_board",
            json!({"objective_id": obj, "view": "overview"}),
        )
        .await;
    assert!(
        ov["published"].to_string().contains("migration_needed"),
        "{ov}"
    );
}
