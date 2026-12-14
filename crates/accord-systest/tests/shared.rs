//! Area A: the shared workspace. The guarantees several independent clients
//! (apps, CLI, agents) rely on when they share one `accordd`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use accord_systest::{
    Api, Daemon, Sandbox, check_snapshot_matches_events, cli, events_of, records_of,
};
use serde_json::{Value, json};
use tokio::sync::{Barrier, Mutex};

fn rec_ref(receipt: &Value, i: usize) -> (String, i64) {
    let r = &receipt["receipt"]["records"][i];
    (
        r["id"].as_str().expect("record id").to_owned(),
        r["rev"].as_i64().expect("record rev"),
    )
}

// ---------------------------------------------------------------- consistent snapshots

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshots_are_consistent_under_concurrent_writes() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let repo = sb.trusted_repo(&d.home).await;
    let (obj_a, _) = api
        .start_objective(&repo, "snap-a", &["criterion zero"])
        .await;
    let (obj_b, _) = api
        .start_objective(&repo, "snap-b", &["noise objective"])
        .await;

    const WRITERS: usize = 6;
    const PER_WRITER: usize = 20;
    const READERS: usize = 3;
    let snaps = Arc::new(Mutex::new(Vec::<Value>::new()));
    let stop = Arc::new(AtomicBool::new(false));

    let mut readers = Vec::new();
    for _ in 0..READERS {
        let cl = d.api().await;
        let (snaps, stop, obj) = (snaps.clone(), stop.clone(), obj_a.clone());
        readers.push(tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let s = cl.snapshot(&obj).await;
                let mut g = snaps.lock().await;
                if g.len() < 600 {
                    g.push(s);
                }
            }
        }));
    }
    let mut writers = Vec::new();
    for w in 0..WRITERS {
        let cl = d.api().await;
        let (a, b) = (obj_a.clone(), obj_b.clone());
        writers.push(tokio::spawn(async move {
            for i in 0..PER_WRITER {
                let rid = format!("w{w}-{i}");
                let added = cl
                    .add_criterion(&a, &format!("{rid}-add"), &format!("criterion {rid}"))
                    .await
                    .unwrap_or_else(|e| panic!("add {rid}: {e}"));
                let (cid, rev) = rec_ref(&added, 0);
                cl.update_criterion(
                    &cid,
                    &format!("{rid}-upd"),
                    &format!("criterion {rid} (edited)"),
                    rev,
                )
                .await
                .unwrap_or_else(|e| panic!("update {rid}: {e}"));
                if i % 3 == 0 {
                    cl.open_finding(&a, &format!("{rid}-find"), &format!("finding {rid}"))
                        .await
                        .unwrap_or_else(|e| panic!("finding {rid}: {e}"));
                }
                cl.add_criterion(&b, &format!("{rid}-noise"), &format!("noise {rid}"))
                    .await
                    .unwrap_or_else(|e| panic!("noise {rid}: {e}"));
            }
        }));
    }
    for w in writers {
        w.await.expect("writer");
    }
    stop.store(true, Ordering::Relaxed);
    for r in readers {
        r.await.expect("reader");
    }

    let events = api.all_events(&obj_a).await;
    let snaps = snaps.lock().await;
    let mut cursors = std::collections::BTreeSet::new();
    for (i, s) in snaps.iter().enumerate() {
        cursors.insert(s["cursor"].as_i64().unwrap_or(-1));
        if let Err(e) = check_snapshot_matches_events(s, &events) {
            panic!("snapshot #{i} torn: {e}");
        }
    }
    eprintln!(
        "{} snapshots checked, {} distinct cursors",
        snaps.len(),
        cursors.len()
    );
    assert!(
        cursors.len() >= 5,
        "only {} distinct snapshot cursors observed; the test did not overlap reads with writes",
        cursors.len()
    );
    let fin = api.snapshot(&obj_a).await;
    check_snapshot_matches_events(&fin, &events).expect("final snapshot");
    let crits = records_of(&fin, "criterion");
    assert_eq!(crits.len(), 1 + WRITERS * PER_WRITER, "criteria count");
    for c in crits {
        if c["data"]["text"]
            .as_str()
            .unwrap_or_default()
            .starts_with("criterion w")
        {
            assert_eq!(c["rev"], 2, "criterion {} not at rev 2", c["data"]["text"]);
        }
    }
}

