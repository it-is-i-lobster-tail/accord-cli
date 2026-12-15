//! The Accord tool layer over the real engine and real HTTP.

mod engine_env;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Identity, Job, JobKind, JobState,
    ObservedCommit, ids,
};
use accord_engine::{OutcomeKind, persona};
use accord_mcp::tools::{INVALID_ARGUMENTS, terminal_tools};
use accord_mcp::{Client, codes};
use engine_env::{Claimed, Env, USER_TOKEN};
use serde_json::{Value, json};

const BASE_WORKER: &[&str] = &[
    "accord_checkin",
    "accord_board",
    "accord_record",
    "accord_events",
    "accord_ack",
    "accord_evidence",
    "accord_put_artifact",
    "accord_report_finding",
    "accord_ask_question",
    "accord_request_interface",
    "accord_park",
];

const USER_TOOLS: &[&str] = &[
    "accord_status",
    "accord_list_objectives",
    "accord_board",
    "accord_snapshot",
    "accord_questions",
    "accord_events",
    "accord_ack",
    "accord_record",
    "accord_activity",
    "accord_evidence",
    "accord_start_objective",
    "accord_ask_manager",
    "accord_answer_question",
    "accord_add_criterion",
    "accord_update_criterion",
    "accord_remove_criterion",
    "accord_decide",
    "accord_accept_exception",
    "accord_revoke_exception",
    "accord_report_finding",
    "accord_dismiss_finding",
    "accord_resolve_finding",
    "accord_set_plan",
    "accord_control",
    "accord_backup",
    "accord_put_artifact",
    "accord_report",
];

fn set(names: impl IntoIterator<Item = impl Into<String>>) -> BTreeSet<String> {
    names.into_iter().map(Into::into).collect()
}

fn worker_set(extra: &[&str]) -> BTreeSet<String> {
    set(BASE_WORKER.iter().chain(extra.iter()).copied())
}

async fn names(c: &Client) -> BTreeSet<String> {
    set(c
        .list_tools()
        .await
        .expect("list tools")
        .into_iter()
        .map(|t| t.name))
}

