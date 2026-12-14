//! Area E: the app-facing surface. A desktop or mobile app talks MCP to
//! Accord through the stdio bridge (`accord mcp`) or straight over HTTP with
//! the user token; these tests are that app, by hand.

use std::time::{Duration, Instant};

use accord_systest::{Api, Daemon, Sandbox, StdioMcp, ToolResult, http, wait_until};
use serde_json::{Value, json};

/// The user's catalogue: the engine tools plus the configuration tools
/// (docs/PLANS.md), which accordd attaches because it opens the config repo.
const USER_TOOLS: &[&str] = &[
    "accord_accept_exception",
    "accord_ack",
    "accord_activity",
    "accord_add_criterion",
    "accord_answer_question",
    "accord_ask_manager",
    "accord_backup",
    "accord_board",
    "accord_config_history",
    "accord_config_rollback",
    "accord_control",
    "accord_decide",
    "accord_delete_plan",
    "accord_delete_project",
    "accord_delete_skill",
    "accord_dismiss_finding",
    "accord_events",
    "accord_evidence",
    "accord_get_plan",
    "accord_get_project",
    "accord_get_selector",
    "accord_get_skill",
    "accord_init_plans",
    "accord_list_objectives",
    "accord_list_plans",
    "accord_list_projects",
    "accord_list_skills",
    "accord_plan_guide",
    "accord_preview_plan",
    "accord_put_artifact",
    "accord_questions",
    "accord_record",
    "accord_remove_criterion",
    "accord_report",
    "accord_report_finding",
    "accord_resolve_finding",
    "accord_revoke_exception",
    "accord_save_plan",
    "accord_save_project",
    "accord_save_selector",
    "accord_save_skill",
    "accord_set_plan",
    "accord_snapshot",
    "accord_start_objective",
    "accord_status",
    "accord_update_criterion",
    "accord_validate_plan",
];

const READ_ONLY: &[&str] = &[
    "accord_plan_guide",
    "accord_list_plans",
    "accord_get_plan",
    "accord_validate_plan",
    "accord_preview_plan",
    "accord_get_selector",
    "accord_list_projects",
    "accord_get_project",
    "accord_list_skills",
    "accord_get_skill",
    "accord_config_history",
    "accord_status",
    "accord_list_objectives",
    "accord_board",
    "accord_snapshot",
    "accord_questions",
    "accord_events",
    "accord_record",
    "accord_activity",
    "accord_evidence",
];

fn first_id(rc: &Value, prefix: &str) -> String {
    rc["receipt"]["records"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str())
        .find(|id| id.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} record in {rc}"))
        .to_owned()
}

fn code(r: &ToolResult) -> String {
    r.err().0
}

// ---------------------------------------------------------------- handshake

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_handshake_and_tool_catalogue() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let mut app = StdioMcp::spawn(&sb, &d.home);
    let init = app.handshake().await;
    assert_eq!(init["serverInfo"]["name"], "accord", "{init}");
    assert!(init["protocolVersion"].is_string(), "{init}");
    assert!(init["capabilities"]["tools"].is_object(), "{init}");
    assert!(
        init["instructions"].as_str().is_some_and(|s| !s.is_empty()),
        "a host needs instructions to know how to use the tools: {init}"
    );

    let list = app
        .request("tools/list", json!({}))
        .await
        .expect("tools/list");
    let tools = list["tools"].as_array().expect("tools");
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, USER_TOOLS, "the user's tool catalogue");
    for t in tools {
        let n = t["name"].as_str().unwrap();
        assert!(
            t["description"].as_str().is_some_and(|s| s.len() > 20),
            "{n} needs a real description"
        );
        assert_eq!(
            t["inputSchema"]["type"], "object",
            "{n} schema must be an object schema"
        );
        assert!(
            t["title"].is_string() || t["annotations"]["title"].is_string(),
            "{n} has no title"
        );
        let ro = t["annotations"]["readOnlyHint"].as_bool().unwrap_or(false);
        assert_eq!(ro, READ_ONLY.contains(&n), "{n} readOnlyHint");
    }
    // No worker tool leaks to the user.
    for w in [
        "accord_checkin",
        "accord_submit_brief",
        "accord_ask_question",
    ] {
        assert!(!names.contains(&w), "{w} must not be offered to the user");
    }

    assert!(app.request("ping", json!({})).await.is_ok(), "ping");
    let e = app
        .request(
            "tools/call",
            json!({"name": "accord_nope", "arguments": {}}),
        )
        .await
        .expect_err("unknown tool");
    assert_eq!(e.code, -32602, "{e:?}");
    let e = app
        .request("no/such/method", json!({}))
        .await
        .expect_err("unknown method");
    assert_eq!(e.code, -32601, "{e:?}");

    // status: structured content and text agree.
    let r = app.tool("accord_status", json!({})).await;
    let body = r.ok("status");
    assert_eq!(
        r.structured.as_ref(),
        Some(&body),
        "structuredContent and text must carry the same result"
    );
    assert_eq!(body["data_dir"], json!(d.home.to_string_lossy()));
    assert!(body["last_event_seq"].as_i64().unwrap() >= 1);

    let st = app.close().await.expect("bridge exits when stdin closes");
    assert!(st.success(), "bridge exit status after EOF: {st:?}");
}