// ---------------------------------------------------------------- independent cursors

fn seqs(page: &Value) -> Vec<i64> {
    page["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| e["seq"].as_i64().expect("seq"))
        .collect()
}

fn strictly_increasing(v: &[i64]) {
    for w in v.windows(2) {
        assert!(
            w[1] > w[0],
            "events not strictly ordered: seq {} then {}",
            w[0],
            w[1]
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_cursors_and_read_only_reads() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await;
    let repo = sb.trusted_repo(&d.home).await;
    let (obj_a, _) = c.start_objective(&repo, "cur-a", &["A zero"]).await;
    let (obj_b, _) = c.start_objective(&repo, "cur-b", &["B zero"]).await;
    for i in 0..11 {
        c.add_criterion(&obj_a, &format!("a-{i}"), &format!("A criterion {i}"))
            .await
            .expect("add a");
    }
    for i in 0..6 {
        c.add_criterion(&obj_b, &format!("b-{i}"), &format!("B criterion {i}"))
            .await
            .expect("add b");
    }
    const CLAUDE: &str = "app:claude";
    const GPT: &str = "app:chatgpt";
    let ev = |consumer: &'static str, scope: String, limit: i64| {
        let c = c.clone();
        async move {
            let mut a = json!({"consumer": consumer, "limit": limit});
            if !scope.is_empty() {
                a["objective_id"] = json!(scope);
            }
            c.ok("accord_events", a).await
        }
    };

    // A bounded first page.
    let p1 = ev(CLAUDE, obj_a.clone(), 5).await;
    assert_eq!(
        p1["events"].as_array().map(Vec::len),
        Some(5),
        "page 1: {p1}"
    );
    assert_eq!(p1["more"], true);
    assert_eq!(p1["cursor"], 0);
    let s1 = seqs(&p1);
    assert_eq!(
        p1["next_seq"].as_i64(),
        s1.last().copied(),
        "next_seq is the last event's seq"
    );
    strictly_increasing(&s1);
    for e in p1["events"].as_array().unwrap() {
        assert_eq!(
            e["objective_id"],
            json!(obj_a),
            "scoped consumer saw a foreign event: {e}"
        );
    }
    // Reading never moves the cursor: the same page comes back.
    let p1b = ev(CLAUDE, obj_a.clone(), 5).await;
    assert_eq!(
        p1["events"], p1b["events"],
        "re-reading without ack changed the result"
    );
    assert_eq!(p1b["cursor"], 0);

    // A different consumer has its own position and scope.
    let g1 = ev(GPT, obj_b.clone(), 4).await;
    assert_eq!(
        (
            g1["cursor"].as_i64(),
            g1["events"].as_array().map(Vec::len),
            g1["more"].as_bool()
        ),
        (Some(0), Some(4), Some(true))
    );
    for e in g1["events"].as_array().unwrap() {
        assert_eq!(
            e["objective_id"],
            json!(obj_b),
            "chatgpt saw a foreign event"
        );
    }

    // Ack moves only that consumer.
    let next1 = p1["next_seq"].as_i64().unwrap();
    let r = c
        .ok(
            "accord_ack",
            json!({"consumer": CLAUDE, "objective_id": obj_a, "seq": next1}),
        )
        .await;
    assert_eq!(r["cursor"].as_i64(), Some(next1));
    let g = ev(GPT, obj_b.clone(), 4).await;
    assert_eq!(g["cursor"], 0, "acking app:claude moved app:chatgpt");
    assert_eq!(g["events"], g1["events"]);
    let p2 = ev(CLAUDE, obj_a.clone(), 5).await;
    assert_eq!(p2["cursor"].as_i64(), Some(next1));
    assert!(
        seqs(&p2)[0] > next1,
        "page 2 should start after seq {next1}"
    );

    // Acks never go backwards ...
    let r = c
        .ok(
            "accord_ack",
            json!({"consumer": CLAUDE, "objective_id": obj_a, "seq": 1}),
        )
        .await;
    assert_eq!(
        r["cursor"].as_i64(),
        Some(next1),
        "backwards ack changed the cursor"
    );
    // ... nor past the newest event.
    let st = c.status().await;
    let r = c
        .ok(
            "accord_ack",
            json!({"consumer": "app:overshoot", "seq": 1i64 << 40}),
        )
        .await;
    assert_eq!(
        r["cursor"], st["last_event_seq"],
        "overshooting ack must clamp to the newest event"
    );

    // The objective scope is fixed when the cursor is created.
    for (what, args, code) in [
        (
            "other scope",
            json!({"consumer": CLAUDE, "objective_id": obj_b}),
            "invalid",
        ),
        ("no scope", json!({"consumer": CLAUDE}), "invalid"),
    ] {
        let e = c.err("accord_events", args).await;
        assert_eq!(e.code, code, "{what}: {} {}", e.code, e.message);
    }
    let e = c
        .err(
            "accord_ack",
            json!({"consumer": CLAUDE, "objective_id": obj_b, "seq": 3}),
        )
        .await;
    assert_eq!(e.code, "invalid", "ack with another scope: {}", e.message);
    let e = c
        .err(
            "accord_events",
            json!({"consumer": "app:ghost", "objective_id": "obj_doesnotexist"}),
        )
        .await;
    assert_eq!(
        e.code, "not_found",
        "unknown objective scope: {}",
        e.message
    );
    let e = c.err("accord_events", json!({})).await;
    assert!(
        e.code == "invalid" || e.code == "invalid_arguments",
        "events without a consumer: {} {}",
        e.code,
        e.message
    );

    // Page claude to the end acking each page: no gaps, no duplicates.
    let mut got = s1.clone();
    for pages in 0.. {
        assert!(pages < 100, "paging does not terminate");
        let pg = ev(CLAUDE, obj_a.clone(), 5).await;
        let s = seqs(&pg);
        if s.is_empty() {
            assert_eq!(pg["more"], false, "empty page claims more");
            break;
        }
        assert!(s.len() <= 5, "limit ignored: {} events", s.len());
        strictly_increasing(&s);
        got.extend(&s);
        let next = pg["next_seq"].as_i64().unwrap();
        let ar = c
            .ok(
                "accord_ack",
                json!({"consumer": CLAUDE, "objective_id": obj_a, "seq": next}),
            )
            .await;
        assert_eq!(ar["cursor"].as_i64(), Some(next));
        if pg["more"] != true {
            break;
        }
    }
    let want: Vec<i64> = c
        .all_events(&obj_a)
        .await
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(got, want, "paged sequence differs from the full log");
    // chatgpt is still at 0, with its own objective's events only.
    let g = ev(GPT, obj_b.clone(), 500).await;
    assert!(
        g["cursor"] == 0 && seqs(&g).len() >= 7,
        "chatgpt cursor moved or lost events: {g}"
    );

    // Service-wide events (service.started) are for unscoped consumers only.
    let all = ev("app:all", String::new(), 500).await;
    assert!(
        all["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "service.started"),
        "unscoped consumer did not see service.started"
    );
    for e in c.all_events(&obj_a).await {
        assert!(
            e["type"] != "service.started" && e["objective_id"] == json!(obj_a),
            "objective-scoped log contains a foreign event {e}"
        );
    }
    // An explicit `after` is a peek that leaves the cursor alone.
    let pk = c
        .ok(
            "accord_events",
            json!({"consumer": GPT, "objective_id": obj_b, "after": 0, "limit": 2}),
        )
        .await;
    assert_eq!(
        (pk["cursor"].as_i64(), seqs(&pk).len()),
        (Some(0), 2),
        "peek: {pk}"
    );

    // Reading never schedules work or appends events.
    let before = c.status().await;
    let act_before = c.activity(&obj_a).await;
    for _ in 0..3 {
        ev(CLAUDE, obj_a.clone(), 10).await;
        ev(GPT, obj_b.clone(), 10).await;
        c.snapshot(&obj_a).await;
        for v in [
            "overview",
            "design",
            "decisions",
            "work",
            "findings",
            "acceptance",
        ] {
            c.ok("accord_board", json!({"objective_id": obj_a, "view": v}))
                .await;
        }
        c.record(&obj_a, true).await;
        c.ok("accord_list_objectives", Value::Null).await;
        c.activity(&obj_a).await;
        c.ok("accord_questions", Value::Null).await;
        let out = cli(&d.home, &["board", &obj_a, "acceptance"]).await;
        assert_eq!(out.code, 0, "cli board: {}", out.stderr);
    }
    let after = c.status().await;
    for k in [
        "last_event_seq",
        "queued_jobs",
        "running_jobs",
        "open_questions",
    ] {
        assert_eq!(
            before[k], after[k],
            "reads changed {k}: {before} -> {after}"
        );
    }
    assert_eq!(
        act_before,
        c.activity(&obj_a).await,
        "reads changed activity"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_events_ack_and_cursors() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let (obj, _) = api
        .start_objective(&sb.trusted_repo(&d.home).await, "clievents", &["first"])
        .await;
    for i in 0..6 {
        api.add_criterion(&obj, &format!("r{i}"), &format!("crit {i}"))
            .await
            .expect("add");
    }
    let r = cli(
        &d.home,
        &[
            "events",
            "--consumer",
            "cli:one",
            "--objective",
            &obj,
            "--limit",
            "3",
            "--ack",
        ],
    )
    .await;
    assert_eq!(r.code, 0, "events: {}", r.stderr);
    let pg1 = r.json();
    assert_eq!(
        (
            seqs(&pg1).len(),
            pg1["more"].as_bool(),
            pg1["cursor"].as_i64()
        ),
        (3, Some(true), Some(0)),
        "{pg1}"
    );
    let next1 = pg1["next_seq"].as_i64().unwrap();
    assert!(
        r.stderr
            .contains(&format!("acknowledged through seq {next1}")),
        "stderr does not confirm the ack: {:?}",
        r.stderr
    );
    let args = [
        "events",
        "--consumer",
        "cli:one",
        "--objective",
        &obj,
        "--limit",
        "3",
    ];
    let pg2 = cli(&d.home, &args).await.json();
    assert_eq!(
        pg2["cursor"].as_i64(),
        Some(next1),
        "second page does not follow the first"
    );
    assert!(seqs(&pg2)[0] > next1);
    // Without --ack the cursor stays put.
    assert_eq!(
        pg2,
        cli(&d.home, &args).await.json(),
        "repeating events without --ack changed the page"
    );
    // ack is monotonic.
    let ar = cli(
        &d.home,
        &[
            "ack",
            "--consumer",
            "cli:one",
            "--objective",
            &obj,
            "--seq",
            "0",
        ],
    )
    .await
    .json();
    assert_eq!(
        ar["cursor"].as_i64(),
        Some(next1),
        "ack 0 moved the cursor backwards"
    );
    // The scope is sticky; the CLI surfaces the error with a nonzero exit code.
    let r = cli(&d.home, &["events", "--consumer", "cli:one"]).await;
    assert!(
        r.code == 1 && r.stderr.contains("invalid"),
        "scope mismatch via CLI: code={} stderr={:?}",
        r.code,
        r.stderr
    );
}

// ---------------------------------------------------------------- duplicate requests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_requests_apply_once() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let repo = sb.trusted_repo(&d.home).await;
    let (obj, _) = api.start_objective(&repo, "dup-base", &["base"]).await;

    const CLIENTS: usize = 5;
    let mut cls = Vec::new();
    for _ in 0..CLIENTS {
        cls.push(d.api().await);
    }
    for round in 0..8 {
        let rid = format!("dup-{round}");
        let text = format!("duplicated criterion {round}");
        let barrier = Arc::new(Barrier::new(CLIENTS));
        let mut hs = Vec::new();
        for cl in &cls {
            let (cl, obj, rid, text, b) = (
                cl.clone(),
                obj.clone(),
                rid.clone(),
                text.clone(),
                barrier.clone(),
            );
            hs.push(tokio::spawn(async move {
                b.wait().await;
                cl.add_criterion(&obj, &rid, &text).await
            }));
        }
        let mut rcs = Vec::new();
        for (i, h) in hs.into_iter().enumerate() {
            rcs.push(
                h.await
                    .expect("join")
                    .unwrap_or_else(|e| panic!("round {round} client {i}: {e}")),
            );
        }
        let replayed = rcs
            .iter()
            .filter(|r| r["receipt"]["replayed"] == true)
            .count();
        assert_eq!(
            replayed,
            CLIENTS - 1,
            "round {round}: {replayed} of {CLIENTS} receipts replayed, want exactly {}",
            CLIENTS - 1
        );
        let strip = |v: &Value| {
            let mut v = v.clone();
            v["receipt"].as_object_mut().unwrap().remove("replayed");
            v
        };
        for r in &rcs {
            assert_eq!(strip(&rcs[0]), strip(r), "round {round}: receipts differ");
        }
        let snap = api.snapshot(&obj).await;
        let mine: Vec<&Value> = records_of(&snap, "criterion")
            .into_iter()
            .filter(|r| r["data"]["text"] == json!(text))
            .collect();
        assert_eq!(
            mine.len(),
            1,
            "round {round}: {} criteria with text {text:?}, want 1",
            mine.len()
        );
        assert_eq!(
            mine[0]["rev"], 1,
            "duplicate application bumped the revision"
        );
        let events = api.all_events(&obj).await;
        let created = events
            .iter()
            .filter(|e| e["request_id"] == json!(rid) && e["type"] == "record.created")
            .count();
        assert_eq!(
            created, 1,
            "round {round}: {created} record.created events for the request, want 1"
        );
    }

    // Same ID, different content.
    let e = api
        .add_criterion(&obj, "dup-0", "something else entirely")
        .await
        .expect_err("reuse");
    assert_eq!(e.code, "request_id_reuse", "{e}");
    // ... also when the same text goes to a different objective.
    let (obj2, _) = api.start_objective(&repo, "dup-second", &["second"]).await;
    let e = api
        .add_criterion(&obj2, "dup-0", "duplicated criterion 0")
        .await
        .expect_err("reuse 2");
    assert_eq!(e.code, "request_id_reuse", "{e}");

    // objective.create duplicated concurrently creates one objective.
    let before = api.ok("accord_list_objectives", Value::Null).await["objectives"]
        .as_array()
        .unwrap()
        .len();
    let barrier = Arc::new(Barrier::new(3));
    let mut hs = Vec::new();
    for cl in cls.iter().take(3) {
        let (cl, repo, b) = (cl.clone(), repo.clone(), barrier.clone());
        hs.push(tokio::spawn(async move {
            b.wait().await;
            cl.ok(
                "accord_start_objective",
                json!({"title": "dup objective", "description": "d", "repo_path": repo,
                       "request_id": "create-dup", "criteria": [{"text": "c"}]}),
            )
            .await
        }));
    }
    let mut ids = Vec::new();
    for h in hs {
        ids.push(
            h.await.expect("join")["objective_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let after = api.ok("accord_list_objectives", Value::Null).await["objectives"]
        .as_array()
        .unwrap()
        .len();
    assert!(
        after == before + 1 && ids[0] == ids[1] && ids[1] == ids[2],
        "concurrent duplicate objective.create: {before} -> {after} objectives, ids {ids:?}"
    );

    // A replay still applies the (monotonic) cursor ack. A cursor created by
    // a report ack is unscoped.
    let ack_rep = |seq: i64| {
        let api = api.clone();
        let obj = obj.clone();
        async move {
            api.ok(
                "accord_report",
                json!({
                    "request_id": "ack-carrier", "objective_id": obj, "consumer": "app:replayer",
                    "last_processed_seq": seq,
                    "changes": [{"op": "criterion.add", "data": {"text": "ack carrier", "required": true, "check": "system"}}],
                }),
            )
            .await
        }
    };
    let cursor_of = || {
        let api = api.clone();
        async move {
            api.ok(
                "accord_events",
                json!({"consumer": "app:replayer", "limit": 1}),
            )
            .await["cursor"]
                .as_i64()
                .unwrap()
        }
    };
    ack_rep(4).await;
    assert_eq!(cursor_of().await, 4, "report ack");
    let rc = ack_rep(6).await;
    assert_eq!(rc["receipt"]["replayed"], true, "replay not flagged");
    assert_eq!(
        cursor_of().await,
        6,
        "replayed report did not apply its ack"
    );
    ack_rep(2).await;
    assert_eq!(
        cursor_of().await,
        6,
        "replayed report moved the cursor backwards"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_requests_via_cli() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let repo = sb.trusted_repo(&d.home).await;
    let repo_s = repo.to_str().unwrap().to_owned();
    let create = |rid: &'static str, title: &'static str| {
        let (home, repo_s) = (d.home.clone(), repo_s.clone());
        async move {
            cli(
                &home,
                &[
                    "objective",
                    "create",
                    "--title",
                    title,
                    "--description",
                    "d",
                    "--repo",
                    &repo_s,
                    "--criterion",
                    "it works",
                    "--request-id",
                    rid,
                ],
            )
            .await
        }
    };
    let r1 = create("cli-create-1", "CLI objective").await;
    assert_eq!(r1.code, 0, "create: {}", r1.stderr);
    let r2 = create("cli-create-1", "CLI objective").await;
    assert_eq!(r2.code, 0, "replayed create: {}", r2.stderr);
    let (o1, o2) = (r1.json(), r2.json());
    assert_eq!(
        (o1["request_id"].as_str(), o2["request_id"].as_str()),
        (Some("cli-create-1"), Some("cli-create-1"))
    );
    assert_eq!(o1["receipt"]["objective_id"], o2["receipt"]["objective_id"]);
    assert!(
        o1["receipt"]["replayed"] != true && o2["receipt"]["replayed"] == true,
        "replayed flags: {o1} / {o2}"
    );
    let n = api.ok("accord_list_objectives", Value::Null).await["objectives"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(n, 1, "objectives after a replayed create");
    let r = create("cli-create-1", "A different title").await;
    assert!(
        r.code == 1 && r.stderr.contains("request_id_reuse"),
        "reuse via CLI: code={} stderr={:?}",
        r.code,
        r.stderr
    );

    let obj = o1["receipt"]["objective_id"].as_str().unwrap().to_owned();
    let add = |rid: &'static str, text: &'static str| {
        let (home, obj) = (d.home.clone(), obj.clone());
        async move {
            cli(
                &home,
                &[
                    "criterion",
                    "add",
                    "--objective",
                    &obj,
                    "--text",
                    text,
                    "--request-id",
                    rid,
                ],
            )
            .await
        }
    };
    let r = add("cli-c1", "cli dup").await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    let again = add("cli-c1", "cli dup").await;
    assert!(
        again.code == 0 && again.json()["receipt"]["replayed"] == true,
        "replayed criterion add: {again:?}"
    );
    let r = add("cli-c1", "other text").await;
    assert!(
        r.code == 1
            && r.stderr.contains("request_id_reuse")
            && r.stderr.contains("request_id: cli-c1"),
        "reuse: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    let snap = api.snapshot(&obj).await;
    let texts: Vec<&str> = records_of(&snap, "criterion")
        .iter()
        .filter_map(|r| r["data"]["text"].as_str())
        .collect();
    assert_eq!(
        texts.iter().filter(|t| **t == "cli dup").count(),
        1,
        "criteria: {texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| **t == "other text").count(),
        0,
        "criteria: {texts:?}"
    );
    // Without --request-id one is generated and printed; two runs are two changes.
    let args = [
        "criterion",
        "add",
        "--objective",
        obj.as_str(),
        "--text",
        "generated",
    ];
    let g1 = cli(&d.home, &args).await.json();
    let g2 = cli(&d.home, &args).await.json();
    let (a, b) = (
        g1["request_id"].as_str().unwrap_or_default(),
        g2["request_id"].as_str().unwrap_or_default(),
    );
    assert!(
        !a.is_empty() && a != b,
        "generated request ids: {a:?} {b:?}"
    );
}

// ---------------------------------------------------------------- conflicting edits

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflicting_edits_exactly_one_wins() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await;
    let (obj, _) = c
        .start_objective(&sb.trusted_repo(&d.home).await, "conf-seed", &["seed"])
        .await;
    let added = c
        .add_criterion(&obj, "c-seed", "contested")
        .await
        .expect("add");
    let (cid, _) = rec_ref(&added, 0);
    let (a, b) = (d.api().await, d.api().await);
    let mut rev = 1i64;
    let mut history: Vec<String> = Vec::new();
    for round in 0..8 {
        let barrier = Arc::new(Barrier::new(2));
        let text_a = format!("A wins round {round}");
        let text_b = format!("B wins round {round}");
        let spawn = |cl: Api, tag: &'static str, text: String| {
            let (cid, barrier) = (cid.clone(), barrier.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                cl.update_criterion(&cid, &format!("u{tag}-{round}"), &text, rev)
                    .await
            })
        };
        let (ha, hb) = (
            spawn(a.clone(), "a", text_a.clone()),
            spawn(b.clone(), "b", text_b.clone()),
        );
        let (ra, rb) = (ha.await.expect("join"), hb.await.expect("join"));
        assert!(
            ra.is_ok() != rb.is_ok(),
            "round {round}: want exactly one winner, got a={ra:?} b={rb:?}"
        );
        let (loser, winner_text) = match (ra, rb) {
            (Ok(_), Err(e)) => (e, text_a),
            (Err(e), Ok(_)) => (e, text_b),
            _ => unreachable!(),
        };
        assert_eq!(loser.code, "conflict", "loser: {loser}");
        let det = &loser.details.clone().expect("conflict details")["details"][&cid];
        assert!(
            det["expected"] == json!(rev) && det["actual"] == json!(rev + 1),
            "conflict details {:?}, want expected={rev} actual={}",
            loser.details,
            rev + 1
        );
        let cur = c.record(&cid, false).await;
        assert_eq!(cur["record"]["rev"], json!(rev + 1), "after the race");
        assert_eq!(
            cur["record"]["data"]["text"],
            json!(winner_text),
            "record must hold the winner's text"
        );
        // Re-read and retry with a NEW request ID succeeds.
        let retry_text = format!("retry after round {round}");
        c.update_criterion(&cid, &format!("retry-{round}"), &retry_text, rev + 1)
            .await
            .unwrap_or_else(|e| panic!("retry after conflict: {e}"));
        rev += 2;
        history.push(winner_text);
        history.push(retry_text);
    }
    let full = c.record(&cid, true).await;
    let revs = full["revisions"].as_array().unwrap();
    assert_eq!(
        (revs.len() as i64, full["record"]["rev"].as_i64()),
        (rev, Some(rev)),
        "history length"
    );
    let mut reqs = std::collections::BTreeSet::new();
    for (i, r) in revs.iter().enumerate() {
        assert_eq!(r["rev"].as_i64(), Some(i as i64 + 1));
        assert!(
            reqs.insert(r["request_id"].as_str().unwrap().to_owned()),
            "request produced two revisions"
        );
        if i > 0 {
            assert_eq!(
                r["data"]["text"].as_str(),
                Some(history[i - 1].as_str()),
                "revision {} text (the loser's edit must never appear)",
                r["rev"]
            );
        }
    }

    // A stale pin in `expected` conflicts too.
    let e = c
        .err(
            "accord_report",
            json!({"request_id": "stale-map", "objective_id": obj, "expected": {cid.clone(): 1},
                   "changes": [{"op": "criterion.add", "data": {"text": "never", "required": true, "check": "system"}}]}),
        )
        .await;
    assert_eq!(e.code, "conflict", "{e}");
    assert!(
        format!("{:?}", e.details).contains(&cid),
        "conflict details do not name {cid}: {:?}",
        e.details
    );

    // Same via the CLI: nonzero exit, details and hint on stderr, request ID retained.
    let r = cli(
        &d.home,
        &[
            "criterion",
            "update",
            &cid,
            "--text",
            "from cli",
            "--expected-rev",
            "1",
            "--request-id",
            "cli-stale",
        ],
    )
    .await;
    assert!(
        r.code == 1
            && r.stderr.contains("conflict")
            && r.stderr.contains("\"expected\":1")
            && r.stderr.contains("\"actual\"")
            && r.stderr.contains("request_id: cli-stale"),
        "CLI conflict output: code={} stderr={:?}",
        r.code,
        r.stderr
    );
    let r = cli(
        &d.home,
        &[
            "criterion",
            "update",
            &cid,
            "--text",
            "from cli",
            "--request-id",
            "cli-fresh",
        ],
    )
    .await;
    assert_eq!(
        r.code, 0,
        "CLI update at the current revision failed: {}",
        r.stderr
    );
}

// ---------------------------------------------------------------- atomic reports

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_report_leaves_nothing_behind() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await;
    let (obj, _) = c
        .start_objective(&sb.trusted_repo(&d.home).await, "atom-seed", &["seed"])
        .await;
    let added = c
        .add_criterion(&obj, "c-seed", "existing")
        .await
        .expect("add");
    let (cid, _) = rec_ref(&added, 0);
    let good = |text: String| json!({"op": "criterion.add", "data": {"text": text, "required": true, "check": "system"}});
    let crit = json!({"text": "x", "required": true, "check": "system"});
    let cases: Vec<(&str, &[&str], Value)> = vec![
        (
            "invalid payload",
            &["invalid"],
            json!({"op": "criterion.add", "data": {"text": "  ", "required": true}}),
        ),
        (
            "unknown op",
            &["invalid", "invalid_arguments"],
            json!({"op": "criterion.explode"}),
        ),
        (
            "stale expected_rev",
            &["conflict"],
            json!({"op": "criterion.update", "id": cid, "expected_rev": 99, "data": crit}),
        ),
        (
            "persona not permitted",
            &["forbidden"],
            json!({"op": "brief.put", "data": {"summary": "s", "body": "b"}}),
        ),
        (
            "bad finding route",
            &["invalid"],
            json!({"op": "finding.open", "data": {"title": "t", "route": "nonsense", "severity": "blocking"}}),
        ),
        (
            "unknown record",
            &["not_found"],
            json!({"op": "criterion.update", "id": "crit_nope", "expected_rev": 1, "data": crit}),
        ),
    ];
    for (i, (name, codes, last)) in cases.into_iter().enumerate() {
        let before_snap = c.snapshot(&obj).await;
        let before_st = c.status().await;
        let rid = format!("multi-{i}");
        let e = c
            .err(
                "accord_report",
                json!({"request_id": rid, "objective_id": obj,
                       "changes": [good(format!("{rid} first")), good(format!("{rid} second")), last]}),
            )
            .await;
        assert!(
            codes.contains(&e.code.as_str()),
            "{name}: error code {:?}, want one of {codes:?} ({})",
            e.code,
            e.message
        );
        let after_snap = c.snapshot(&obj).await;
        let after_st = c.status().await;
        assert_eq!(
            before_snap["records"], after_snap["records"],
            "{name}: records changed by a failed report"
        );
        assert_eq!(
            before_snap["jobs"], after_snap["jobs"],
            "{name}: jobs changed by a failed report"
        );
        assert_eq!(
            before_st["last_event_seq"], after_st["last_event_seq"],
            "{name}: events were appended by a failed report"
        );
        // No receipt was stored: the same request ID with other content is not
        // a "reuse" and is applied normally.
        let rc = c
            .ok(
                "accord_report",
                json!({"request_id": rid, "objective_id": obj, "changes": [good(format!("{rid} fixed"))]}),
            )
            .await;
        assert_ne!(
            rc["receipt"]["replayed"], true,
            "{name}: resubmission treated as a replay: a receipt was left behind"
        );
    }
    let events = c.all_events(&obj).await;
    assert_eq!(
        events_of(&events, "report.accepted")
            .iter()
            .filter(|e| e["request_id"]
                .as_str()
                .is_some_and(|r| r.starts_with("multi-")))
            .count(),
        6
    );
}
