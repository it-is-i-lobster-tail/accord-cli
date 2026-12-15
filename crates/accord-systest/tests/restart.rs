//! Area C: restart recovery. `kill -9` anywhere must lose nothing that was
//! acknowledged, and must never run work twice.

use std::sync::Arc;
use std::time::Duration;

use accord_mcp::Client;
use accord_systest::{
    Api, Daemon, Sandbox, check_no_duplicate_records, check_snapshot_matches_events, events_of,
    process_alive, records_of, wait_until,
};
use serde_json::{Value, json};
use tokio::sync::Mutex;

fn without(v: &Value, keys: &[&str]) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.get_mut("receipt").and_then(Value::as_object_mut) {
        for k in keys {
            o.remove(*k);
        }
    }
    v
}

// ---------------------------------------------------------------- plain restart

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill9_restart_keeps_everything() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await;
    let repo = sb.trusted_repo(&d.home).await;
    let (obj, create_rc) = c
        .start_objective(&repo, "create-1", &["first criterion", "second criterion"])
        .await;
    let mut sent: Vec<(&str, Value, Value)> = Vec::new();
    let mut send = |tool: &'static str, args: Value, rc: Value| sent.push((tool, args, rc));

    let args =
        json!({"objective_id": obj, "text": "added before the crash", "request_id": "k9-add"});
    let rc = c.ok("accord_add_criterion", args.clone()).await;
    let cid = rc["receipt"]["records"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    send("accord_add_criterion", args, rc);
    for i in 0..3 {
        let args = json!({"criterion_id": cid, "text": format!("edit {i}"), "expected_rev": 1 + i, "request_id": format!("k9-upd-{i}")});
        let rc = c.ok("accord_update_criterion", args.clone()).await;
        send("accord_update_criterion", args, rc);
    }
    c.open_finding(&obj, "k9-find", "a finding")
        .await
        .expect("finding");
    // Cursors: one acked through the API, one through a report.
    let st0 = c.status().await;
    let acked_to = st0["last_event_seq"].as_i64().unwrap() - 2;
    c.ok(
        "accord_ack",
        json!({"consumer": "app:claude", "objective_id": obj, "seq": acked_to}),
    )
    .await;
    let args = json!({
        "request_id": "k9-ack", "objective_id": obj, "consumer": "app:reporter", "last_processed_seq": 5,
        "changes": [{"op": "criterion.add", "data": {"text": "carries an ack", "required": true, "check": "system"}}],
    });
    let rc = c.ok("accord_report", args.clone()).await;
    send("accord_report", args, rc);
    let art = c
        .ok(
            "accord_put_artifact",
            json!({"name": "notes.txt", "content": "durable notes\n"}),
        )
        .await;
    let sha = art["sha256"].as_str().unwrap().to_owned();

    let snap_before = c.snapshot(&obj).await;
    let events_before = c.all_events("").await;
    let hist_before = c.record(&cid, true).await;
    let objs_before = c.ok("accord_list_objectives", Value::Null).await;
    let claude_cursor = |c: Api, obj: String| async move {
        c.ok(
            "accord_events",
            json!({"consumer": "app:claude", "objective_id": obj, "limit": 1}),
        )
        .await["cursor"]
            .as_i64()
            .unwrap()
    };
    let claude_before = claude_cursor(c.clone(), obj.clone()).await;
    assert_eq!(claude_before, acked_to);
    let max_before = events_before.last().unwrap()["seq"].as_i64().unwrap();

    drop(c);
    d.kill9().await;
    d.restart(&["--no-scheduler"]).await;
    let c = d.api().await;

    let snap_after = c.snapshot(&obj).await;
    assert_eq!(
        snap_before["records"], snap_after["records"],
        "records changed across kill -9 + restart"
    );
    assert_eq!(
        snap_before["jobs"], snap_after["jobs"],
        "jobs changed across restart"
    );
    assert_eq!(
        snap_before["assignments"], snap_after["assignments"],
        "assignments changed across restart"
    );
    assert_eq!(
        objs_before,
        c.ok("accord_list_objectives", Value::Null).await,
        "objective list changed"
    );
    let hist_after = c.record(&cid, true).await;
    assert_eq!(hist_before, hist_after, "record history changed");
    assert_eq!(hist_after["revisions"].as_array().unwrap().len(), 4);
    let events_after = c.all_events("").await;
    assert!(
        events_after.len() > events_before.len()
            && events_before[..] == events_after[..events_before.len()],
        "event history is not an unchanged prefix of the log after restart"
    );
    let new_ev = &events_after[events_before.len()..];
    assert!(
        new_ev[0]["type"] == "service.started" && new_ev[0]["seq"].as_i64().unwrap() > max_before,
        "first event after restart is {} seq {} (previous max {max_before}), want service.started",
        new_ev[0]["type"],
        new_ev[0]["seq"]
    );
    assert_eq!(
        events_of(&events_after, "service.started").len(),
        2,
        "service.started events"
    );
    let cur = claude_cursor(c.clone(), obj.clone()).await;
    assert!(
        cur == claude_before && cur != 0,
        "app:claude cursor {cur} after restart, was {claude_before}"
    );
    let rep = c
        .ok(
            "accord_events",
            json!({"consumer": "app:reporter", "limit": 1}),
        )
        .await;
    assert_eq!(rep["cursor"], 5, "report-acked cursor after restart");
    let ev = c.ok("accord_evidence", json!({"sha256": sha})).await;
    assert_eq!(
        ev["text"], "durable notes\n",
        "artifact after restart: {ev}"
    );

    // Receipts survived: replaying every old request returns the original.
    for (tool, args, rc) in &sent {
        let again = c.ok(tool, args.clone()).await;
        assert_eq!(
            again["receipt"]["replayed"], true,
            "replay of {} after restart was applied again",
            args["request_id"]
        );
        assert_eq!(
            without(&again, &["replayed", "cursor"]),
            without(rc, &["replayed", "cursor"]),
            "replayed receipt for {} differs",
            args["request_id"]
        );
    }
    let again = c
        .ok(
            "accord_start_objective",
            json!({"title": "Objective create-1", "description": "system test objective", "repo_path": repo,
                   "request_id": "create-1", "criteria": [{"text": "first criterion"}, {"text": "second criterion"}]}),
        )
        .await;
    assert!(
        again["receipt"]["replayed"] == true && again["objective_id"] == create_rc["objective_id"],
        "objective.create replay after restart: {again}"
    );
    let e = c
        .add_criterion(&obj, "k9-add", "different content")
        .await
        .expect_err("request id reuse after restart");
    assert_eq!(e.code, "request_id_reuse", "{e}");
    assert_eq!(
        c.snapshot(&obj).await["records"].as_array().unwrap().len(),
        snap_after["records"].as_array().unwrap().len(),
        "replays created records"
    );

    // New work continues the sequence; no seq is ever reused.
    let rc2 = c
        .add_criterion(&obj, "after-restart", "written after the crash")
        .await
        .expect("add");
    let last = new_ev.last().unwrap()["seq"].as_i64().unwrap();
    assert!(
        rc2["receipt"]["first_seq"].as_i64().unwrap() > last,
        "new report starts at {} after log end {last}",
        rc2["receipt"]["first_seq"]
    );
    let mut prev = 0;
    for e in c.all_events("").await {
        let s = e["seq"].as_i64().unwrap();
        assert!(
            s > prev,
            "event seq {s} duplicated or out of order (previous {prev})"
        );
        prev = s;
    }
    check_snapshot_matches_events(&c.snapshot(&obj).await, &c.all_events(&obj).await)
        .expect("snapshot vs events");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill9_during_a_write_storm_keeps_acknowledged_requests() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let (obj, _) = api
        .start_objective(&sb.trusted_repo(&d.home).await, "storm-seed", &["seed"])
        .await;

    const WRITERS: usize = 6;
    // (request id, receipt if acknowledged)
    type Outcomes = Vec<(String, Option<Value>)>;
    let attempts: Arc<Mutex<Outcomes>> = Arc::default();
    let mut hs = Vec::new();
    for w in 0..WRITERS {
        let cl = d.api().await;
        let (attempts, obj) = (attempts.clone(), obj.clone());
        hs.push(tokio::spawn(async move {
            for i in 0.. {
                let rid = format!("storm-{w}-{i}");
                let idx = {
                    let mut g = attempts.lock().await;
                    g.push((rid.clone(), None));
                    g.len() - 1
                };
                match cl.add_criterion(&obj, &rid, &format!("storm {rid}")).await {
                    Ok(rc) => attempts.lock().await[idx].1 = Some(rc),
                    Err(_) => return, // the service went away mid-request: outcome unknown
                }
            }
        }));
    }
    wait_until(Duration::from_secs(30), "some acknowledged writes", || {
        let attempts = attempts.clone();
        async move {
            attempts
                .lock()
                .await
                .iter()
                .filter(|a| a.1.is_some())
                .count()
                >= 40
        }
    })
    .await;
    d.kill9().await;
    for h in hs {
        h.await.expect("writer");
    }
    d.restart(&["--no-scheduler"]).await;
    let c = d.api().await;
    check_snapshot_matches_events(&c.snapshot(&obj).await, &c.all_events(&obj).await)
        .expect("after the crash");
    let attempts = attempts.lock().await;
    let (mut acked, mut unknown) = (0, 0);
    for (rid, ack) in attempts.iter() {
        let rc = c
            .add_criterion(&obj, rid, &format!("storm {rid}"))
            .await
            .unwrap_or_else(|e| panic!("retrying {rid} after restart: {e}"));
        match ack {
            Some(a) => {
                acked += 1;
                assert_eq!(
                    rc["receipt"]["replayed"], true,
                    "acknowledged request {rid} was lost by the crash (retry applied afresh)"
                );
                assert_eq!(
                    rc["receipt"]["records"], a["receipt"]["records"],
                    "receipt for {rid} changed across the crash"
                );
                assert_eq!(
                    rc["receipt"]["first_seq"], a["receipt"]["first_seq"],
                    "receipt for {rid} changed across the crash"
                );
            }
            None => unknown += 1,
        }
    }
    eprintln!("{acked} acknowledged, {unknown} in flight at the kill");
    let snap = c.snapshot(&obj).await;
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    for r in records_of(&snap, "criterion") {
        let t = r["data"]["text"].as_str().unwrap_or_default();
        if t.starts_with("storm ") {
            *seen.entry(t.to_owned()).or_default() += 1;
        }
    }
    assert_eq!(
        seen.len(),
        attempts.len(),
        "want exactly one criterion per request id"
    );
    for (t, k) in &seen {
        assert_eq!(*k, 1, "{t:?} exists {k} times");
    }
    check_snapshot_matches_events(&snap, &c.all_events(&obj).await).expect("final");
    check_no_duplicate_records(&c.all_events(&obj).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_then_restart_keeps_data() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await;
    let (obj, _) = c
        .start_objective(&sb.trusted_repo(&d.home).await, "term-seed", &["seed"])
        .await;
    for i in 0..5 {
        c.add_criterion(&obj, &format!("t-{i}"), &format!("crit {i}"))
            .await
            .expect("add");
    }
    let before = c.snapshot(&obj).await;
    drop(c);
    // (The exit status of a graceful stop is asserted, under load, by
    // `sigterm_exits_zero_even_under_cpu_load` in identity.rs.)
    d.term(Duration::from_secs(15))
        .await
        .expect("accordd did not exit on SIGTERM");
    d.restart(&["--no-scheduler"]).await;
    let c = d.api().await;
    assert_eq!(
        before["records"],
        c.snapshot(&obj).await["records"],
        "records changed across graceful restart"
    );
    let rc = c
        .add_criterion(&obj, "t-0", "crit 0")
        .await
        .expect("replay after graceful restart");
    assert_eq!(rc["receipt"]["replayed"], true);
}

// ---------------------------------------------------------------- a connected client survives

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_connected_before_the_restart_keeps_working_after_it() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await; // connected to the first process
    let (obj, _) = c
        .start_objective(&sb.trusted_repo(&d.home).await, "conn-seed", &["seed"])
        .await;
    c.add_criterion(&obj, "before", "written before the restart")
        .await
        .expect("add");
    let instance_before = c.status().await["instance"].clone();
    d.kill9().await;
    // While the service is down the client gets a clean `unavailable`.
    let e = c
        .call("accord_status", Value::Null)
        .await
        .expect_err("service is down");
    assert_eq!(e.code, "unavailable", "{e}");
    d.restart(&["--no-scheduler"]).await;
    // The same client object keeps working: the server holds no session state.
    let st = c
        .call("accord_status", Value::Null)
        .await
        .unwrap_or_else(|e| panic!("status after restart on the old client: {e}"));
    assert_ne!(
        st["instance"], instance_before,
        "the old client still talks to the old instance?"
    );
    let rc = c
        .add_criterion(&obj, "after", "written by the old client after the restart")
        .await
        .unwrap_or_else(|e| panic!("write after restart on the old client: {e}"));
    assert_ne!(rc["receipt"]["replayed"], true);
    let replay = c
        .add_criterion(&obj, "before", "written before the restart")
        .await
        .expect("replay");
    assert_eq!(
        replay["receipt"]["replayed"], true,
        "old request id must replay after the restart"
    );
    let snap = c.snapshot(&obj).await;
    assert_eq!(records_of(&snap, "criterion").len(), 3);
}