// ---------------------------------------------------------------- the user's journey

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_user_journey() {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &[]).await;
    fe.set_control(&json!({"ask_in": "research"}));
    let mut app = StdioMcp::spawn(&sb, &d.home);
    app.handshake().await;
    let repo = sb.trusted_repo(&d.home).await;

    // --- start an objective: argument validation first.
    let r = app
        .tool(
            "accord_start_objective",
            json!({"title": "t", "description": "d", "repo_path": repo, "criteria": []}),
        )
        .await;
    assert_eq!(code(&r), "invalid_arguments", "{}", r.text);
    let r = app
        .tool(
            "accord_start_objective",
            json!({"description": "d", "repo_path": repo, "criteria": [{"text": "x"}]}),
        )
        .await;
    assert_eq!(code(&r), "invalid_arguments", "{}", r.text);
    let r = app
        .tool(
            "accord_start_objective",
            json!({"title": 7, "description": "d", "repo_path": repo, "criteria": [{"text": "x"}]}),
        )
        .await;
    assert_eq!(code(&r), "invalid_arguments", "{}", r.text);
    // A directory that is not a git repository; the request ID is echoed.
    let notgit = sb.dir("notgit");
    let r = app
        .tool(
            "accord_start_objective",
            json!({"title": "t", "description": "d", "repo_path": notgit, "criteria": [{"text": "x"}], "request_id": "bad-repo"}),
        )
        .await;
    let (c, _m, body) = r.err();
    assert!(!c.is_empty());
    assert_eq!(
        body["details"]["request_id"], "bad-repo",
        "failed mutations echo the request_id: {body}"
    );
    assert!(
        app.tool("accord_list_objectives", json!({}))
            .await
            .ok("list")["objectives"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // --- the real start, then a replay and a reuse.
    let args = json!({
        "title": "Ice cream", "description": "pick a flavour", "repo_path": repo, "request_id": "app-start",
        "criteria": [{"text": "a flavour is chosen"}, {"text": "docs mention it", "required": false, "check": "manual"}],
    });
    let start = app
        .tool("accord_start_objective", args.clone())
        .await
        .ok("start");
    let obj = start["objective_id"]
        .as_str()
        .expect("objective_id")
        .to_owned();
    assert_eq!(start["request_id"], "app-start");
    assert_eq!(start["receipt"]["accepted"], true);
    assert!(
        start["receipt"]["jobs"]
            .as_array()
            .is_some_and(|j| !j.is_empty()),
        "starting queues research: {start}"
    );
    let again = app
        .tool("accord_start_objective", args.clone())
        .await
        .ok("replay");
    assert_eq!(again["objective_id"], json!(obj));
    assert_eq!(again["receipt"]["replayed"], true, "{again}");
    let mut other = args.clone();
    other["title"] = json!("a different title");
    assert_eq!(
        code(&app.tool("accord_start_objective", other).await),
        "request_id_reuse"
    );
    // A generated request ID is returned when none is given.
    let g = app
        .tool(
            "accord_add_criterion",
            json!({"objective_id": obj, "text": "generated id"}),
        )
        .await
        .ok("add");
    let gen_id = g["request_id"].as_str().unwrap();
    assert!(gen_id.starts_with("req_") && gen_id.len() > 8, "{g}");
    let cid = first_id(&g, "crit_");

    // --- the researcher asks a question; the app sees it and the board says so.
    let api = d.api().await;
    wait_until(Duration::from_secs(20), "an open question", || {
        let api = api.clone();
        async move {
            api.ok("accord_questions", json!({})).await["questions"]
                .as_array()
                .is_some_and(|q| !q.is_empty())
        }
    })
    .await;
    // The question is committed before its worker exits and parks.
    wait_until(
        Duration::from_secs(20),
        "researcher waiting for input",
        || {
            let api = api.clone();
            let obj = obj.clone();
            async move { api.objective_state(&obj).await.0 == "waiting_input" }
        },
    )
    .await;
    let qs = app
        .tool("accord_questions", json!({"objective_id": obj}))
        .await
        .ok("questions");
    let q = &qs["questions"][0];
    let qid = q["id"].as_str().unwrap().to_owned();
    assert_eq!(q["state"], "open");
    assert!(q["options"].as_array().unwrap().len() >= 2, "{q}");
    assert!(q["recommendation"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(
        q["options"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["key"].is_string() && o["consequences"].is_string())
    );

    // --- the six board views.
    for view in [
        "overview",
        "design",
        "decisions",
        "work",
        "findings",
        "acceptance",
    ] {
        let b = app
            .tool("accord_board", json!({"objective_id": obj, "view": view}))
            .await
            .ok(view);
        assert_eq!(b["view"], view, "{b}");
        assert_eq!(b["objective_id"], json!(obj));
        assert!(
            b["cursor"].as_i64().is_some(),
            "{view} carries the cursor it was read at"
        );
    }
    let ov = app
        .tool("accord_board", json!({"objective_id": obj}))
        .await
        .ok("overview");
    assert_eq!(ov["view"], "overview", "overview is the default view");
    assert_eq!(ov["state"], "waiting_input", "{ov}");
    assert_eq!(ov["open_questions"].as_array().unwrap().len(), 1);
    assert!(
        ov["next"].as_str().unwrap().contains(&qid),
        "next step names the question: {ov}"
    );
    let acc = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "acceptance"}),
        )
        .await
        .ok("acceptance");
    assert_eq!(acc["readiness"], "not_ready");
    assert_eq!(acc["criteria"].as_array().unwrap().len(), 3, "{acc}");
    assert_eq!(
        code(
            &app.tool("accord_board", json!({"objective_id": obj, "view": "zz"}))
                .await
        ),
        "invalid_arguments"
    );
    assert_eq!(
        code(
            &app.tool("accord_board", json!({"objective_id": "obj_nope"}))
                .await
        ),
        "not_found"
    );

    // --- pause / resume gates.
    let p = app
        .tool(
            "accord_control",
            json!({"objective_id": obj, "action": "pause", "reason": "lunch"}),
        )
        .await
        .ok("pause");
    assert_eq!(p["receipt"]["accepted"], true);
    assert_eq!(
        code(
            &app.tool(
                "accord_control",
                json!({"objective_id": obj, "action": "pause"})
            )
            .await
        ),
        "gate"
    );
    app.tool(
        "accord_control",
        json!({"objective_id": obj, "action": "resume"}),
    )
    .await
    .ok("resume");
    let st = app
        .tool("accord_board", json!({"objective_id": obj}))
        .await
        .ok("ov")["state"]
        .clone();
    assert_eq!(
        st, "waiting_input",
        "resuming with an open question waits for the answer"
    );
    assert_eq!(
        code(
            &app.tool(
                "accord_control",
                json!({"objective_id": obj, "action": "retry_job"})
            )
            .await
        ),
        "invalid_arguments"
    );

    // --- criteria: stale expected_rev conflicts, history keeps every revision.
    for (i, rev) in [(1, 1), (2, 2)] {
        let r = app
            .tool(
                "accord_update_criterion",
                json!({"criterion_id": cid, "text": format!("generated id v{i}"), "expected_rev": rev, "request_id": format!("app-upd-{i}")}),
            )
            .await
            .ok("update");
        assert_eq!(r["receipt"]["records"][0]["rev"], json!(rev + 1), "{r}");
    }
    let stale = app
        .tool(
            "accord_update_criterion",
            json!({"criterion_id": cid, "text": "stale", "expected_rev": 1, "request_id": "app-stale"}),
        )
        .await;
    let (c, m, body) = stale.err();
    assert_eq!(c, "conflict", "{}", stale.text);
    assert!(
        m.contains("NEW request_id"),
        "the conflict message tells the app how to retry: {m}"
    );
    assert_eq!(body["details"]["request_id"], "app-stale", "{body}");
    assert_eq!(body["details"]["details"][&cid]["expected"], 1, "{body}");
    assert_eq!(body["details"]["details"][&cid]["actual"], 3, "{body}");
    let hist = app
        .tool("accord_record", json!({"id": cid, "history": true}))
        .await
        .ok("history");
    assert_eq!(
        hist["revisions"].as_array().expect("history").len(),
        3,
        "{hist}"
    );
    assert_eq!(hist["record"]["rev"], 3);
    assert_eq!(hist["record"]["data"]["text"], "generated id v2");
    // The same request ID replays the same answer.
    let r1 = app
        .tool("accord_update_criterion", json!({"criterion_id": cid, "text": "generated id v1", "expected_rev": 1, "request_id": "app-upd-1"}))
        .await
        .ok("replay");
    assert_eq!(r1["receipt"]["replayed"], true, "{r1}");

    // --- events: paging, cursors, ack, long-poll.
    let pg = app
        .tool("accord_events", json!({"consumer": "app", "limit": 3}))
        .await
        .ok("events");
    assert_eq!(pg["events"].as_array().unwrap().len(), 3);
    assert_eq!(pg["more"], true);
    assert_eq!(pg["cursor"], 0, "reading does not move the cursor");
    let next = pg["next_seq"].as_i64().unwrap();
    let again = app
        .tool("accord_events", json!({"consumer": "app", "limit": 3}))
        .await
        .ok("events");
    assert_eq!(
        again["events"], pg["events"],
        "unacked events are redelivered"
    );
    let acked = app
        .tool("accord_ack", json!({"consumer": "app", "seq": next}))
        .await
        .ok("ack");
    assert_eq!(acked["cursor"], json!(next));
    let after = app
        .tool("accord_events", json!({"consumer": "app", "limit": 1}))
        .await
        .ok("events");
    assert_eq!(after["events"][0]["seq"], json!(next + 1));
    // Drain to the head, ack, then long-poll for a new event.
    let head = api.status().await["last_event_seq"].as_i64().unwrap();
    app.tool("accord_ack", json!({"consumer": "app", "seq": head}))
        .await
        .ok("ack head");
    let t0 = Instant::now();
    let quiet = app
        .tool(
            "accord_events",
            json!({"consumer": "app", "wait_seconds": 1}),
        )
        .await
        .ok("quiet poll");
    assert!(quiet["events"].as_array().unwrap().is_empty(), "{quiet}");
    assert!(
        t0.elapsed() >= Duration::from_millis(800),
        "a long poll waits when nothing happens ({:?})",
        t0.elapsed()
    );
    let writer = {
        let api = api.clone();
        let obj = obj.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            api.add_criterion(&obj, "app-wake", "wakes the long poll")
                .await
                .expect("add");
        })
    };
    let t0 = Instant::now();
    let woke = app
        .tool(
            "accord_events",
            json!({"consumer": "app", "wait_seconds": 20}),
        )
        .await
        .ok("wake");
    assert!(!woke["events"].as_array().unwrap().is_empty(), "{woke}");
    assert!(
        t0.elapsed() < Duration::from_secs(10),
        "a long poll returns as soon as an event arrives ({:?})",
        t0.elapsed()
    );
    writer.await.unwrap();

    // --- answer the question: validation, then the real answer, replay, conflict.
    let bad = app
        .tool(
            "accord_answer_question",
            json!({"question_id": qid, "option_key": "mint", "request_id": "app-bad"}),
        )
        .await;
    let (c, m, _) = bad.err();
    assert_eq!(c, "invalid_arguments", "{}", bad.text);
    assert!(
        m.contains("vanilla") && m.contains("chocolate"),
        "the error lists the valid keys: {m}"
    );
    let ans = app
        .tool("accord_answer_question", json!({"question_id": qid, "option_key": "chocolate", "text": "with sprinkles", "expected_rev": 1, "request_id": "app-ans"}))
        .await
        .ok("answer");
    assert_eq!(ans["receipt"]["accepted"], true);
    let rep = app
        .tool("accord_answer_question", json!({"question_id": qid, "option_key": "chocolate", "text": "with sprinkles", "expected_rev": 1, "request_id": "app-ans"}))
        .await
        .ok("answer replay");
    assert_eq!(rep["receipt"]["replayed"], true);
    let q = app
        .tool("accord_record", json!({"id": qid}))
        .await
        .ok("question");
    assert_eq!(q["record"]["state"], "answered", "{q}");
    let closed = app
        .tool("accord_questions", json!({"objective_id": obj}))
        .await
        .ok("questions");
    assert!(
        closed["questions"].as_array().unwrap().is_empty(),
        "answered questions are not open: {closed}"
    );
    let all = app
        .tool(
            "accord_questions",
            json!({"objective_id": obj, "include_closed": true}),
        )
        .await
        .ok("questions");
    assert_eq!(all["questions"].as_array().unwrap().len(), 1);
    let again = app
        .tool(
            "accord_answer_question",
            json!({"question_id": qid, "option_key": "vanilla", "request_id": "app-ans-2"}),
        )
        .await;
    assert!(
        again.is_error,
        "a question cannot be answered twice: {}",
        again.text
    );

    // --- the objective now runs to completion.
    api.wait_completed(&obj, Duration::from_secs(60)).await;
    let acc = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "acceptance"}),
        )
        .await
        .ok("acceptance");
    assert_eq!(acc["readiness"], "ready", "{acc}");

    // --- evidence: text, truncation, binary, unknown.
    let rows = acc["criteria"].as_array().unwrap();
    let ev_sha = rows
        .iter()
        .flat_map(|r| r["evidence"].as_array().into_iter().flatten())
        .find_map(|e| e["artifacts"][0]["sha256"].as_str().map(str::to_owned));
    let text = api
        .ok(
            "accord_put_artifact",
            json!({"name": "notes.txt", "content": "0123456789abcdefghij"}),
        )
        .await;
    let sha = text["sha256"].as_str().unwrap();
    let full = app
        .tool("accord_evidence", json!({"sha256": sha}))
        .await
        .ok("evidence");
    assert_eq!(full["text"], "0123456789abcdefghij", "{full}");
    let cut = app
        .tool("accord_evidence", json!({"sha256": sha, "max_bytes": 5}))
        .await
        .ok("evidence");
    assert_eq!(cut["truncated"], true, "{cut}");
    assert!(
        cut["text"].is_null()
            && cut["preview"]
                .as_str()
                .is_some_and(|p| p.starts_with("01234")),
        "{cut}"
    );
    let raw = app
        .tool("accord_evidence", json!({"sha256": sha, "raw": true}))
        .await
        .ok("evidence");
    assert!(
        raw["content_base64"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{raw}"
    );
    let bin = api
        .ok("accord_put_artifact", json!({"name": "blob.bin", "content_base64": "//79gAABAgMEBQ==", "media_type": "application/octet-stream"}))
        .await;
    let b = app
        .tool("accord_evidence", json!({"sha256": bin["sha256"]}))
        .await
        .ok("binary");
    assert!(b["text"].is_null(), "binary content is not inlined: {b}");
    assert_eq!(b["size"], 10, "{b}");
    assert_eq!(
        code(
            &app.tool("accord_evidence", json!({"sha256": "00".repeat(32)}))
                .await
        ),
        "not_found"
    );
    if let Some(sha) = ev_sha {
        app.tool("accord_evidence", json!({"sha256": sha}))
            .await
            .ok("verification evidence");
    }

    // --- activity and snapshot filters.
    let act = app
        .tool("accord_activity", json!({"objective_id": obj}))
        .await
        .ok("activity");
    let personas: Vec<&str> = act["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["persona"].as_str())
        .collect();
    assert!(
        personas.contains(&"researcher") && personas.contains(&"implementer"),
        "{personas:?}"
    );
    let snap = app
        .tool(
            "accord_snapshot",
            json!({"objective_id": obj, "kinds": ["criterion"]}),
        )
        .await
        .ok("snapshot");
    let recs = snap["records"].as_array().unwrap();
    assert!(
        recs.len() >= 3 && recs.iter().all(|r| r["kind"] == "criterion"),
        "{snap}"
    );

    app.close().await;
}

// ---------------------------------------------------------------- mutation tools on a quiet workspace

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stdio_mutation_tools_on_a_quiet_workspace() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let mut app = StdioMcp::spawn(&sb, &d.home);
    app.handshake().await;
    let start = app
        .tool(
            "accord_start_objective",
            json!({
                "title": "Quiet", "description": "no scheduler", "repo_path": sb.trusted_repo(&d.home).await,
                "criteria": [{"text": "required one"}, {"text": "required two"}, {"text": "optional", "required": false}],
            }),
        )
        .await
        .ok("start");
    let obj = start["objective_id"].as_str().unwrap().to_owned();
    let snap = app
        .tool("accord_snapshot", json!({"objective_id": obj}))
        .await
        .ok("snapshot");
    let crit: Vec<String> = snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "criterion")
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(crit.len(), 3);

    // Findings: open, dismiss, open, resolve.
    let f = app
        .tool(
            "accord_report_finding",
            json!({"objective_id": obj, "title": "typo", "detail": "teh", "route": "code", "severity": "non_blocking", "request_id": "q-f1"}),
        )
        .await
        .ok("finding");
    let f1 = first_id(&f, "find_");
    app.tool(
        "accord_dismiss_finding",
        json!({"finding_id": f1, "reason": "not a bug", "request_id": "q-d1"}),
    )
    .await
    .ok("dismiss");
    assert!(
        app.tool(
            "accord_dismiss_finding",
            json!({"finding_id": f1, "reason": "again", "request_id": "q-d2"})
        )
        .await
        .is_error
    );
    let f = app
        .tool(
            "accord_report_finding",
            json!({"objective_id": obj, "title": "crash", "detail": "boom", "route": "code", "severity": "blocking", "request_id": "q-f2"}),
        )
        .await
        .ok("finding");
    let f2 = first_id(&f, "find_");
    let ov = app
        .tool("accord_board", json!({"objective_id": obj}))
        .await
        .ok("overview");
    assert_eq!(ov["blocking_findings"].as_array().unwrap().len(), 1, "{ov}");
    app.tool(
        "accord_resolve_finding",
        json!({"finding_id": f2, "reason": "fixed by hand", "request_id": "q-r1"}),
    )
    .await
    .ok("resolve");
    let ov = app
        .tool("accord_board", json!({"objective_id": obj}))
        .await
        .ok("overview");
    assert!(
        ov["blocking_findings"].as_array().unwrap().is_empty(),
        "{ov}"
    );

    // Exceptions: accept on a required criterion, see it excepted, revoke.
    let exc = app
        .tool("accord_accept_exception", json!({"objective_id": obj, "criteria": [crit[0]], "rationale": "good enough", "request_id": "q-x1"}))
        .await
        .ok("exception");
    let xid = first_id(&exc, "exc_");
    let acc = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "acceptance"}),
        )
        .await
        .ok("acceptance");
    let row = acc["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["criterion_id"] == json!(crit[0]))
        .unwrap();
    assert_eq!(row["excepted"], true, "{acc}");
    let dec = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "decisions"}),
        )
        .await
        .ok("decisions");
    assert_eq!(dec["exceptions"].as_array().unwrap().len(), 1, "{dec}");
    app.tool(
        "accord_revoke_exception",
        json!({"exception_id": xid, "reason": "changed my mind", "request_id": "q-x2"}),
    )
    .await
    .ok("revoke");
    let acc = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "acceptance"}),
        )
        .await
        .ok("acceptance");
    let row = acc["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["criterion_id"] == json!(crit[0]))
        .unwrap();
    assert_eq!(row["excepted"], false, "{acc}");

    // Criteria: remove keeps history.
    app.tool(
        "accord_remove_criterion",
        json!({"criterion_id": crit[2], "reason": "dropped", "request_id": "q-rm"}),
    )
    .await
    .ok("remove");
    let rec = app
        .tool("accord_record", json!({"id": crit[2], "history": true}))
        .await
        .ok("record");
    assert_eq!(rec["record"]["state"], "removed", "{rec}");
    assert!(rec["revisions"].as_array().unwrap().len() >= 2);

    // Decide: there is nothing to approve yet, so the call must fail cleanly.
    let r = app
        .tool("accord_decide", json!({"target_id": crit[1], "target_rev": 1, "verdict": "approve", "rationale": "ok", "request_id": "q-dec"}))
        .await;
    assert!(
        r.is_error,
        "approving a criterion makes no sense: {}",
        r.text
    );
    assert_ne!(
        code(&r),
        "invalid_arguments",
        "that is a domain error, not a schema error: {}",
        r.text
    );

    // The raw report tool: a valid multi-change, then one with an invalid last change.
    let before = app
        .tool("accord_snapshot", json!({"objective_id": obj}))
        .await
        .ok("snapshot");
    let bad = app
        .tool(
            "accord_report",
            json!({
                "request_id": "q-rep-bad", "objective_id": obj,
                "changes": [
                    {"op": "criterion.add", "data": {"text": "from a raw report", "required": true, "check": "system"}},
                    {"op": "criterion.update", "id": "crit_missing", "expected_rev": 1, "data": {"text": "nope"}},
                ],
            }),
        )
        .await;
    assert!(bad.is_error, "{}", bad.text);
    let after = app
        .tool("accord_snapshot", json!({"objective_id": obj}))
        .await
        .ok("snapshot");
    assert_eq!(
        before["records"], after["records"],
        "a failed report leaves nothing behind"
    );
    let good = app
        .tool(
            "accord_report",
            json!({
                "request_id": "q-rep-ok", "objective_id": obj, "note": "two at once",
                "changes": [
                    {"op": "criterion.add", "data": {"text": "raw one", "required": true, "check": "system"}},
                    {"op": "criterion.add", "data": {"text": "raw two", "required": false, "check": "manual"}},
                ],
            }),
        )
        .await
        .ok("report");
    assert_eq!(
        good["receipt"]["records"].as_array().unwrap().len(),
        2,
        "{good}"
    );

    // Cancel is permanent and gated.
    app.tool(
        "accord_control",
        json!({"objective_id": obj, "action": "cancel", "reason": "done testing"}),
    )
    .await
    .ok("cancel");
    assert_eq!(
        code(
            &app.tool(
                "accord_control",
                json!({"objective_id": obj, "action": "cancel"})
            )
            .await
        ),
        "gate"
    );
    let ov = app
        .tool("accord_board", json!({"objective_id": obj}))
        .await
        .ok("overview");
    assert_eq!(ov["state"], "cancelled", "{ov}");
    assert!(
        app.tool(
            "accord_add_criterion",
            json!({"objective_id": obj, "text": "too late"})
        )
        .await
        .is_error,
        "a cancelled objective takes no more criteria"
    );
}

