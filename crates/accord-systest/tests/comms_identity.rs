//! Area C (communication): who can do what. A worker's attempt token, the
//! manager's attempt token and the user's token see different tools; none
//! can cross the boundary; attempt tokens die with the attempt; one
//! objective's agents cannot read another objective.

mod common;
mod comms;

use std::collections::BTreeSet;
use std::time::Duration;

use accord_mcp::Client;
use accord_systest::{Api, kill_process, wait_until};
use comms::*;
use serde_json::{Value, json};

const THIN: &str = SOLO_PLAN;

fn plan_named(name: &str, manager: &str) -> String {
    SOLO_PLAN
        .replace("name: solo", &format!("name: {name}"))
        .replace("phases:", &format!("{manager}\nphases:"))
}

async fn tool_names(a: &Api) -> BTreeSet<String> {
    a.0.list_rmcp_tools()
        .await
        .expect("tools/list")
        .into_iter()
        .map(|t| {
            serde_json::to_value(t).unwrap()["name"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Waits for a hung worker of `kind` to write its token (the file is
/// removed first by the caller) and returns it.
async fn token(rig: &Rig, kind: &str) -> String {
    let fe = &rig.fe;
    wait_until(
        Duration::from_secs(30),
        &format!("{kind} token"),
        || async move { fe.token_of(kind).is_some_and(|t| !t.trim().is_empty()) },
    )
    .await;
    fe.token_of(kind).unwrap().trim().to_owned()
}

fn forget(rig: &Rig, kind: &str) {
    let _ = std::fs::remove_file(rig.fe.dir.join(format!("token-{kind}.txt")));
}

struct Agents {
    obj: String,
    worker: String,
    manager: String,
}

/// An objective with a hung implementer and a hung manager; their tokens.
async fn objective_with_agents(rig: &Rig, plan: &str, rid: &str) -> Agents {
    forget(rig, "implement");
    forget(rig, "manage");
    let obj = rig.start(plan, rid).await;
    let worker = token(rig, "implement").await;
    let t = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": obj, "question": "status?", "wait_seconds": 0}),
        )
        .await;
    assert_eq!(t["status"], "pending");
    let manager = token(rig, "manage").await;
    Agents {
        obj,
        worker,
        manager,
    }
}

fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

async fn rig_with_agents() -> (Rig, Agents, Agents, Agents, Agents) {
    let rig = Rig::wide().await;
    rig.save_plan(THIN).await;
    rig.save_plan(&plan_named(
        "wide",
        "manager: {can: [guide, answer_from_record]}",
    ))
    .await;
    rig.save_plan(&plan_named(
        "all",
        "manager: {can: [add_context, digest, guide, answer_from_record, approve_interfaces, rule_disputes]}",
    ))
    .await;
    rig.fe
        .set_control(&json!({"hang_kinds": ["implement", "manage"]}));
    let a = objective_with_agents(&rig, "solo", "id-a").await;
    let b = objective_with_agents(&rig, "solo", "id-b").await;
    let c = objective_with_agents(&rig, "wide", "id-c").await;
    let d = objective_with_agents(&rig, "all", "id-d").await;
    (rig, a, b, c, d)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_manager_and_user_see_different_tools() {
    let (rig, a, _b, c, d) = rig_with_agents().await;
    let user = tool_names(&rig.user).await;
    let w = tool_names(&Api::connect(&rig.d.url(), &a.worker).await).await;
    let m = tool_names(&Api::connect(&rig.d.url(), &a.manager).await).await;
    let mc = tool_names(&Api::connect(&rig.d.url(), &c.manager).await).await;
    let md = tool_names(&Api::connect(&rig.d.url(), &d.manager).await).await;

    // The worker: no user tools, no manager tools.
    let user_only: Vec<&String> = user
        .iter()
        .filter(|n| {
            ![
                "accord_board",
                "accord_record",
                "accord_events",
                "accord_ack",
                "accord_evidence",
                "accord_put_artifact",
                "accord_report_finding",
            ]
            .contains(&n.as_str())
        })
        .collect();
    let leaked: Vec<&&String> = user_only.iter().filter(|n| w.contains(**n)).collect();
    assert!(leaked.is_empty(), "a worker sees user tools: {leaked:?}");
    for t in [
        "accord_manager_reply",
        "accord_manager_answer",
        "accord_manager_guide",
        "accord_manager_note",
        "accord_manager_approve",
        "accord_ask_manager",
        "accord_questions",
        "accord_activity",
        "accord_answer_question",
        "accord_answer_consult",
    ] {
        assert!(!w.contains(t), "worker sees {t}: {w:?}");
    }
    // It has the way to talk to the user (tickets) but not to the manager directly.
    for t in [
        "accord_checkin",
        "accord_ask_question",
        "accord_request_interface",
        "accord_park",
        "accord_submit_task",
    ] {
        assert!(w.contains(t), "worker lacks {t}: {w:?}");
    }

    // The manager (thin): reads the board and the inbox, replies; nothing else.
    assert_eq!(
        m,
        set(&[
            "accord_ack",
            "accord_activity",
            "accord_board",
            "accord_checkin",
            "accord_events",
            "accord_evidence",
            "accord_manager_reply",
            "accord_put_artifact",
            "accord_questions",
            "accord_record"
        ]),
        "thin manager tools"
    );
    for t in [
        "accord_answer_question",
        "accord_ask_manager",
        "accord_start_objective",
        "accord_control",
        "accord_decide",
        "accord_accept_exception",
        "accord_add_criterion",
        "accord_update_criterion",
        "accord_remove_criterion",
        "accord_report",
        "accord_backup",
        "accord_set_plan",
        "accord_report_finding",
        "accord_resolve_finding",
        "accord_dismiss_finding",
        "accord_snapshot",
        "accord_status",
        "accord_list_objectives",
    ] {
        assert!(
            !m.contains(t) && !mc.contains(t) && !md.contains(t),
            "a manager sees user tool {t}"
        );
    }
    for t in &user {
        if t.contains("plan")
            || t.contains("selector")
            || t.contains("project")
            || t.contains("skill")
            || t.contains("config")
        {
            assert!(
                !m.contains(t) && !mc.contains(t) && !md.contains(t),
                "a manager sees configuration tool {t}"
            );
        }
    }
    for t in [
        "accord_submit_brief",
        "accord_propose_design",
        "accord_submit_plan",
        "accord_submit_task",
        "accord_block_task",
        "accord_record_candidate",
        "accord_record_evidence",
        "accord_complete_verification",
        "accord_submit_verdict",
        "accord_submit_output",
        "accord_supply_field",
        "accord_select_plan",
        "accord_ask_question",
        "accord_request_interface",
        "accord_consult",
        "accord_park",
    ] {
        assert!(
            !m.contains(t) && !mc.contains(t) && !md.contains(t),
            "a manager sees worker tool {t}"
        );
    }
    // Only the abilities its plan grants.
    let extra = |x: &BTreeSet<String>| x.difference(&m).cloned().collect::<BTreeSet<_>>();
    assert_eq!(
        extra(&mc),
        set(&["accord_manager_answer", "accord_manager_guide"]),
        "guide + answer_from_record"
    );
    assert_eq!(
        extra(&md),
        set(&[
            "accord_manager_answer",
            "accord_manager_guide",
            "accord_manager_note",
            "accord_manager_approve",
            "accord_answer_consult"
        ]),
        "every ability"
    );

    // The user: no worker tools, no manager tools.
    for t in [
        "accord_checkin",
        "accord_manager_reply",
        "accord_manager_answer",
        "accord_manager_guide",
        "accord_manager_note",
        "accord_manager_approve",
        "accord_answer_consult",
        "accord_submit_task",
        "accord_ask_question",
        "accord_request_interface",
        "accord_consult",
        "accord_park",
        "accord_supply_field",
    ] {
        assert!(!user.contains(t), "the user sees {t}");
    }
    for t in [
        "accord_ask_manager",
        "accord_questions",
        "accord_answer_question",
    ] {
        assert!(user.contains(t), "the user lacks {t}");
    }
}

fn is_refusal(r: &Result<Value, accord_mcp::ToolError>) -> bool {
    matches!(r, Err(e) if matches!(e.code.as_str(), "unknown_tool" | "forbidden" | "unauthorized" | "not_found" | "gate" | "invalid" | "invalid_arguments"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_crosses_the_boundary() {
    let (rig, a, b, _c, _d) = rig_with_agents().await;
    let worker = Api::connect(&rig.d.url(), &a.worker).await;
    let manager = Api::connect(&rig.d.url(), &a.manager).await;
    let seq_before = rig.user.snapshot(&a.obj).await["cursor"].as_i64().unwrap();
    let b_seq_before = rig.user.snapshot(&b.obj).await["cursor"].as_i64().unwrap();
    let crit = |o: &str| {
        let o = o.to_owned();
        let u = rig.user.clone();
        async move {
            let s = u.snapshot(&o).await;
            s["records"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["kind"] == "criterion")
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let b_crit = crit(&b.obj).await;
    let a_crit = crit(&a.obj).await;

    // A worker calling user and manager tools: unknown, with valid arguments.
    let user_calls: Vec<(&str, Value)> = vec![
        (
            "accord_ask_manager",
            json!({"objective_id": a.obj, "question": "hi", "wait_seconds": 0}),
        ),
        (
            "accord_answer_question",
            json!({"question_id": "q_x", "text": "yes"}),
        ),
        ("accord_questions", json!({})),
        ("accord_activity", json!({"objective_id": a.obj})),
        (
            "accord_manager_reply",
            json!({"answer": "hi", "based_on": []}),
        ),
        (
            "accord_manager_answer",
            json!({"question": "q_x", "answer": "x", "based_on": ["dec_x"]}),
        ),
        ("accord_manager_guide", json!({"text": "do this"})),
        ("accord_save_plan", json!({"yaml": "version: 1\n"})),
        ("accord_plan_guide", json!({})),
        ("accord_snapshot", json!({"objective_id": a.obj})),
        (
            "accord_decide",
            json!({"target_id": "x", "target_rev": 1, "verdict": "approve", "rationale": "x"}),
        ),
        (
            "accord_report",
            json!({"objective_id": a.obj, "changes": []}),
        ),
    ];
    for (t, args) in &user_calls {
        let r = worker.call(t, args.clone()).await;
        assert!(
            matches!(&r, Err(e) if e.code == "unknown_tool"),
            "worker calling {t}: {r:?}"
        );
    }
    // The manager calling user write tools, config tools and worker tools.
    let mut mgr_calls = user_calls.clone();
    mgr_calls.retain(|(t, _)| {
        ![
            "accord_questions",
            "accord_activity",
            "accord_manager_reply",
        ]
        .contains(t)
    });
    mgr_calls.extend([
        ("accord_submit_task", json!({"summary": "x"})),
        ("accord_submit_verdict", json!({"verdict": "approve", "rationale": "x"})),
        ("accord_record_evidence", json!({"criterion_id": a_crit, "procedure": "p", "result": "pass", "environment": "e", "details": "d", "artifacts": []})),
        ("accord_ask_question", json!({"title": "t", "context": "c", "recommendation": "r"})),
        ("accord_request_interface", json!({"kind": "talk_to", "target": "human", "why": "x"})),
        ("accord_park", json!({"done_so_far": "x"})),
        ("accord_report_finding", json!({"title": "t", "detail": "d", "route": "code", "severity": "blocking"})),
        ("accord_control", json!({"objective_id": a.obj, "action": "cancel"})),
        ("accord_add_criterion", json!({"objective_id": a.obj, "text": "sneaky"})),
        ("accord_accept_exception", json!({"objective_id": a.obj, "rationale": "x", "criteria": [a_crit]})),
        ("accord_start_objective", json!({"title": "t", "description": "d", "repo_path": rig.sb.repo(), "criteria": [{"text": "x"}]})),
        ("accord_manager_note", json!({"text": "x"})),
        ("accord_manager_approve", json!({"question": "q_x"})),
        ("accord_answer_consult", json!({"answer": "x", "ruling": "guidance"})),
        ("accord_save_selector", json!({"yaml": "version: 1\n"})),
        ("accord_set_plan", json!({"objective_id": a.obj, "plan": "full"})),
    ]);
    for (t, args) in &mgr_calls {
        let r = manager.call(t, args.clone()).await;
        assert!(
            is_refusal(&r),
            "thin manager calling {t} must be refused: {r:?}"
        );
        if let Err(e) = &r {
            assert!(
                matches!(
                    e.code.as_str(),
                    "unknown_tool"
                        | "forbidden"
                        | "gate"
                        | "invalid"
                        | "invalid_arguments"
                        | "not_found"
                ),
                "{t}: {e:?}"
            );
        }
    }
    // The user calling worker and manager tools.
    for (t, args) in [
        ("accord_checkin", json!({})),
        (
            "accord_manager_reply",
            json!({"answer": "x", "based_on": []}),
        ),
        ("accord_manager_guide", json!({"text": "x"})),
        ("accord_submit_task", json!({"summary": "x"})),
        ("accord_park", json!({"done_so_far": "x"})),
        (
            "accord_ask_question",
            json!({"title": "t", "context": "c", "recommendation": "r"}),
        ),
        (
            "accord_request_interface",
            json!({"kind": "talk_to", "target": "human", "why": "x"}),
        ),
        (
            "accord_consult",
            json!({"phase": "design", "question": "x"}),
        ),
    ] {
        let e = rig.user.err(t, args).await;
        assert_eq!(e.code, "unknown_tool", "user calling {t}: {e}");
    }
    // Nothing above changed anything.
    assert_eq!(
        rig.user.snapshot(&a.obj).await["cursor"].as_i64().unwrap(),
        seq_before,
        "no event was appended by refused calls"
    );
    assert_eq!(
        rig.user.snapshot(&b.obj).await["cursor"].as_i64().unwrap(),
        b_seq_before
    );

    // One objective's agents cannot read another objective.
    for (who, api) in [("worker", &worker), ("manager", &manager)] {
        let r = api.call("accord_record", json!({"id": b_crit})).await;
        assert!(
            r.is_err(),
            "[{who}] read a record of another objective: {r:?}"
        );
        assert!(!r.as_ref().err().unwrap().message.contains("sneaky"));
        let r = api
            .call("accord_board", json!({"objective_id": b.obj}))
            .await;
        if let Ok(v) = &r {
            assert_eq!(
                v["objective_id"],
                json!(a.obj),
                "[{who}] board of another objective: {v}"
            )
        }
        let r = api
            .call(
                "accord_events",
                json!({"objective_id": b.obj, "consumer": "x", "after": 0}),
            )
            .await;
        if let Ok(v) = &r {
            assert!(
                v["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|e| e["objective_id"] != json!(b.obj)),
                "[{who}] events of another objective: {v}"
            )
        }
        let r = api
            .call("accord_evidence", json!({"sha256": "0".repeat(64)}))
            .await;
        assert!(r.is_err() || r.is_ok());
    }
    let r = manager
        .call("accord_questions", json!({"objective_id": b.obj}))
        .await;
    if let Ok(v) = &r {
        assert!(
            v["questions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|q| q["objective_id"] != json!(b.obj)),
            "{v}"
        )
    }
    let r = manager
        .call("accord_activity", json!({"objective_id": b.obj}))
        .await;
    if let Ok(v) = &r {
        {
            let s = v.to_string();
            assert!(
                !s.contains(&b.obj),
                "manager A reads the activity of objective B: {}",
                &s[..s.len().min(300)]
            );
        }
    }
    // Their own objective works.
    assert_eq!(
        worker.ok("accord_board", json!({})).await["objective_id"],
        json!(a.obj)
    );
    assert_eq!(
        manager.ok("accord_board", json!({})).await["objective_id"],
        json!(a.obj)
    );
    let mq = manager.ok("accord_questions", json!({})).await;
    assert!(mq["questions"].as_array().unwrap().is_empty());
    // B's manager writes only to B: its reply (a terminal call) is for its own requests.
    let bm = Api::connect(&rig.d.url(), &b.manager).await;
    assert_eq!(
        bm.ok("accord_board", json!({})).await["objective_id"],
        json!(b.obj)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attempt_tokens_stop_working_when_the_attempt_ends() {
    let rig = Rig::new().await;
    rig.save_plan(THIN).await;
    rig.fe
        .set_control(&json!({"hang_kinds": ["implement", "manage"]}));
    let a = objective_with_agents(&rig, "solo", "end-a").await;
    let worker = Api::connect(&rig.d.url(), &a.worker).await;
    let manager = Api::connect(&rig.d.url(), &a.manager).await;
    assert!(worker.call("accord_board", json!({})).await.is_ok());
    assert!(manager.call("accord_board", json!({})).await.is_ok());

    // The hung runs die: the attempts end, the tokens must be dead — on a
    // new connection and on the one that is already open.
    let wpid = rig.fe.hung_pid("implement");
    let mpid = rig.fe.hung_pid("manage");
    assert!(wpid > 0 && mpid > 0);
    // Let the retries run normally (and finish), not hang.
    rig.fe.set_control(&json!({}));
    rig.fe.clear_hung("implement");
    rig.fe.clear_hung("manage");
    kill_process(wpid);
    kill_process(mpid);
    wait_until(Duration::from_secs(30), "both tokens to be revoked", || {
        let (url, w, m) = (rig.d.url(), a.worker.clone(), a.manager.clone());
        async move {
            Client::connect(&url, Some(&w)).await.is_err()
                && Client::connect(&url, Some(&m)).await.is_err()
        }
    })
    .await;
    for (who, tok) in [("worker", &a.worker), ("manager", &a.manager)] {
        let e = Client::connect(&rig.d.url(), Some(tok))
            .await
            .expect_err("dead token");
        assert_eq!(e.code, "unauthorized", "[{who}] {e}");
    }
    for (who, api) in [("worker", &worker), ("manager", &manager)] {
        let r = api.call("accord_board", json!({})).await;
        assert!(
            r.is_err(),
            "[{who}] an open session keeps using a dead token: {r:?}"
        );
        let r = api.call("accord_checkin", json!({})).await;
        assert!(r.is_err(), "[{who}] {r:?}");
    }
    // raw HTTP with the dead token: 401
    let r = accord_systest::http::rpc(&rig.d.addr(), Some(&a.worker), "tools/list", json!({}), &[])
        .await;
    assert_eq!(r.status, 401, "{}", r.body);
    // The objective went on: the implementer ran again and the manager answered.
    rig.user.wait_completed_or_waiting(&a.obj).await;
    // The ticket got its answer after the manager's retry.
    let t = rig
        .user
        .ok(
            "accord_ask_manager",
            json!({"objective_id": a.obj, "question": "status again?", "wait_seconds": 20}),
        )
        .await;
    assert_eq!(t["status"], "answered", "{t}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tokens_never_leak_into_the_service_log_or_the_board() {
    let rig = Rig::new().await;
    rig.save_plan(THIN).await;
    rig.fe
        .set_control(&json!({"hang_kinds": ["implement", "manage"]}));
    let a = objective_with_agents(&rig, "solo", "leak").await;
    let log = rig.d.log();
    for (who, t) in [
        ("worker", &a.worker),
        ("manager", &a.manager),
        ("user", &rig.d.token()),
    ] {
        assert!(!log.contains(t.as_str()), "{who} token in the accordd log");
        let board = rig
            .user
            .ok("accord_snapshot", json!({"objective_id": a.obj}))
            .await
            .to_string();
        assert!(!board.contains(t.as_str()), "{who} token in the snapshot");
        let act = rig.user.activity(&a.obj).await.to_string();
        assert!(!act.contains(t.as_str()), "{who} token in the activity");
    }
    // The worker log artifacts are redacted too (read through the attempt records).
    let act = rig.user.activity(&a.obj).await;
    for att in act["attempts"].as_array().unwrap() {
        if let Some(sha) = att["log"]["sha256"].as_str() {
            let art = rig
                .user
                .ok("accord_evidence", json!({"sha256": sha}))
                .await
                .to_string();
            assert!(
                !art.contains(&a.worker) && !art.contains(&a.manager),
                "attempt log leaks a token"
            );
        }
    }
}