// ---------------------------------------------------------------- restart with work in flight

/// Starts accordd with the fake workers, one of which hangs on `hang_kind`,
/// and an objective; waits until that worker is hung inside its attempt.
struct Inflight {
    sb: Sandbox,
    d: Daemon,
    fe: accord_systest::FakeEnv,
    obj: String,
    token: String,
}

async fn inflight(hang: &str, key: &str) -> Inflight {
    let sb = Sandbox::new();
    let (d, fe) = Daemon::start_with_fake(&sb, &[]).await;
    fe.set_control(&json!({key: [hang], "dump_token": true}));
    let c = d.api().await;
    let (obj, _) = c
        .start_objective(
            &sb.trusted_repo(&d.home).await,
            "inflight",
            &["the thing works"],
        )
        .await;
    let kind = hang.to_owned();
    wait_until(
        Duration::from_secs(60),
        &format!("a {hang} worker hung inside its attempt"),
        || {
            let (c, obj, fe_dir, kind) = (c.clone(), obj.clone(), fe.dir.clone(), kind.clone());
            async move {
                std::fs::metadata(fe_dir.join(format!("hung-{kind}.pid"))).is_ok()
                    && c.running_attempt(&obj, &kind).await.is_some()
            }
        },
    )
    .await;
    let token = fe.token_of(hang).expect("worker token file");
    Inflight {
        sb,
        d,
        fe,
        obj,
        token,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_with_worker_hung_mid_attempt_recovers_exactly_once() {
    let mut f = inflight("research", "hang_kinds").await;
    let c = f.d.api().await;
    let att = c
        .running_attempt(&f.obj, "research")
        .await
        .expect("running attempt");
    let att_id = att["id"].as_str().unwrap().to_owned();
    let st = c.status().await;
    assert!(
        st["scheduler_on"] == true && st["running_jobs"] == 1,
        "status while a worker is hung: {st}"
    );
    assert!(
        records_of(&c.snapshot(&f.obj).await, "brief").is_empty(),
        "a brief exists before any worker finished"
    );

    // The worker's token is live now; other guesses are not.
    let url = f.d.url();
    let w = Client::connect(&url, Some(&f.token))
        .await
        .expect("live attempt token connects");
    w.close().await;
    for bad in [
        "wrong-token",
        att["request_id"].as_str().unwrap(),
        &att_id,
        &format!("{}x", f.token),
    ] {
        let e = Client::connect(&url, Some(bad))
            .await
            .expect_err("bad token");
        assert_eq!(e.code, "unauthorized", "{bad:?}: {e}");
        assert!(
            !e.message.contains("token_hash"),
            "error leaks token material: {}",
            e.message
        );
    }

    drop(c);
    f.fe.crash(&mut f.d, "research").await;
    // This start leaves the original running record intact indefinitely.
    // The new daemon must reject the old bearer without waiting for recovery.
    f.d.restart(&["--no-scheduler"]).await;
    let err = Client::connect(&f.d.url(), Some(&f.token))
        .await
        .expect_err("previous daemon's running attempt");
    assert_eq!(err.code, "unauthorized");
    let still_running =
        f.d.api()
            .await
            .running_attempt(&f.obj, "research")
            .await
            .unwrap();
    assert_eq!(still_running["id"], att_id);
    f.d.kill9().await;
    f.d.restart(&[]).await;
    let err = Client::connect(&f.d.url(), Some(&f.token))
        .await
        .expect_err("previous daemon's token during recovery");
    assert_eq!(err.code, "unauthorized");
    let c = f.d.api().await;

    wait_until(
        Duration::from_secs(30),
        "the brief to be recorded after recovery",
        || {
            let (c, obj) = (c.clone(), f.obj.clone());
            async move { !records_of(&c.snapshot(&obj).await, "brief").is_empty() }
        },
    )
    .await;
    c.wait_completed(&f.obj, Duration::from_secs(90)).await;

    let events = c.all_events(&f.obj).await;
    check_no_duplicate_records(&events);
    let by_attempt = |typ: &str| {
        events_of(&events, typ)
            .into_iter()
            .find(|e| e["payload"]["attempt_id"] == json!(att_id))
            .cloned()
    };
    let (unc, rec) = (
        by_attempt("attempt.uncertain"),
        by_attempt("attempt.reconciled"),
    );
    let (unc, rec) = (
        unc.expect("attempt.uncertain for the interrupted attempt"),
        rec.expect("attempt.reconciled for it"),
    );
    assert!(
        unc["seq"].as_i64() < rec["seq"].as_i64(),
        "reconciled before uncertain"
    );
    assert_eq!(
        rec["payload"]["decision"], "abandoned",
        "no receipt, nothing durable: {}",
        rec["payload"]
    );
    assert_eq!(
        events_of(&events, "attempt.uncertain").len(),
        1,
        "attempt.uncertain events"
    );

    let act = c.activity(&f.obj).await;
    let mut attempts: Vec<&Value> = act["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["job_id"] == att["job_id"])
        .collect();
    attempts.sort_by_key(|a| a["n"].as_i64());
    assert_eq!(attempts.len(), 2, "research job attempts: {attempts:?}");
    let (first, second) = (attempts[0], attempts[1]);
    assert_eq!(first["id"], att["id"]);
    assert_eq!(
        (first["state"].as_str(), second["state"].as_str()),
        (Some("abandoned"), Some("succeeded"))
    );
    assert_ne!(
        first["request_id"], second["request_id"],
        "both attempts share a request id"
    );
    assert_eq!(
        first["session_id"], second["session_id"],
        "the retry did not reuse the session"
    );
    let job = c.job(&f.obj, att["job_id"].as_str().unwrap()).await;
    assert!(
        job["state"] == "succeeded" && job["attempts"] == 2,
        "research job: {job}"
    );

    // Exactly one brief, written by the second attempt.
    let snap = c.snapshot(&f.obj).await;
    let briefs = records_of(&snap, "brief");
    assert!(
        briefs.len() == 1 && briefs[0]["rev"] == 1,
        "briefs after recovery: {briefs:?}"
    );
    let h = c.record(briefs[0]["id"].as_str().unwrap(), true).await;
    let revs = h["revisions"].as_array().unwrap();
    assert_eq!(revs.len(), 1);
    let prefix = format!("wrk:{}:", second["id"].as_str().unwrap());
    assert!(
        revs[0]["request_id"].as_str().unwrap().starts_with(&prefix),
        "brief written by request {} , want one derived from the second attempt {prefix}",
        revs[0]["request_id"]
    );
    let runs = f.fe.runs_of("research");
    assert_eq!(
        runs.len(),
        2,
        "the research worker ran {} times, want 2 (the hung one and one retry)",
        runs.len()
    );
    assert!(
        runs[0]["session"] == runs[1]["session"] && runs[1]["resume"] == true,
        "the retry should resume the interrupted session: {:?} / {:?}",
        runs[0],
        runs[1]
    );
    for k in ["brief", "plan", "candidate"] {
        assert_eq!(records_of(&snap, k).len(), 1, "{k} records");
    }
    for j in snap["jobs"].as_array().unwrap() {
        assert_eq!(
            j["state"], "succeeded",
            "job {} ({}) ended {}: {}",
            j["id"], j["kind"], j["state"], j["error"]
        );
    }

    // The old attempt's token is dead for good.
    let e = Client::connect(&f.d.url(), Some(&f.token))
        .await
        .expect_err("old attempt token after restart");
    assert_eq!(
        e.code, "unauthorized",
        "the OLD attempt's token still works after recovery: {e}"
    );
    let _ = &f.sb;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_right_after_a_terminal_report_does_not_rerun_the_job() {
    let mut f = inflight("research", "hang_after_submit").await;
    let c = f.d.api().await;
    // The worker has submitted its brief and is still alive: the attempt is running.
    let att = c
        .running_attempt(&f.obj, "research")
        .await
        .expect("running attempt");
    let briefs = records_of(&c.snapshot(&f.obj).await, "brief").len();
    assert_eq!(
        briefs, 1,
        "the terminal report was not recorded before the kill"
    );
    let brief_id = records_of(&c.snapshot(&f.obj).await, "brief")[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let hist0 = c.record(&brief_id, true).await;
    drop(c);
    f.fe.crash(&mut f.d, "research").await;
    f.d.restart(&[]).await;
    let c = f.d.api().await;
    c.wait_completed(&f.obj, Duration::from_secs(90)).await;

    assert_eq!(
        f.fe.runs_of("research").len(),
        1,
        "research worker ran again after its terminal report was accepted"
    );
    let job = c.job(&f.obj, att["job_id"].as_str().unwrap()).await;
    assert!(
        job["state"] == "succeeded" && job["attempts"] == 1,
        "research job: {job}"
    );
    let events = c.all_events(&f.obj).await;
    check_no_duplicate_records(&events);
    let rec: Vec<_> = events_of(&events, "attempt.reconciled")
        .into_iter()
        .filter(|e| e["payload"]["attempt_id"] == att["id"])
        .collect();
    assert_eq!(rec.len(), 1, "reconciled events for the attempt");
    assert_eq!(
        rec[0]["payload"]["decision"], "succeeded",
        "the receipt exists, so the attempt succeeded: {}",
        rec[0]["payload"]
    );
    assert_eq!(
        hist0,
        c.record(&brief_id, true).await,
        "the brief changed across the restart"
    );
    let act = c.activity(&f.obj).await;
    let a = act["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == att["id"])
        .unwrap();
    assert_eq!(a["state"], "succeeded", "attempt {a}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_does_not_rerun_succeeded_jobs() {
    let mut f = inflight("design", "hang_kinds").await;
    let c = f.d.api().await;
    let act = c.activity(&f.obj).await;
    let research = act["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["kind"] == "research")
        .cloned()
        .expect("research job");
    assert!(
        research["state"] == "succeeded" && research["attempts"] == 1,
        "research before the crash: {research}"
    );
    let snap = c.snapshot(&f.obj).await;
    let briefs = records_of(&snap, "brief");
    assert_eq!(briefs.len(), 1);
    let hist0 = c.record(briefs[0]["id"].as_str().unwrap(), true).await;
    drop(c);
    f.fe.crash(&mut f.d, "design").await;
    f.d.restart(&[]).await;
    let c = f.d.api().await;
    c.wait_completed(&f.obj, Duration::from_secs(90)).await;

    assert_eq!(
        f.fe.runs_of("research").len(),
        1,
        "the succeeded research job was re-run after the restart"
    );
    let rj = c.job(&f.obj, research["id"].as_str().unwrap()).await;
    assert!(rj["state"] == "succeeded" && rj["attempts"] == 1, "{rj}");
    let events = c.all_events(&f.obj).await;
    check_no_duplicate_records(&events);
    let starts = events_of(&events, "job.started")
        .into_iter()
        .filter(|e| e["payload"]["job_id"] == research["id"])
        .count();
    assert_eq!(starts, 1, "research job started {starts} times");
    assert_eq!(
        hist0,
        c.record(briefs[0]["id"].as_str().unwrap(), true).await,
        "the brief changed across the restart"
    );
    assert_eq!(
        events_of(&events, "attempt.reconciled").len(),
        1,
        "only the interrupted design attempt is reconciled"
    );
    assert_eq!(f.fe.runs_of("design").len(), 2, "design runs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_with_a_worker_in_flight_leaves_no_stray_worker() {
    let mut f = inflight("research", "hang_kinds").await;
    let pid = f.fe.hung_pid("research");
    let c = f.d.api().await;
    let att = c
        .running_attempt(&f.obj, "research")
        .await
        .expect("running attempt");
    drop(c);
    let t0 = std::time::Instant::now();
    let st = f.d.term(Duration::from_secs(25)).await.unwrap_or_else(|| {
        panic!(
            "accordd did not stop on SIGTERM with a worker in flight:\n{}",
            f.d.log()
        )
    });
    eprintln!(
        "stop with a worker in flight took {:?} (exit {st})",
        t0.elapsed()
    );
    wait_until(
        Duration::from_secs(10),
        "the hung worker to be stopped with the service",
        || async move { !process_alive(pid) },
    )
    .await;
    assert!(
        f.d.log().contains("left running for recovery"),
        "log does not mention the attempt being left for recovery:\n{}",
        f.d.log()
    );
    f.fe.clear_hung("research");
    f.fe.set_control(&json!({}));
    f.d.restart(&[]).await;
    let c = f.d.api().await;
    c.wait_completed(&f.obj, Duration::from_secs(90)).await;
    let events = c.all_events(&f.obj).await;
    check_no_duplicate_records(&events);
    assert!(
        events_of(&events, "attempt.reconciled")
            .iter()
            .any(|e| e["payload"]["attempt_id"] == att["id"]),
        "the attempt interrupted by SIGTERM was never reconciled"
    );
    assert_eq!(records_of(&c.snapshot(&f.obj).await, "brief").len(), 1);
}