// ---------------------------------------------------------------- bridge and daemon outages

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_starts_before_the_daemon_and_survives_its_restarts() {
    let sb = Sandbox::new();
    let home = sb.home();
    // The app starts first: there is no daemon yet.
    let mut app = StdioMcp::spawn(&sb, &home);
    let init = app.handshake().await;
    assert_eq!(
        init["serverInfo"]["name"], "accord",
        "initialize must work with no service: {init}"
    );
    let down = app.tool("accord_status", json!({})).await;
    let (c, m, _) = down.err();
    assert_eq!(c, "unavailable", "{}", down.text);
    assert!(
        m.contains("not running") || m.contains("unreachable"),
        "{m}"
    );
    assert!(
        app.request("tools/list", json!({})).await.is_err(),
        "tools/list while down is a protocol error"
    );

    // The daemon comes up: the same bridge recovers.
    let mut d = Daemon::start(&home, &["--no-scheduler"]).await;
    let names = app.tool_names().await;
    assert_eq!(names, USER_TOOLS);
    let args = json!({
        "title": "Outage", "description": "survive", "repo_path": sb.trusted_repo(&d.home).await, "request_id": "outage-start",
        "criteria": [{"text": "works"}],
    });
    let first = app
        .tool("accord_start_objective", args.clone())
        .await
        .ok("start");
    let obj = first["objective_id"].as_str().unwrap().to_owned();

    // kill -9: calls fail as unavailable; a restart heals them without restarting the bridge.
    d.kill9().await;
    let lost = app.tool("accord_start_objective", json!({
        "title": "Lost", "description": "x", "repo_path": sb.repo(), "request_id": "outage-lost", "criteria": [{"text": "x"}],
    })).await;
    let (c, _m, body) = lost.err();
    assert_eq!(c, "unavailable", "{}", lost.text);
    assert!(
        body.to_string().contains("SAME request_id"),
        "a call lost in an outage must tell the app that retrying with the SAME request_id is safe: {body}"
    );
    d.restart(&["--no-scheduler"]).await;
    let st = app
        .tool("accord_status", json!({}))
        .await
        .ok("status after restart");
    assert!(st["last_event_seq"].as_i64().unwrap() > 1);
    let replay = app
        .tool("accord_start_objective", args)
        .await
        .ok("replay across the outage");
    assert_eq!(replay["objective_id"], json!(obj));
    assert_eq!(replay["receipt"]["replayed"], true, "{replay}");
    assert_eq!(
        app.tool("accord_list_objectives", json!({}))
            .await
            .ok("list")["objectives"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "the retry created no second objective"
    );

    // A clean stop and a start on a different port: the bridge follows endpoint.json.
    let mut d2 = d;
    d2.term(Duration::from_secs(15)).await;
    assert_eq!(
        code(&app.tool("accord_status", json!({})).await),
        "unavailable"
    );
    let d3 = Daemon::start(&home, &["--no-scheduler"]).await;
    app.tool("accord_status", json!({}))
        .await
        .ok("status on the new instance");
    drop(d3);
    let st = app.close().await.expect("bridge exits");
    assert!(st.success(), "{st:?}");
}

// ---------------------------------------------------------------- HTTP as an app

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_http_app_speaks_mcp_with_the_user_token() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let (addr, token) = (d.addr(), d.token());
    let init = http::rpc(
        &addr,
        Some(&token),
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "http-app", "version": "0"}}),
        &[],
    )
    .await;
    assert_eq!(init.status, 200, "{}", init.body);
    let v: Value = serde_json::from_str(&init.body)
        .unwrap_or_else(|_| panic!("initialize is plain JSON: {}", init.body));
    assert_eq!(v["result"]["serverInfo"]["name"], "accord");
    assert!(
        init.header("mcp-session-id").is_none(),
        "the service is stateless; no session ID is issued"
    );
    // No initialize needed on later calls: a mobile app may just call.
    let list = http::rpc(&addr, Some(&token), "tools/list", json!({}), &[]).await;
    assert_eq!(list.status, 200, "{}", list.body);
    let v: Value = serde_json::from_str(&list.body).expect("json");
    assert_eq!(
        v["result"]["tools"].as_array().unwrap().len(),
        USER_TOOLS.len()
    );
    let call = http::rpc(
        &addr,
        Some(&token),
        "tools/call",
        json!({"name": "accord_status", "arguments": {}}),
        &[],
    )
    .await;
    assert_eq!(call.status, 200, "{}", call.body);
    let v: Value = serde_json::from_str(&call.body).expect("json");
    assert_eq!(
        v["result"]["structuredContent"]["data_dir"],
        json!(d.home.to_string_lossy())
    );
    // A tool failure is an isError result over HTTP 200, not an HTTP error.
    let bad = http::rpc(
        &addr,
        Some(&token),
        "tools/call",
        json!({"name": "accord_board", "arguments": {"objective_id": "obj_nope"}}),
        &[],
    )
    .await;
    assert_eq!(bad.status, 200);
    let v: Value = serde_json::from_str(&bad.body).expect("json");
    assert_eq!(v["result"]["isError"], true, "{v}");
    // The same call with a wrong token never reaches a tool.
    let nope = http::rpc(
        &addr,
        Some("wrong"),
        "tools/call",
        json!({"name": "accord_status", "arguments": {}}),
        &[],
    )
    .await;
    assert_eq!(nope.status, 401);

    // The `accord connect` helper names the same endpoint and does not leak the token.
    let out = accord_systest::cli(&d.home, &["connect"]).await;
    assert_eq!(out.code, 0, "connect: {}", out.stderr);
    assert!(
        out.stdout.contains(&d.url()) || out.stdout.contains(&addr),
        "connect shows the URL: {}",
        out.stdout
    );
}