/// A running attempt of a job of `kind` (outside the objective, so the
/// board never sees it) on a fresh assignment of the kind's persona.
fn fake_attempt(env: &Env, obj: &str, kind: JobKind, n: u32) -> (String, Identity) {
    let per = kind.persona();
    let asg_id = format!("asg_fake_{kind}_{n}");
    let token = env
        .eng
        .exec(|tx| {
            let now = tx.now();
            tx.create_assignment(&Assignment {
                id: asg_id.clone(),
                objective_id: obj.into(),
                persona: per,
                subject_id: format!("subject-{n}"),
                agent: String::new(),
                profile: "claude".into(),
                provider: "claude".into(),
                model: String::new(),
                effort: String::new(),
                session_id: String::new(),
                state: AssignmentState::Active,
                attempts: 0,
                cost_usd: 0.0,
                created_at: accord_core::timefmt::GO_ZERO,
            })?;
            let key = format!("fake:{kind}:{n}");
            let job = Job {
                id: ids::job_id(&key),
                objective_id: "fake-objective".into(),
                kind,
                subject_id: format!("subject-{n}"),
                subject_rev: 0,
                round: 0,
                dedupe_key: key,
                assignment_id: asg_id.clone(),
                state: JobState::Running,
                attempts: 1,
                attempt_base: 0,
                abandoned: 0,
                max_attempts: 3,
                not_before: now,
                input: None,
                error: String::new(),
                created_at: now,
                updated_at: now,
            };
            tx.insert_job(&job)?;
            let aid = ids::attempt_id(&job.id, 1);
            tx.create_attempt(&Attempt {
                id: aid.clone(),
                job_id: job.id.clone(),
                n: 1,
                state: AttemptState::Running,
                owner: "inst-1".into(),
                session_id: String::new(),
                request_id: ids::attempt_request_id(&aid),
                lease_expires_at: now + time::Duration::minutes(1),
                started_at: now,
                ended_at: None,
                error: String::new(),
                cost_usd: 0.0,
                log: None,
                token_hash: String::new(),
            })?;
            persona::issue_attempt_token(tx, &aid)
        })
        .expect("fake attempt");
    let who = env.eng.authenticate(Some(&token)).expect("authenticate");
    (token, who)
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_list_per_identity() {
    let env = Env::new().await;
    let user = env.user().await;
    assert_eq!(names(&user).await, set(USER_TOOLS.iter().copied()));
    assert_eq!(
        set(env.backend.tool_names(&Identity::User)),
        set(USER_TOOLS.iter().copied())
    );
    let obj = env.start(&user).await;

    let table: &[(JobKind, &[&str])] = &[
        (JobKind::Research, &["accord_submit_brief"]),
        (JobKind::Design, &["accord_propose_design"]),
        (JobKind::Challenge, &["accord_submit_verdict"]),
        (JobKind::Plan, &["accord_submit_plan"]),
        (JobKind::PlanCheck, &["accord_submit_verdict"]),
        (
            JobKind::Implement,
            &["accord_submit_task", "accord_block_task"],
        ),
        (JobKind::Review, &["accord_submit_verdict"]),
        (JobKind::Integrate, &["accord_record_candidate"]),
        (
            JobKind::Verify,
            &["accord_record_evidence", "accord_complete_verification"],
        ),
    ];
    for (n, (kind, extra)) in table.iter().enumerate() {
        let (token, who) = fake_attempt(&env, &obj, *kind, u32::try_from(n).unwrap_or(0));
        let want = worker_set(extra);
        assert_eq!(set(env.backend.tool_names(&who)), want, "direct, {kind}");
        let c = env.client(&token).await;
        assert_eq!(names(&c).await, want, "over HTTP, {kind}");
        for t in terminal_tools(*kind) {
            assert!(want.contains(*t), "{kind}: terminal {t} visible");
        }
        c.close().await;
    }

    // Every tool has a real object schema and a description.
    for t in user.list_tools().await.expect("list") {
        assert_eq!(t.input_schema["type"], "object", "{}", t.name);
        assert!(t.input_schema["properties"].is_object(), "{}", t.name);
        assert!(t.description.len() > 40, "{}", t.name);
        // retry_job does what `job.retry` accepts: failed or cancelled jobs.
        if t.name == "accord_control" {
            assert!(
                t.description.contains("failed or cancelled"),
                "{}",
                t.description
            );
            assert!(!t.description.contains("escalated"), "{}", t.description);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_tokens_get_401() {
    let env = Env::new().await;
    for tok in [None, Some("nope")] {
        let e = Client::connect(&env.url, tok).await.expect_err("401");
        assert_eq!(e.code, codes::UNAUTHORIZED, "{e:?}");
    }
}

// ---------------------------------------------------------------- the user tools

#[tokio::test(flavor = "multi_thread")]
async fn user_tools_happy_paths() {
    let env = Env::new().await;
    let u = env.user().await;

    let st = Env::call(&u, "accord_status", json!({})).await;
    assert_eq!(st["version"], "test");

    // Start: a generated request ID is echoed.
    let start = Env::call(
        &u,
        "accord_start_objective",
        json!({
            "title": "Add CSV export",
            "description": "d",
            "repo_path": env.repo,
            "criteria": [{"text": "works"}, {"text": "tested", "check": "unit", "required": false}],
            "request_id": "req-start-1",
        }),
    )
    .await;
    assert_eq!(start["request_id"], "req-start-1");
    let obj = start["objective_id"].as_str().expect("obj").to_owned();
    assert!(start["receipt"]["accepted"].as_bool().unwrap_or(false));
    // Retrying the identical call replays.
    let again = Env::call(
        &u,
        "accord_start_objective",
        json!({
            "title": "Add CSV export",
            "description": "d",
            "repo_path": env.repo,
            "criteria": [{"text": "works"}, {"text": "tested", "check": "unit", "required": false}],
            "request_id": "req-start-1",
        }),
    )
    .await;
    assert_eq!(again["receipt"]["replayed"], true);
    assert_eq!(again["objective_id"], obj.as_str());

    let list = Env::call(&u, "accord_list_objectives", json!({})).await;
    assert_eq!(list["objectives"][0]["id"], obj.as_str());
    assert_eq!(list["objectives"][0]["phase"], "research");

    for view in [
        "overview",
        "design",
        "decisions",
        "work",
        "findings",
        "acceptance",
    ] {
        let v = Env::call(
            &u,
            "accord_board",
            json!({"objective_id": obj, "view": view}),
        )
        .await;
        assert_eq!(v["view"], view);
    }
    let snap = Env::call(
        &u,
        "accord_snapshot",
        json!({"objective_id": obj, "kinds": ["criterion"]}),
    )
    .await;
    let crits: Vec<String> = snap["records"]
        .as_array()
        .expect("records")
        .iter()
        .map(|r| r["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(crits.len(), 2);

    let rec = Env::call(&u, "accord_record", json!({"id": obj, "history": true})).await;
    assert_eq!(rec["record"]["kind"], "objective");
    assert!(!rec["revisions"].as_array().expect("revs").is_empty());

    let act = Env::call(&u, "accord_activity", json!({"objective_id": obj})).await;
    assert_eq!(act["jobs"][0]["kind"], "research");

    // Events and ack.
    let page = Env::call(
        &u,
        "accord_events",
        json!({"consumer": "app", "limit": 500}),
    )
    .await;
    let next = page["next_seq"].as_i64().expect("next_seq");
    assert!(next > 0);
    let ack = Env::call(&u, "accord_ack", json!({"consumer": "app", "seq": next})).await;
    assert_eq!(ack["cursor"], next);

    // Criteria.
    let add = Env::call(
        &u,
        "accord_add_criterion",
        json!({"objective_id": obj, "text": "fast", "required": false}),
    )
    .await;
    let new_crit = add["receipt"]["records"][0]["id"]
        .as_str()
        .expect("crit")
        .to_owned();
    let upd = Env::call(
        &u,
        "accord_update_criterion",
        json!({"criterion_id": new_crit, "text": "fast enough"}),
    )
    .await;
    assert!(upd["receipt"]["accepted"].as_bool().unwrap_or(false));
    let r = Env::call(&u, "accord_record", json!({"id": new_crit})).await;
    assert_eq!(r["record"]["data"]["text"], "fast enough");
    assert_eq!(r["record"]["data"]["required"], false);
    Env::call(
        &u,
        "accord_remove_criterion",
        json!({"criterion_id": new_crit, "reason": "not needed"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": new_crit})).await;
    assert_eq!(r["record"]["state"], "removed");

    // Findings.
    let f = Env::call(
        &u,
        "accord_report_finding",
        json!({"objective_id": obj, "title": "typo", "detail": "in README", "route": "code", "severity": "non_blocking"}),
    )
    .await;
    let fid = f["receipt"]["records"][0]["id"]
        .as_str()
        .expect("finding")
        .to_owned();
    Env::call(
        &u,
        "accord_dismiss_finding",
        json!({"finding_id": fid, "reason": "not ours"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": fid})).await;
    assert_eq!(r["record"]["state"], "dismissed");
    let f2 = Env::call(
        &u,
        "accord_report_finding",
        // `detail` is optional for the user: the title alone is enough.
        json!({"objective_id": obj, "title": "slow", "route": "product", "severity": "non_blocking"}),
    )
    .await;
    let fid2 = f2["receipt"]["records"][0]["id"]
        .as_str()
        .expect("f2")
        .to_owned();
    Env::call(
        &u,
        "accord_resolve_finding",
        json!({"finding_id": fid2, "reason": "fixed by hand"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": fid2})).await;
    assert_eq!(r["record"]["state"], "resolved");

    // Exceptions.
    let ex = Env::call(
        &u,
        "accord_accept_exception",
        json!({"objective_id": obj, "criteria": [crits[1]], "rationale": "later"}),
    )
    .await;
    let exid = ex["receipt"]["records"][0]["id"]
        .as_str()
        .expect("exc")
        .to_owned();
    Env::call(
        &u,
        "accord_revoke_exception",
        json!({"exception_id": exid, "reason": "changed my mind"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": exid})).await;
    assert_eq!(r["record"]["state"], "revoked");

    // Artifacts.
    let a = Env::call(
        &u,
        "accord_put_artifact",
        json!({"name": "log.txt", "content": "hello log"}),
    )
    .await;
    let sha = a["sha256"].as_str().expect("sha").to_owned();
    assert_eq!(a["size"], 9);
    let e = Env::call(&u, "accord_evidence", json!({"sha256": sha})).await;
    assert_eq!(e["text"], "hello log");
    assert_eq!(e["name"], "log.txt");
    let e = Env::call(
        &u,
        "accord_evidence",
        json!({"sha256": sha, "max_bytes": 3}),
    )
    .await;
    assert_eq!(e["truncated"], true);
    assert_eq!(e["preview"], "hel");
    let e = Env::call(&u, "accord_evidence", json!({"sha256": sha, "raw": true})).await;
    assert_eq!(e["content_base64"], "aGVsbG8gbG9n");
    let bin = Env::call(
        &u,
        "accord_put_artifact",
        json!({"name": "x.bin", "content_base64": "AAEC/w=="}),
    )
    .await;
    let e = Env::call(&u, "accord_evidence", json!({"sha256": bin["sha256"]})).await;
    assert_eq!(e["binary"], true);

    // Backup.
    let dest = env.dir.path().join("bk1");
    let b = Env::call(
        &u,
        "accord_backup",
        json!({"dest_dir": dest.display().to_string()}),
    )
    .await;
    assert!(b["db_bytes"].as_i64().unwrap_or(0) > 0);

    // Raw report.
    let r = Env::call(
        &u,
        "accord_report",
        json!({"objective_id": obj, "changes": [{"op": "objective.update", "data": {"title": "CSV export v2"}}]}),
    )
    .await;
    assert!(
        r["request_id"]
            .as_str()
            .is_some_and(|s| s.starts_with("req_"))
    );
    let r = Env::call(&u, "accord_record", json!({"id": obj})).await;
    assert_eq!(r["record"]["data"]["title"], "CSV export v2");

    // Pause / resume.
    Env::call(
        &u,
        "accord_control",
        json!({"objective_id": obj, "action": "pause", "reason": "lunch"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": obj})).await;
    assert_eq!(r["record"]["state"], "paused");
    Env::call(
        &u,
        "accord_control",
        json!({"objective_id": obj, "action": "resume"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": obj})).await;
    assert_eq!(r["record"]["state"], "active");

    // A permanently failed job, then retry_job.
    let j = env.queued(&obj)[0].clone();
    let c = env.claim(&j.id);
    env.finish(&c, OutcomeKind::Failed);
    let failed = env.jobs(&obj, Some(JobState::Failed));
    assert_eq!(failed.len(), 1, "{:?}", env.jobs(&obj, None));
    Env::call(
        &u,
        "accord_control",
        json!({"objective_id": obj, "action": "retry_job", "job_id": failed[0].id}),
    )
    .await;
    assert_eq!(env.queued(&obj).len(), 1);

    // A worker question, listed and answered.
    let j = env.queued(&obj)[0].clone();
    let c = env.claim(&j.id);
    let w = env.client(&c.token).await;
    let q = Env::call(
        &w,
        "accord_ask_question",
        json!({
            "title": "Which delimiter?",
            "context": "Excel locales differ.",
            "options": [{"key": "comma", "label": "Comma", "consequences": "standard"},
                        {"key": "semicolon", "label": "Semicolon"}],
            "recommendation": "comma",
        }),
    )
    .await;
    assert_eq!(q["terminal"], false);
    let qs = Env::call(&u, "accord_questions", json!({})).await;
    let open: Vec<&Value> = qs["questions"]
        .as_array()
        .expect("questions")
        .iter()
        .filter(|q| q["title"] == "Which delimiter?")
        .collect();
    assert_eq!(open.len(), 1, "{qs}");
    let qid = open[0]["id"].as_str().expect("qid").to_owned();
    assert_eq!(open[0]["objective_title"], "CSV export v2");
    let bad = u
        .call(
            "accord_answer_question",
            json!({"question_id": qid, "option_key": "tab"}),
        )
        .await
        .expect_err("bad option");
    assert_eq!(bad.code, INVALID_ARGUMENTS);
    Env::call(
        &u,
        "accord_answer_question",
        json!({"question_id": qid, "option_key": "comma"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": qid})).await;
    assert_eq!(r["record"]["state"], "answered");
    let qs = Env::call(
        &u,
        "accord_questions",
        json!({"objective_id": obj, "include_closed": true}),
    )
    .await;
    assert!(!qs["questions"].as_array().expect("qs").is_empty());

    // The researcher finishes; the architect proposes; the user decides on
    // the baseline at its exact revision.
    Env::call(
        &w,
        "accord_submit_brief",
        json!({"summary": "s", "body": "b", "sources": [{"title": "README"}]}),
    )
    .await;
    env.finish(&c, OutcomeKind::Succeeded);
    let j = env.queued(&obj)[0].clone();
    assert_eq!(j.kind, JobKind::Design);
    let c = env.claim(&j.id);
    let w = env.client(&c.token).await;
    Env::call(
        &w,
        "accord_propose_design",
        json!({"sections": [{"key": "overview", "title": "Overview", "body": "b"}], "rationale": "r"}),
    )
    .await;
    env.finish(&c, OutcomeKind::Succeeded);
    let snap = Env::call(
        &u,
        "accord_snapshot",
        json!({"objective_id": obj, "kinds": ["baseline"]}),
    )
    .await;
    let base = &snap["records"][0];
    let (bid, brev) = (
        base["id"].as_str().expect("bid").to_owned(),
        base["rev"].as_i64().expect("rev"),
    );
    let stale = u
        .call(
            "accord_decide",
            json!({"target_id": bid, "target_rev": brev + 1, "verdict": "approve", "rationale": "ok"}),
        )
        .await
        .expect_err("stale");
    assert_eq!(stale.code, "conflict");
    assert!(stale.message.contains("NEW request_id"), "{stale:?}");
    let d = Env::call(
        &u,
        "accord_decide",
        json!({"target_id": bid, "target_rev": brev, "verdict": "approve", "rationale": "looks right"}),
    )
    .await;
    assert!(d["receipt"]["accepted"].as_bool().unwrap_or(false));
    let r = Env::call(&u, "accord_record", json!({"id": bid})).await;
    assert_eq!(r["record"]["state"], "approved");

    // Cancel.
    Env::call(
        &u,
        "accord_control",
        json!({"objective_id": obj, "action": "cancel"}),
    )
    .await;
    let r = Env::call(&u, "accord_record", json!({"id": obj})).await;
    assert_eq!(r["record"]["state"], "cancelled");
}

#[tokio::test(flavor = "multi_thread")]
async fn argument_errors_and_conflicts() {
    let env = Env::new().await;
    let u = env.user().await;
    let obj = env.start(&u).await;
    let too_large = "x".repeat(accord_core::service::MAX_UPLOAD_BYTES + 1);
    let e = u
        .call(
            "accord_put_artifact",
            json!({"name":"large", "content":too_large}),
        )
        .await
        .expect_err("oversize");
    assert_eq!(e.code, INVALID_ARGUMENTS);
    assert!(e.message.contains("exceeds"), "{e}");

    let e = u
        .call("accord_board", json!({}))
        .await
        .expect_err("missing");
    assert_eq!(e.code, INVALID_ARGUMENTS);
    assert!(e.message.contains("objective_id"), "{e:?}");
    let e = u
        .call("accord_board", json!({"objective_id": obj, "view": "nope"}))
        .await
        .expect_err("enum");
    assert!(e.message.contains("overview"), "{e:?}");
    let e = u
        .call("accord_record", json!({"id": obj, "bogus": 1}))
        .await
        .expect_err("unknown arg");
    assert!(e.message.contains("bogus"), "{e:?}");
    let e = u
        .call("accord_record", json!({"id": "crit_missing"}))
        .await
        .expect_err("not found");
    assert_eq!(e.code, "not_found");

    // A stale expected_rev is a conflict with the retry hint and the
    // request ID in the details.
    let snap = Env::call(
        &u,
        "accord_snapshot",
        json!({"objective_id": obj, "kinds": ["criterion"]}),
    )
    .await;
    let crit = snap["records"][0]["id"].as_str().expect("crit").to_owned();
    let e = u
        .call(
            "accord_update_criterion",
            json!({"criterion_id": crit, "text": "x", "expected_rev": 7, "request_id": "req-conflict"}),
        )
        .await
        .expect_err("conflict");
    assert_eq!(e.code, "conflict");
    assert!(
        e.message
            .contains("re-read the record and retry with a NEW request_id"),
        "{e:?}"
    );
    let d = e.details.expect("details");
    assert_eq!(d["request_id"], "req-conflict");
    assert_eq!(d["details"][crit.as_str()]["expected"], 7);

    // Same request ID, different content.
    Env::call(
        &u,
        "accord_add_criterion",
        json!({"objective_id": obj, "text": "a", "request_id": "req-x"}),
    )
    .await;
    let e = u
        .call(
            "accord_add_criterion",
            json!({"objective_id": obj, "text": "b", "request_id": "req-x"}),
        )
        .await
        .expect_err("reuse");
    assert_eq!(e.code, "request_id_reuse");
}

#[tokio::test(flavor = "multi_thread")]
async fn long_poll_events() {
    let env = Env::new().await;
    let u = env.user().await;
    let obj = env.start(&u).await;
    let page = Env::call(
        &u,
        "accord_events",
        json!({"consumer": "poller", "limit": 500}),
    )
    .await;
    let filtered = Env::call(
        &u,
        "accord_events",
        json!({"consumer":"poller","limit":500,"important_only":true}),
    )
    .await;
    assert_eq!(filtered["next_seq"], page["next_seq"]);
    assert_eq!(filtered["cursor"], page["cursor"]);
    assert_eq!(filtered["events"], json!([]));
    let next = page["next_seq"].as_i64().expect("next");
    Env::call(&u, "accord_ack", json!({"consumer": "poller", "seq": next})).await;

    // Nothing new: returns empty after the wait.
    let t0 = Instant::now();
    let p = Env::call(
        &u,
        "accord_events",
        json!({"consumer": "poller", "wait_seconds": 1}),
    )
    .await;
    assert!(p["events"].as_array().expect("events").is_empty());
    assert!(t0.elapsed() >= Duration::from_millis(900));

    // A commit while waiting wakes the poll.
    let url = env.url.clone();
    let waiter = tokio::spawn(async move {
        let c = Client::connect(&url, Some(USER_TOKEN))
            .await
            .expect("connect");
        let t0 = Instant::now();
        let p = c
            .call(
                "accord_events",
                json!({"consumer": "poller", "wait_seconds": 30}),
            )
            .await
            .expect("events");
        (p, t0.elapsed())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    Env::call(
        &u,
        "accord_add_criterion",
        json!({"objective_id": obj, "text": "woken"}),
    )
    .await;
    let (p, took) = waiter.await.expect("join");
    assert!(!p["events"].as_array().expect("events").is_empty(), "{p}");
    assert!(took < Duration::from_secs(10), "{took:?}");

    let e = u
        .call(
            "accord_events",
            json!({"consumer": "poller", "wait_seconds": 51}),
        )
        .await
        .expect_err("too long");
    assert_eq!(e.code, INVALID_ARGUMENTS);
}

// ---------------------------------------------------------------- workers

#[tokio::test(flavor = "multi_thread")]
async fn worker_identity_rules() {
    let env = Env::new().await;
    let u = env.user().await;
    let obj = env.start(&u).await;
    let j = env.queued(&obj)[0].clone();
    assert_eq!(j.kind, JobKind::Research);
    let c = env.claim(&j.id);
    let w = env.client(&c.token).await;

    // Forbidden tools are unknown to this persona.
    for t in [
        "accord_submit_task",
        "accord_start_objective",
        "accord_status",
    ] {
        let e = w
            .call(t, json!({"summary": "x"}))
            .await
            .expect_err("forbidden");
        assert_eq!(e.code, codes::UNKNOWN_TOOL, "{t}: {e:?}");
    }
    // Invented arguments are refused with the allowed list.
    let e = w
        .call(
            "accord_submit_brief",
            json!({"summary": "s", "body": "b", "commit": "abc"}),
        )
        .await
        .expect_err("unknown arg");
    assert_eq!(e.code, INVALID_ARGUMENTS);
    assert!(
        e.message.contains("commit") && e.message.contains("summary"),
        "{e:?}"
    );

    // Read tools are confined to the own objective / consumer.
    let b = Env::call(&w, "accord_board", json!({})).await;
    assert_eq!(b["objective_id"], obj.as_str());
    let p = Env::call(&w, "accord_events", json!({})).await;
    let filtered = Env::call(&w, "accord_events", json!({"important_only":true})).await;
    assert_eq!(filtered["next_seq"], p["next_seq"]);
    assert_eq!(filtered["events"], json!([]));
    let next = p["next_seq"].as_i64().unwrap_or(0);
    let a = Env::call(&w, "accord_ack", json!({"seq": next})).await;
    assert_eq!(a["cursor"], next);

    // A duplicate terminal call replays its receipt.
    let args = json!({"summary": "CSV wanted", "body": "b"});
    let first = Env::call(&w, "accord_submit_brief", args.clone()).await;
    assert_eq!(first["accepted"], true);
    assert_eq!(first["terminal"], true);
    assert_eq!(first["replayed"], false);
    assert!(
        first["next"]
            .as_str()
            .unwrap_or_default()
            .contains("Stop now")
    );
    let second = Env::call(&w, "accord_submit_brief", args).await;
    assert_eq!(second["replayed"], true);
    assert_eq!(second["request_id"], first["request_id"]);
    assert_eq!(
        env.eng.attempt_terminal(&c.attempt.id).expect("terminal"),
        first["request_id"].as_str().map(str::to_owned)
    );

    // Once the attempt is finished its token is refused with 401.
    env.finish(&c, OutcomeKind::Succeeded);
    let e = Client::connect(&env.url, Some(&c.token))
        .await
        .expect_err("expired");
    assert_eq!(e.code, codes::UNAUTHORIZED);
    // An already-open connection is refused too (stateless transport).
    let e = w
        .call("accord_checkin", json!({}))
        .await
        .expect_err("expired");
    assert_eq!(e.code, codes::UNAUTHORIZED, "{e:?}");
}

/// Plays the claimed job's persona through tool calls only.
async fn play(env: &Env, obj: &str, c: &Claimed, commits: &mut u32) {
    let w = env.client(&c.token).await;
    let visible = names(&w).await;
    let ci = Env::call(&w, "accord_checkin", json!({})).await;
    assert_eq!(ci["job"]["id"], c.job.id.as_str());
    assert_eq!(ci["persona"], c.job.kind.persona().as_str());
    assert_eq!(ci["objective"]["id"], obj);
    let terminal: Vec<&str> = ci["terminal_tools"]
        .as_array()
        .expect("terminal_tools")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(terminal, terminal_tools(c.job.kind));
    for t in &terminal {
        assert!(visible.contains(*t), "{t} visible to {}", c.job.kind);
    }
    let records = ci["records"].as_array().expect("records");
    let crit_ids: Vec<String> = records
        .iter()
        .filter(|r| r["kind"] == "criterion")
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let subject = c.job.subject_id.clone();
    let res = match c.job.kind {
        JobKind::Select => {
            Env::call(
                &w,
                "accord_select_plan",
                json!({"difficulty": "medium", "rationale": "fake", "skip_phases": []}),
            )
            .await
        }
        JobKind::Research => {
            Env::call(
                &w,
                "accord_submit_brief",
                json!({"summary": "CSV is expected", "body": "b", "sources": [{"title": "issue", "url": "https://example.invalid/1"}]}),
            )
            .await
        }
        JobKind::Design => {
            assert!(records.iter().any(|r| r["kind"] == "brief"));
            Env::call(
                &w,
                "accord_propose_design",
                json!({"sections": [{"key": "overview", "title": "Overview", "body": "design"},
                                    {"key": "format", "title": "Format", "body": "RFC 4180"}],
                       "rationale": "simple"}),
            )
            .await
        }
        JobKind::Supply => {
            let name = ci["job"]["input"]["name"].as_str().unwrap_or_default().to_owned();
            Env::call(
                &w,
                "accord_supply_field",
                json!({"name": name, "value": "supplied"}),
            )
            .await
        }
        JobKind::Consult => {
            Env::call(&w, "accord_answer_consult", json!({"answer": "fine"})).await
        }
        JobKind::Manage => {
            Env::call(&w, "accord_manager_reply", json!({"answer": "status"})).await
        }
        JobKind::Custom => {
            Env::call(
                &w,
                "accord_submit_output",
                json!({"title": "Threats", "summary": "s", "body": "b", "data": {"threats": 2}}),
            )
            .await
        }
        JobKind::Challenge | JobKind::PlanCheck | JobKind::Review | JobKind::CustomCheck => {
            assert!(records.iter().any(|r| r["id"] == subject.as_str()), "subject in context");
            Env::call(
                &w,
                "accord_submit_verdict",
                json!({"verdict": "approve", "rationale": "looks right"}),
            )
            .await
        }
        JobKind::Plan => {
            assert_eq!(crit_ids.len(), 2);
            Env::call(
                &w,
                "accord_submit_plan",
                json!({"tasks": [
                    {"key": "writer", "title": "CSV writer", "description": "d", "criteria": [crit_ids[0]], "tests": "unit"},
                    {"key": "tests", "title": "Tests", "description": "d", "criteria": [crit_ids[1]], "deps": ["writer"]}
                ]}),
            )
            .await
        }
        JobKind::Implement => {
            *commits += 1;
            env.inspector.set_task(
                obj,
                &subject,
                ObservedCommit {
                    base: "base0".into(),
                    head: format!("c{commits:04}"),
                    branch: format!("accord/{subject}"),
                },
            );
            Env::call(&w, "accord_submit_task", json!({"summary": "implemented"})).await
        }
        JobKind::Integrate => {
            *commits += 1;
            env.inspector.set_integration(
                obj,
                ObservedCommit {
                    base: String::new(),
                    head: format!("int{commits:04}"),
                    branch: "accord/integration".into(),
                },
            );
            Env::call(
                &w,
                "accord_record_candidate",
                json!({"build_command": "make test", "build_result": "pass", "notes": "clean merge"}),
            )
            .await
        }
        JobKind::Verify => {
            let guidance = accord_core::worker_tools::verification_guidance(names(&w).await.contains("accord_ask_question"));
            assert!(ci["instructions"].as_str().unwrap().contains(&guidance));
            let want: Vec<String> = ci["job"]["input"]["criteria"]
                .as_array()
                .expect("criteria input")
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            assert!(!want.is_empty());
            // Completing before any evidence is refused with guidance.
            let e = w
                .call("accord_complete_verification", json!({"summary": "too early"}))
                .await
                .expect_err("no evidence yet");
            assert!(e.message.contains("accord_complete_verification again") || e.message.contains("call accord_complete_verification"), "{e:?}");
            let log = Env::call(&w, "accord_put_artifact", json!({"name": "run.log", "content": "ok"})).await;
            for (index, id) in want.iter().enumerate() {
                let mut args = json!({
                    "criterion_id": id,
                    "procedure": "Checked export behavior against the specification",
                    "result": "pass",
                    "details": "fine",
                    "artifacts": [log.clone()]
                });
                if index == 1 {
                    args["command"] = json!("export --invalid-option");
                    args["exit_code"] = json!(2.0);
                }
                let r = Env::call(&w, "accord_record_evidence", args).await;
                assert_eq!(r["terminal"], false);
                assert_eq!(r["next"], guidance);
            }
            Env::call(&w, "accord_complete_verification", json!({"summary": "all pass"})).await
        }
    };
    assert_eq!(res["accepted"], true, "{res}");
    assert_eq!(res["terminal"], true, "{res}");
    assert_eq!(res["next"], "Your job is complete. Stop now.");
    w.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn review_checkin_distinguishes_late_answers_and_a_changed_commit() {
    let env = Env::new().await;
    let user = env.user().await;
    let objective = env.start(&user).await;
    let mut commits = 0;
    let review = loop {
        let job = env.queued(&objective).into_iter().next().expect("next job");
        let claimed = env.claim(&job.id);
        if job.kind == JobKind::Review {
            break claimed;
        }
        play(&env, &objective, &claimed, &mut commits).await;
        env.finish(&claimed, OutcomeKind::Succeeded);
    };
    let worker = env.client(&review.token).await;
    let captured = &review.job.input.as_ref().unwrap()["task_handoff"];
    let task = &review.job.subject_id;
    let question = Env::call(
        &worker,
        "accord_ask_question",
        json!({
            "title":"Use header?", "context":"CSV", "recommendation":"yes", "blocks":"nothing"
        }),
    )
    .await;
    let id = &question["records"][0]["id"];
    Env::call(
        &user,
        "accord_answer_question",
        json!({"question_id":id, "text":"Always include a header"}),
    )
    .await;
    let answered = Env::call(&worker, "accord_checkin", json!({})).await;
    assert_eq!(&answered["job"]["input"]["task_handoff"], captured);
    assert_eq!(answered["task_handoff_status"]["matches"], true);
    assert_eq!(
        answered["tickets"][0]["answer"]["text"],
        "Always include a header"
    );
    assert_eq!(
        answered["job"]["input"]["answers"][0]["answer"],
        answered["tickets"][0]["answer"]
    );
    assert!(
        answered["task_handoff_status"]["updates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| { &entry["source"]["id"] == id && entry["actor"] == "user" })
    );
    env.eng
        .exec(|tx| {
            let mut data = tx.get_record(task)?.data;
            data["candidate_commit"] = json!("replacement");
            tx.update_record(task, None, "", Some(&data), "fixture", "replacement")?;
            Ok(())
        })
        .unwrap();
    let changed = Env::call(&worker, "accord_checkin", json!({})).await;
    assert_eq!(&changed["job"]["input"]["task_handoff"], captured);
    assert_eq!(changed["task_handoff_status"]["matches"], false);
    assert!(
        changed["task_handoff_status"]["changes"]
            .as_array()
            .unwrap()
            .contains(&json!("task.head"))
    );
    let err = worker
        .call(
            "accord_submit_verdict",
            json!({"verdict":"approve","rationale":"old head"}),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("new assignment"), "{err:?}");
    assert!(
        env.eng
            .board(&objective)
            .unwrap()
            .approvals_for(task)
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn verification_checkin_pins_criteria_across_a_late_correction() {
    let env = Env::new().await;
    let user = env.user().await;
    let objective = env.start(&user).await;
    let mut commits = 0;
    let verifier = loop {
        let job = env.queued(&objective).into_iter().next().expect("next job");
        let claimed = env.claim(&job.id);
        if job.kind == JobKind::Verify {
            break claimed;
        }
        play(&env, &objective, &claimed, &mut commits).await;
        env.finish(&claimed, OutcomeKind::Succeeded);
    };
    let worker = env.client(&verifier.token).await;
    let first = Env::call(&worker, "accord_checkin", json!({})).await;
    let snapshot = &verifier.job.input.as_ref().unwrap()["verification_handoff"];
    assert_eq!(&first["job"]["input"]["verification_handoff"], snapshot);
    assert_eq!(
        first["verification_handoff_status"],
        json!({"matches": true, "current_revision": snapshot["revision"]})
    );

    let source = &snapshot["criteria"][0]["source"];
    let criterion_id = source["id"].as_str().unwrap();
    let criterion_record = |checkin: &Value| {
        checkin["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["id"] == criterion_id)
            .unwrap()
            .clone()
    };
    let original = criterion_record(&first);
    assert_eq!(original["rev"], source["rev"]);
    assert!(original["data"]["text"].is_string());

    let mut legacy = verifier.job.clone();
    legacy.input.as_mut().unwrap()["criterion_revisions"] = json!({criterion_id:source["rev"]});
    legacy
        .input
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("verification_handoff");
    env.eng.exec(|tx| Ok(tx.update_job(&legacy)?)).unwrap();
    let legacy_checkin = Env::call(&worker, "accord_checkin", json!({})).await;
    assert_eq!(legacy_checkin["job"]["input"], legacy.input.unwrap());
    assert!(legacy_checkin.get("verification_handoff_status").is_none());
    Env::call(&worker, "accord_record_evidence", json!({
        "criterion_id":criterion_id, "procedure":"Check CSV export", "result":"pass", "details":"Header present"
    })).await;
    env.eng
        .exec(|tx| Ok(tx.update_job(&verifier.job)?))
        .unwrap();

    let correction = "CSV headers follow the corrected specification";
    Env::call(
        &user,
        "accord_update_criterion",
        json!({"criterion_id": criterion_id, "text": correction}),
    )
    .await;
    let updated = Env::call(&worker, "accord_checkin", json!({})).await;
    assert_eq!(&updated["job"]["input"]["verification_handoff"], snapshot);
    let status = &updated["verification_handoff_status"];
    assert_eq!(status["matches"], false);
    assert!(status["current_revision"].is_string());
    assert_ne!(status["current_revision"], snapshot["revision"]);
    let current = criterion_record(&updated);
    assert_ne!(current["rev"], source["rev"]);
    assert_eq!(current["data"]["text"], correction);
    let history = Env::call(
        &worker,
        "accord_record",
        json!({"id": criterion_id, "history": true}),
    )
    .await;
    let pinned = history["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|revision| revision["rev"] == source["rev"])
        .unwrap();
    assert_eq!(pinned["data"]["text"], original["data"]["text"]);
    let error = worker
        .call(
            "accord_complete_verification",
            json!({"summary": "stale result"}),
        )
        .await
        .expect_err("late correction prevents stale publication");
    assert!(
        error.message.contains("stale verification inputs"),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn full_objective_through_tools_only() {
    let env = Env::new().await;
    let u = env.user().await;
    let obj = env.start(&u).await;
    let mut commits = 0;
    let mut ran = Vec::new();
    for _ in 0..60 {
        let Some(j) = env.queued(&obj).into_iter().next() else {
            break;
        };
        let c = env.claim(&j.id);
        play(&env, &obj, &c, &mut commits).await;
        env.finish(&c, OutcomeKind::Succeeded);
        ran.push(j.kind);
    }
    let ov = Env::call(&u, "accord_board", json!({"objective_id": obj})).await;
    assert_eq!(ov["state"], "completed", "ran {ran:?}: {ov}");
    assert_eq!(ov["readiness"], "ready");
    let board = env.eng.board(&obj).expect("board");
    let verify = board.plan().unwrap().phase_by_id("verify").unwrap();
    let published = board.phase_published(verify);
    let evidence: Vec<_> = published["criteria"]
        .as_object()
        .unwrap()
        .values()
        .collect();
    assert_eq!(evidence.len(), 2);
    assert!(evidence.contains(&&json!({"result": "pass", "command": null, "exit_code": null})));
    assert!(evidence.contains(&&json!({
        "result": "pass", "command": "export --invalid-option", "exit_code": 2
    })));
    for k in [
        JobKind::Research,
        JobKind::Design,
        JobKind::Challenge,
        JobKind::Plan,
        JobKind::PlanCheck,
        JobKind::Implement,
        JobKind::Review,
        JobKind::Integrate,
        JobKind::Verify,
    ] {
        assert!(ran.contains(&k), "{k} ran: {ran:?}");
    }
    // Tasks carry the observed commits, not anything the worker said.
    let snap = Env::call(
        &u,
        "accord_snapshot",
        json!({"objective_id": obj, "kinds": ["task", "candidate"]}),
    )
    .await;
    for r in snap["records"].as_array().expect("records") {
        if r["kind"] == "task" {
            assert!(
                r["data"]["candidate_commit"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with('c')
            );
            assert_eq!(r["state"], "approved");
        } else {
            assert!(
                r["data"]["commit"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("int")
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_defaults_and_conflicts() {
    let env = Env::new().await;
    let u = env.user().await;
    let obj = env.start(&u).await;
    let mut commits = 0;
    // Run until the first implement job is queued.
    let imp = loop {
        let j = env.queued(&obj).into_iter().next().expect("a queued job");
        if j.kind == JobKind::Implement {
            break j;
        }
        let c = env.claim(&j.id);
        play(&env, &obj, &c, &mut commits).await;
        env.finish(&c, OutcomeKind::Succeeded);
    };
    let c = env.claim(&imp.id);
    let w = env.client(&c.token).await;
    // A finding and a question default to the implementer's task.
    let f = Env::call(
        &w,
        "accord_report_finding",
        json!({"title": "flaky test", "detail": "d", "route": "code", "severity": "non_blocking"}),
    )
    .await;
    assert_eq!(f["terminal"], false);
    let fid = f["records"][0]["id"].as_str().expect("fid").to_owned();
    let r = Env::call(&u, "accord_record", json!({"id": fid})).await;
    assert_eq!(r["record"]["data"]["task_id"], imp.subject_id.as_str());
    // One option is not a choice: a question has none (free text) or >= 2.
    let e = w
        .call(
            "accord_ask_question",
            json!({"title": "Header row?", "context": "c", "options": [{"key": "yes", "label": "Yes"}], "recommendation": "yes"}),
        )
        .await
        .expect_err("one option");
    assert_eq!(e.code, "invalid", "{e}");
    assert!(e.message.contains("at least two options"), "{e}");
    let q = Env::call(
        &w,
        "accord_ask_question",
        json!({"title": "Header row?", "context": "c",
               "options": [{"key": "yes", "label": "Yes"}, {"key": "no", "label": "No"}],
               "recommendation": "yes"}),
    )
    .await;
    let qid = q["records"][0]["id"].as_str().expect("qid").to_owned();
    let r = Env::call(&u, "accord_record", json!({"id": qid})).await;
    assert_eq!(r["record"]["data"]["blocks"][0], imp.subject_id.as_str());
    // A free-text question (options omitted) is legitimate.
    let q = Env::call(
        &w,
        "accord_ask_question",
        json!({"title": "Which locale?", "context": "c", "recommendation": "en"}),
    )
    .await;
    let qid = q["records"][0]["id"].as_str().expect("qid").to_owned();
    let r = Env::call(&u, "accord_record", json!({"id": qid})).await;
    assert_eq!(
        r["record"]["data"]["options"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    // A task submission without an observed commit is a validation error
    // that tells the worker what to do.
    let e = w
        .call("accord_submit_task", json!({"summary": "s"}))
        .await
        .expect_err("no commit observed");
    assert!(e.message.contains("accord_submit_task"), "{e:?}");
    env.finish(&c, OutcomeKind::Rejected);
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_manager_returns_a_ticket_then_the_reply_or_the_status() {
    let env = Env::new().await;
    let u = env.user().await;
    let obj = env.start(&u).await;
    // No reply yet (nothing runs the manager here): the ticket comes back.
    let r = Env::call(
        &u,
        "accord_ask_manager",
        json!({"objective_id": obj, "question": "How far along?", "wait_seconds": 0}),
    )
    .await;
    assert_eq!(r["status"], "pending", "{r}");
    let ticket = r["ticket"].as_str().expect("ticket").to_owned();
    assert!(ticket.starts_with("mreq_"), "{ticket}");
    let m = env
        .jobs(&obj, None)
        .into_iter()
        .find(|j| j.kind == JobKind::Manage)
        .expect("a manage job");
    assert_eq!(m.state, JobState::Queued);
    // The manager replies through its own tools.
    let c = env.claim(&m.id);
    let w = env.client(&c.token).await;
    let tools = names(&w).await;
    for t in ["accord_manager_reply", "accord_questions", "accord_board"] {
        assert!(tools.contains(t), "manager lacks {t}: {tools:?}");
    }
    for t in [
        "accord_record_evidence",
        "accord_submit_verdict",
        "accord_report_finding",
        "accord_put_artifact",
    ] {
        assert!(!tools.contains(t), "manager has {t}");
    }
    // Its check-in instructions name only tools it has.
    let ci = Env::call(&w, "accord_checkin", json!({})).await;
    let text = ci["instructions"].as_str().expect("instructions");
    for t in [
        "accord_report_finding",
        "accord_ask_question",
        "accord_park",
    ] {
        assert!(!text.contains(t), "manager instructions name {t}: {text}");
    }
    // Control characters in an agent's free text are refused.
    let e = w
        .call(
            "accord_manager_reply",
            json!({"answer": "bad\u{1b}[31m", "based_on": [obj]}),
        )
        .await
        .expect_err("control characters");
    assert!(e.message.contains("control"), "{e:?}");
    Env::call(
        &w,
        "accord_manager_reply",
        json!({"answer": "Research is running.", "based_on": [obj]}),
    )
    .await;
    let r = Env::call(
        &u,
        "accord_ask_manager",
        json!({"ticket": ticket, "wait_seconds": 1}),
    )
    .await;
    assert_eq!(r["status"], "answered", "{r}");
    assert_eq!(r["answer"], "Research is running.");
    assert_eq!(r["based_on"][0], obj.as_str());
    // A manager that cannot run says so and returns the board status.
    Env::call(
        &u,
        "accord_control",
        json!({"objective_id": obj, "action": "pause", "reason": "lunch"}),
    )
    .await;
    let r = Env::call(
        &u,
        "accord_ask_manager",
        json!({"objective_id": obj, "question": "status?"}),
    )
    .await;
    assert_eq!(r["status"], "failed", "{r}");
    assert!(
        r["answer"]
            .as_str()
            .is_some_and(|a| a.contains("cannot answer")),
        "{r}"
    );
    assert!(r["board"].is_object(), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn integration_rejection_checkin_is_scoped_to_the_replacement() {
    let env = Env::new().await;
    let user = env.user().await;
    let config = std::sync::Arc::new(
        accord_config::ConfigRepo::open(
            env.dir.path(),
            &engine_env::test_config(),
            std::sync::Arc::new(accord_core::TestClock::default()),
        )
        .unwrap(),
    );
    config
        .save_plan(
            "gated",
            "version: 1
name: gated
acceptance: none
agents: {worker: {profile: claude}}
phases:
  - {id: implement, kind: implement, agent: worker}
  - {id: assemble, kind: integrate, agent: worker, human: {approve: true}}
",
            &accord_config::ChangeBy::new(accord_config::Actor::User),
        )
        .unwrap();
    env.eng.set_plan_source(config);
    let started = Env::call(
        &user,
        "accord_start_objective",
        json!({
            "title": "Add CSV export",
            "description": "Users want CSV.",
            "repo_path": env.repo,
            "criteria": [{"text": "CSV export works end to end"}],
            "plan": "gated",
        }),
    )
    .await;
    let obj = started["objective_id"].as_str().unwrap();
    let mut commits = 0;
    let mut rejection = Value::Null;
    for feedback in [
        "preserve offline manifest XYZ",
        "rebuild translation catalog ABC",
    ] {
        loop {
            let job = env.queued(obj).into_iter().next().expect("queued job");
            let claimed = env.claim(&job.id);
            if job.kind == JobKind::Integrate {
                let worker = env.client(&claimed.token).await;
                let checkin = Env::call(&worker, "accord_checkin", json!({})).await;
                assert_eq!(checkin["job"]["input"]["rejection"], rejection);
                worker.close().await;
            }
            play(&env, obj, &claimed, &mut commits).await;
            env.finish(&claimed, OutcomeKind::Succeeded);
            if job.kind == JobKind::Integrate {
                break;
            }
        }
        let board = env.eng.board(obj).unwrap();
        let candidate = &board.current_candidate().unwrap().rec.id;
        let question = &board.open_questions()[0].rec.id;
        Env::call(
            &user,
            "accord_answer_question",
            json!({"question_id": question, "option_key": "reject", "text": feedback}),
        )
        .await;
        rejection = json!({"candidate_id": candidate, "feedback": feedback});
    }
    let job = env
        .queued(obj)
        .into_iter()
        .next()
        .expect("replacement integration");
    assert_eq!(job.kind, JobKind::Integrate);
    let claimed = env.claim(&job.id);
    let worker = env.client(&claimed.token).await;
    let checkin = Env::call(&worker, "accord_checkin", json!({})).await;
    assert_eq!(checkin["job"]["input"]["rejection"], rejection);
}

#[tokio::test]
async fn nested_inbox_groups_rank_all_open_jobs_across_objectives() {
    use accord_core::Kind;
    let env = Env::new().await;
    let user = env.user().await;
    let obj = env.start(&user).await;
    let other = env.start(&user).await;
    env.eng
        .exec(|tx| {
            for (id, objective, ticket) in [
                (
                    "q_parent",
                    &obj,
                    json!({"job_id":"job_a","blocks":"nothing"}),
                ),
                (
                    "q_child",
                    &obj,
                    json!({"job_id":"job_b","blocks":"part","part":"CSV headers"}),
                ),
                ("q_leaf", &obj, json!({"job_id":"job_c","blocks":"result"})),
                ("q_other", &other, Value::Null),
            ] {
                let mut r = tx.get_record(objective)?;
                r.id = id.into();
                r.key.clear();
                r.kind = Kind::Question;
                r.state = "open".into();
                r.data = json!({"title":"Use commas?", "ticket":ticket});
                tx.create_record(r, "test", "requests")?;
            }
            for (parent, child) in [("q_parent", "q_child"), ("q_child", "q_leaf")] {
                let mut note = tx.get_record(parent)?;
                note.id = format!("note_{parent}");
                note.kind = Kind::ManagerNote;
                note.state = "recorded".into();
                note.data = json!({"kind":"context","target":parent,"merges":[child]});
                tx.create_record(note, "test", "merges")?;
            }
            Ok(())
        })
        .unwrap();
    let open = Env::call(&user, "accord_questions", json!({})).await;
    // The service counter includes open children even when the inbox groups them.
    assert_eq!(env.eng.status(&Identity::User).unwrap().open_questions, 4);
    Env::call(
        &user,
        "accord_ask_manager",
        json!({"objective_id":obj, "question":"What is pending?", "wait_seconds":0}),
    )
    .await;
    let job = env
        .queued(&obj)
        .into_iter()
        .find(|j| j.kind == JobKind::Manage)
        .unwrap();
    let manager = env.claim(&job.id);
    assert!(env.eng.inbox_board(&manager.who, &other, false).is_err());
    let manager = env.client(&manager.token).await;
    let own = Env::call(&manager, "accord_questions", json!({})).await;
    assert_eq!(own["questions"].as_array().unwrap().len(), 1);
    assert_eq!(own["questions"][0]["id"], "q_parent");
    let group = &open["questions"][0];
    assert_eq!(group["id"], "q_parent");
    assert_eq!(group["blocking"]["what"], "result");
    assert_eq!(group["blocking"]["job"], "job_c");
    assert_eq!(
        group["blocking"]["affected"],
        json!([
            {"question_id":"q_leaf","job":"job_c","what":"result"},
            {"question_id":"q_child","job":"job_b","what":"part","part":"CSV headers"},
            {"question_id":"q_parent","job":"job_a","what":"nothing"}
        ])
    );
    Env::call(
        &user,
        "accord_answer_question",
        json!({"question_id":"q_leaf","text":"yes"}),
    )
    .await;
    let next = Env::call(&user, "accord_questions", json!({})).await;
    assert_eq!(env.eng.status(&Identity::User).unwrap().open_questions, 3);
    assert_eq!(next["questions"][0]["id"], "q_other");
    assert_eq!(next["questions"][1]["blocking"]["what"], "part");
    assert_eq!(next["questions"][1]["blocking"]["part"], "CSV headers");
    Env::call(
        &user,
        "accord_answer_question",
        json!({"question_id":"q_parent","text":"no"}),
    )
    .await;
    assert_eq!(env.eng.status(&Identity::User).unwrap().open_questions, 1);
    let history = Env::call(
        &user,
        "accord_questions",
        json!({"objective_id":obj,"include_closed":true}),
    )
    .await;
    assert_eq!(history["questions"].as_array().unwrap().len(), 3);
    let board = env.eng.board(&obj).unwrap();
    for (id, answer) in [("q_parent", "no"), ("q_child", "no"), ("q_leaf", "yes")] {
        let q = board.question_by_id(id).unwrap();
        assert_eq!(q.rec.rev, 2);
        assert_eq!(q.data.answer.as_ref().unwrap().text, answer);
    }
}

#[tokio::test]
async fn evidence_metadata_stays_with_its_repository_and_worker() {
    let mut env = Env::new().await;
    let user = env.user().await;
    let other = engine_env::git_repo();
    let second = other.path().join("repo");
    accord_core::trust::grant(env.dir.path(), &second).unwrap();
    let mut readers = Vec::new();
    let mut digest = String::new();
    for (name, mime) in [("first", "text/plain"), ("second", "text/csv")] {
        let obj = env.start(&user).await;
        let token =
            accord_core::client_token::issue_viewer(env.dir.path(), name, Some(env.repo.as_ref()))
                .unwrap();
        let viewer = env.client(&token).await;
        let mut claimed = env.claim(&env.queued(&obj)[0].id);
        let worker = env.client(&claimed.token).await;
        if !digest.is_empty() {
            for reader in [&viewer, &worker] {
                assert!(
                    reader
                        .call("accord_evidence", json!({"sha256": digest}))
                        .await
                        .is_err()
                );
            }
        }
        let upload = Env::call(
            &worker,
            "accord_put_artifact",
            json!({
                "name":name, "media_type":mime, "content":"identical"
            }),
        )
        .await;
        let log: accord_core::record::ArtifactRef = serde_json::from_value(upload).unwrap();
        if digest.is_empty() {
            digest.clone_from(&log.sha256);
        }
        assert_eq!(log.sha256, digest);
        let own = Env::call(&worker, "accord_evidence", json!({"sha256": digest})).await;
        assert_eq!(own["name"], name);
        assert_eq!(own["media_type"], mime);
        // The upload alone permits the worker, while a viewer needs a reference.
        assert!(
            viewer
                .call("accord_evidence", json!({"sha256":digest}))
                .await
                .is_err()
        );
        claimed.attempt.log = Some(log);
        env.eng
            .exec(|tx| Ok(tx.update_attempt(&claimed.attempt)?))
            .unwrap();
        readers.push((viewer, worker, name, mime, obj));
        env.repo = second.display().to_string();
    }
    for (viewer, worker, name, mime, _) in &readers {
        for reader in [viewer, worker] {
            let result = Env::call(reader, "accord_evidence", json!({"sha256": digest})).await;
            assert_eq!(result["text"], "identical");
            assert_eq!(result["name"], *name);
            assert_eq!(result["media_type"], *mime);
        }
    }
    // A second reference within the same scope disagrees only on filename.
    let (viewer, worker, _, mime, obj) = &readers[1];
    env.eng
        .exec(|tx| {
            let mut r = tx.get_record(obj)?;
            r.id = "evidence_alias".into();
            r.key.clear();
            r.kind = accord_core::Kind::Evidence;
            r.state = "recorded".into();
            r.data = json!({"artifacts":[{"sha256":digest,"name":"alias","media_type":mime}]});
            tx.create_record(r, "test", "alias")?;
            Ok(())
        })
        .unwrap();
    for reader in [viewer, worker] {
        let result = Env::call(
            reader,
            "accord_evidence",
            json!({"sha256": digest, "raw":true}),
        )
        .await;
        assert!(result.get("name").is_none());
        assert_eq!(result["media_type"], *mime);
    }
}

#[tokio::test]
async fn repository_viewer_filters_lists_and_direct_reads() {
    use accord_core::client_token;
    let mut env = Env::with_config().await;
    let user = env.user().await;
    let permitted = env.start(&user).await;
    let home = env.dir.path();
    let token = client_token::issue_viewer(home, "viewer", Some(env.repo.as_ref())).unwrap();
    let global = client_token::issue_viewer(home, "global", None).unwrap();
    let other = engine_env::git_repo();
    let path = other.path().join("repo");
    accord_core::trust::grant(home, &path).unwrap();
    env.repo = path.display().to_string();
    let hidden = env.start(&user).await;
    let viewer = env.client(&token).await;
    assert_eq!(
        names(&viewer).await,
        set([
            "accord_board",
            "accord_list_objectives",
            "accord_snapshot",
            "accord_questions",
            "accord_events",
            "accord_record",
            "accord_activity",
            "accord_evidence"
        ])
    );
    let listed = viewer
        .call("accord_list_objectives", json!({}))
        .await
        .unwrap();
    assert_eq!(listed["objectives"].as_array().unwrap().len(), 1);
    assert_eq!(listed["objectives"][0]["id"], permitted);
    viewer
        .call("accord_record", json!({"id":permitted,"history":true}))
        .await
        .unwrap();
    for (tool, args) in [
        ("accord_record", json!({"id":hidden,"history":true})),
        ("accord_activity", json!({"objective_id":hidden})),
        ("accord_board", json!({"objective_id":hidden})),
        ("accord_questions", json!({"objective_id":hidden})),
        (
            "accord_events",
            json!({"objective_id":hidden,"consumer":"view"}),
        ),
        ("accord_events", json!({"consumer":"view"})),
        ("accord_control", json!({})),
        ("accord_backup", json!({})),
    ] {
        assert!(viewer.call(tool, args).await.is_err(), "{tool}");
    }
    let all = env.client(&global).await;
    assert!(names(&all).await.contains("accord_status"));
    assert!(!names(&all).await.contains("accord_report"));
    all.call("accord_record", json!({"id":hidden}))
        .await
        .unwrap();
    let who = env.eng.authenticate(Some(&token)).unwrap();
    for (objective, allowed) in [(&permitted, true), (&hidden, false)] {
        let mut attempt = env.claim(&env.queued(objective)[0].id).attempt;
        let log = env
            .eng
            .put_artifact(
                &Identity::User,
                accord_core::service::PutArtifactRequest {
                    name: "worker.log".into(),
                    content: objective.as_bytes().to_vec(),
                    ..Default::default()
                },
            )
            .unwrap();
        attempt.log = Some(log.clone());
        env.eng.exec(|tx| Ok(tx.update_attempt(&attempt)?)).unwrap();
        let result = viewer
            .call(
                "accord_evidence",
                json!({"sha256": log.sha256, "raw": true}),
            )
            .await;
        assert_eq!(result.is_ok(), allowed);
    }
    let request = accord_core::service::EventsRequest {
        consumer: "view".into(),
        objective_id: permitted.clone(),
        after: Some(i64::MAX),
        ..Default::default()
    };
    let poll = env
        .eng
        .wait_events(&who, request, Duration::from_millis(150));
    let (result, ()) = tokio::join!(poll, async {
        tokio::time::sleep(Duration::from_millis(40)).await;
        client_token::revoke(home, "viewer").unwrap();
    });
    assert!(result.is_err());
    assert!(env.eng.list_objectives(&who).is_err());
    assert!(
        viewer
            .call("accord_list_objectives", json!({}))
            .await
            .is_err()
    );
}