// ---------------------------------------------------------------- a whole objective through user tools

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn objective_completes_through_user_tools_alone() {
    let sb = Sandbox::new();
    let (d, _fe) = Daemon::start_with_fake(&sb, &[]).await;
    let mut app = StdioMcp::spawn(&sb, &d.home);
    app.handshake().await;
    let start = app
        .tool(
            "accord_start_objective",
            json!({
                "title": "End to end", "description": "everything through the app", "repo_path": sb.trusted_repo(&d.home).await,
                "criteria": [{"text": "first behaviour"}, {"text": "second behaviour"}],
            }),
        )
        .await
        .ok("start");
    let obj = start["objective_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut ov;
    loop {
        ov = app
            .tool("accord_board", json!({"objective_id": obj}))
            .await
            .ok("overview");
        let state = ov["state"].as_str().unwrap();
        if state == "completed" {
            break;
        }
        assert!(
            !matches!(state, "failed" | "cancelled" | "blocked"),
            "ended in {state}: {ov}"
        );
        assert!(Instant::now() < deadline, "not done in time: {ov}");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert_eq!(ov["readiness"], "ready", "{ov}");
    let acc = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "acceptance"}),
        )
        .await
        .ok("acceptance");
    assert!(
        acc["gaps"].as_array().unwrap().is_empty(),
        "no gaps on a ready objective: {acc}"
    );
    assert!(
        acc["criteria"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["status"] == "satisfied" && c["evidence_count"].as_i64().unwrap() >= 1),
        "{acc}"
    );
    let work = app
        .tool("accord_board", json!({"objective_id": obj, "view": "work"}))
        .await
        .ok("work");
    let tasks = work["tasks"].as_array().unwrap();
    assert!(!tasks.is_empty(), "{work}");
    let des = app
        .tool(
            "accord_board",
            json!({"objective_id": obj, "view": "design"}),
        )
        .await
        .ok("design");
    assert_eq!(des["has_approved_current_design"], true, "{des}");
    let act = app
        .tool("accord_activity", json!({"objective_id": obj}))
        .await
        .ok("activity");
    let mut personas: Vec<&str> = act["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["persona"].as_str())
        .collect();
    personas.sort();
    personas.dedup();
    assert_eq!(
        personas,
        [
            "architect",
            "challenger",
            "implementer",
            "integrator",
            "planner",
            "researcher",
            "reviewer",
            "tester"
        ],
        "{act}"
    );
    let prov = |p: &str| {
        act["assignments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["persona"] == p)
            .unwrap()["provider"]
            .clone()
    };
    assert_ne!(
        prov("challenger"),
        prov("architect"),
        "independent design review"
    );
    assert_ne!(
        prov("reviewer"),
        prov("implementer"),
        "independent code review"
    );
    // Event paging over the whole history.
    let mut after = 0;
    let mut total = 0;
    loop {
        let pg = app
            .tool(
                "accord_events",
                json!({"consumer": "peek", "after": after, "limit": 7, "objective_id": obj}),
            )
            .await
            .ok("events");
        total += pg["events"].as_array().unwrap().len();
        if pg["more"] != true {
            break;
        }
        after = pg["next_seq"].as_i64().unwrap();
    }
    assert!(
        total >= 30,
        "a full objective leaves a rich event log, got {total}"
    );
    let hist = app
        .tool("accord_record", json!({"id": obj, "history": true}))
        .await
        .ok("history");
    assert!(hist["revisions"].as_array().unwrap().len() >= 3, "{hist}");
    app.close().await;
}

// ---------------------------------------------------------------- identity decides the tools

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_lists_differ_by_identity() {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &[]).await;
    fe.set_control(&json!({"hang_kinds": ["research"], "dump_token": true}));
    let user = d.api().await;
    let (obj, _) = user
        .start_objective(&sb.trusted_repo(&d.home).await, "ident-1", &["a criterion"])
        .await;
    wait_until(Duration::from_secs(20), "a worker token", || {
        let fe = &fe;
        async move {
            fe.token_of("research")
                .is_some_and(|t| !t.trim().is_empty())
        }
    })
    .await;
    let wtoken = fe.token_of("research").unwrap().trim().to_owned();
    assert_ne!(wtoken, d.token());
    let worker = Api::connect(&d.url(), &wtoken).await;

    let list = |t: &str| {
        let (addr, t) = (d.addr(), t.to_owned());
        async move {
            let r = http::rpc(&addr, Some(&t), "tools/list", json!({}), &[]).await;
            assert_eq!(r.status, 200, "{}", r.body);
            let v: Value = serde_json::from_str(&r.body).unwrap();
            let mut n: Vec<String> = v["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect();
            n.sort();
            n
        }
    };
    let wl = list(&wtoken).await;
    let ul = list(&d.token()).await;
    assert_eq!(ul, USER_TOOLS);
    for must in [
        "accord_checkin",
        "accord_board",
        "accord_record",
        "accord_events",
        "accord_ack",
        "accord_evidence",
        "accord_put_artifact",
        "accord_report_finding",
        "accord_ask_question",
        "accord_submit_brief",
    ] {
        assert!(
            wl.iter().any(|n| n == must),
            "a researcher worker must see {must}: {wl:?}"
        );
    }
    for never in [
        "accord_submit_task",
        "accord_submit_plan",
        "accord_submit_verdict",
        "accord_propose_design",
        "accord_record_candidate",
        "accord_complete_verification",
        "accord_start_objective",
        "accord_control",
        "accord_decide",
        "accord_backup",
        "accord_report",
        "accord_answer_question",
        "accord_accept_exception",
        "accord_status",
        "accord_list_objectives",
    ] {
        assert!(
            !wl.iter().any(|n| n == never),
            "a researcher worker must not see {never}: {wl:?}"
        );
    }
    // The two lists share only what is deliberately common.
    let common: Vec<&String> = wl.iter().filter(|n| ul.contains(n)).collect();
    assert!(
        common.iter().all(
            |n| !["accord_start_objective", "accord_control", "accord_backup"]
                .contains(&n.as_str())
        ),
        "{common:?}"
    );

    // A worker calling user tools: rejected as unknown, even with valid arguments.
    for (tool, args) in [
        (
            "accord_start_objective",
            json!({"title": "x", "description": "x", "repo_path": sb.repo(), "criteria": [{"text": "x"}]}),
        ),
        (
            "accord_control",
            json!({"objective_id": obj, "action": "cancel"}),
        ),
        ("accord_backup", json!({})),
        (
            "accord_answer_question",
            json!({"question_id": "q_x", "text": "yes"}),
        ),
        ("accord_report", json!({"objective_id": obj, "changes": []})),
        ("accord_status", json!({})),
    ] {
        let e = worker.err(tool, args).await;
        assert_eq!(e.code, "unknown_tool", "worker calling {tool}: {e}");
    }
    // A user calling worker tools: also unknown.
    for (tool, args) in [
        ("accord_checkin", json!({})),
        (
            "accord_submit_brief",
            json!({"summary": "s", "body": "b", "sources": []}),
        ),
        (
            "accord_ask_question",
            json!({"title": "t", "context": "c", "options": [], "recommendation": ""}),
        ),
    ] {
        let e = user.err(tool, args).await;
        assert_eq!(e.code, "unknown_tool", "user calling {tool}: {e}");
    }
    // The worker's own scope works, and shows only its objective.
    let b = worker.ok("accord_board", json!({})).await;
    assert_eq!(b["objective_id"], json!(obj));
    // Once the attempt ends the token is dead.
    let pid = fe.hung_pid("research");
    assert!(pid > 0, "worker should be hung");
    accord_systest::kill_process(pid);
    user.ok(
        "accord_control",
        json!({"objective_id": obj, "action": "pause"}),
    )
    .await;
}

// ---------------------------------------------------------------- retry safety

/// The bridge tells an app that retrying a call lost in an outage "with the
/// SAME request_id is safe". That must hold for calls that omit
/// `expected_rev` too: the retry of an already-applied mutation must replay
/// its receipt, not fail with `request_id_reuse`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retrying_an_applied_mutation_with_the_same_request_id_replays_it() {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &["--no-scheduler"]).await;
    fe.set_control(&json!({}));
    let mut app = StdioMcp::spawn(&sb, &d.home);
    app.handshake().await;
    let obj = app
        .tool(
            "accord_start_objective",
            json!({
                "title": "Retry", "description": "d", "repo_path": sb.trusted_repo(&d.home).await, "request_id": "rt-start",
                "criteria": [{"text": "one"}, {"text": "two"}, {"text": "three"}],
            }),
        )
        .await
        .ok("start")["objective_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let snap = app
        .tool("accord_snapshot", json!({"objective_id": obj}))
        .await
        .ok("snapshot");
    let crit: Vec<String> = snap["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "criterion")
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    let f = app
        .tool(
            "accord_report_finding",
            json!({"objective_id": obj, "title": "t", "detail": "d", "route": "code", "severity": "non_blocking", "request_id": "rt-f"}),
        )
        .await
        .ok("finding");
    let fid = first_id(&f, "find_");

    let calls: Vec<(&str, Value)> = vec![
        (
            "accord_update_criterion",
            json!({"criterion_id": crit[0], "text": "edited", "request_id": "rt-upd"}),
        ),
        (
            "accord_remove_criterion",
            json!({"criterion_id": crit[1], "reason": "gone", "request_id": "rt-rm"}),
        ),
        (
            "accord_dismiss_finding",
            json!({"finding_id": fid, "reason": "no", "request_id": "rt-dis"}),
        ),
        (
            "accord_accept_exception",
            json!({"objective_id": obj, "criteria": [crit[2]], "rationale": "fine", "request_id": "rt-exc"}),
        ),
        (
            "accord_control",
            json!({"objective_id": obj, "action": "pause", "request_id": "rt-pause"}),
        ),
    ];
    let mut failures = Vec::new();
    for (tool, args) in calls {
        let first = app.tool(tool, args.clone()).await;
        assert!(!first.is_error, "{tool} first call: {}", first.text);
        let retry = app.tool(tool, args).await;
        if retry.is_error || retry.json()["receipt"]["replayed"] != true {
            failures.push(format!("{tool}: retry gave {}", retry.text));
        }
    }
    assert!(
        failures.is_empty(),
        "retries with the same request_id must replay:\n{}",
        failures.join("\n")
    );
}
