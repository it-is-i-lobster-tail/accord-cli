//! Area D: backup. `accord backup` yields the database and the artifacts
//! together; a fresh `accordd` on a copy serves the same data; a backup
//! taken during writes is internally consistent.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use accord_systest::{
    Api, Daemon, Sandbox, check_snapshot_matches_events, cli, records_of, wait_until,
};
use serde_json::{Value, json};

fn count_files(dir: &Path) -> usize {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                n += count_files(&p);
            } else {
                n += 1;
            }
        }
    }
    n
}

fn without_cursor(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("cursor");
    }
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_holds_database_and_artifacts_together_and_restores() {
    let sb = Sandbox::new();
    let (d, _fe) = Daemon::start_with_fake(&sb, &[]).await;
    let c = d.api().await;
    let (obj, _) = c
        .start_objective(
            &sb.trusted_repo(&d.home).await,
            "bk-obj",
            &["works end to end"],
        )
        .await;
    c.wait_completed(&obj, Duration::from_secs(90)).await;
    let note = c
        .ok(
            "accord_put_artifact",
            json!({"name": "note.txt", "content": "hello from before the backup\n"}),
        )
        .await;

    let bk = sb.path("backup");
    let r = cli(&d.home, &["backup", bk.to_str().unwrap()]).await;
    assert_eq!(r.code, 0, "backup: {}", r.stderr);
    let res = r.json();
    assert_eq!(res["dir"], json!(bk), "backup dir");
    let db = std::fs::metadata(bk.join("accord.sqlite3")).expect("backup database");
    assert!(
        db.len() > 0 && Some(db.len() as i64) == res["db_bytes"].as_i64(),
        "backup database size {} vs {res}",
        db.len()
    );
    let n = count_files(&bk.join("artifacts"));
    assert!(
        n > 0 && Some(n as i64) == res["artifacts"].as_i64(),
        "backup has {n} artifact files, result says {res}"
    );
    // A backup never goes into a directory that already has content.
    let again = cli(&d.home, &["backup", bk.to_str().unwrap()]).await;
    assert_ne!(
        again.code, 0,
        "second backup into a non-empty directory succeeded"
    );
    // Every artifact the live workspace references is in the backup.
    let mut refs = vec![note["sha256"].as_str().unwrap().to_owned()];
    let act = c.activity(&obj).await;
    for a in act["attempts"].as_array().unwrap() {
        if let Some(sha) = a["log"]["sha256"].as_str() {
            refs.push(sha.to_owned());
        }
    }
    let snap = c.snapshot(&obj).await;
    for ev in records_of(&snap, "evidence") {
        for art in ev["data"]["artifacts"].as_array().into_iter().flatten() {
            refs.push(art["sha256"].as_str().unwrap().to_owned());
        }
    }
    assert!(
        refs.len() >= 10,
        "expected the note, worker logs and evidence artifacts, got {}",
        refs.len()
    );
    for sha in &refs {
        assert!(
            bk.join("artifacts").join(&sha[..2]).join(sha).exists(),
            "artifact {sha} referenced by the workspace is not in the backup"
        );
    }

    // Restore: a copy of the backup is a complete workspace.
    let restored = sb.path("restored");
    let out = std::process::Command::new("cp")
        .arg("-a")
        .arg(&bk)
        .arg(&restored)
        .output()
        .expect("cp");
    assert!(
        out.status.success(),
        "cp -a: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let d2 = Daemon::start(&restored, &["--no-scheduler"]).await;
    let c2 = d2.api().await;
    let (o1, o2) = (
        c.ok("accord_list_objectives", Value::Null).await,
        c2.ok("accord_list_objectives", Value::Null).await,
    );
    assert_eq!(o1, o2, "restored objectives differ");
    assert_eq!(o2["objectives"].as_array().unwrap().len(), 1);
    let (s1, s2) = (c.snapshot(&obj).await, c2.snapshot(&obj).await);
    for k in ["records", "jobs", "assignments"] {
        assert_eq!(s1[k], s2[k], "restored snapshot differs in {k}");
    }
    assert_eq!(
        c.all_events(&obj).await,
        c2.all_events(&obj).await,
        "restored event log differs"
    );
    for sha in &refs {
        let a = c
            .ok("accord_evidence", json!({"sha256": sha, "raw": true}))
            .await;
        let b = c2
            .ok("accord_evidence", json!({"sha256": sha, "raw": true}))
            .await;
        assert_eq!(
            a["content_base64"], b["content_base64"],
            "artifact {sha}: original vs restored"
        );
    }
    for v in [
        "overview",
        "work",
        "acceptance",
        "decisions",
        "design",
        "findings",
    ] {
        let v1 = c
            .ok("accord_board", json!({"objective_id": obj, "view": v}))
            .await;
        let v2 = c2
            .ok("accord_board", json!({"objective_id": obj, "view": v}))
            .await;
        assert_eq!(
            without_cursor(v1),
            without_cursor(v2),
            "view {v} differs after restore"
        );
    }
    // The restored workspace is writable and independent.
    c2.add_criterion(&obj, "post-restore", "added after restoring")
        .await
        .expect("write to the restored workspace");
    let (n1, n2) = (
        c.snapshot(&obj).await["records"].as_array().unwrap().len(),
        c2.snapshot(&obj).await["records"].as_array().unwrap().len(),
    );
    assert_eq!(n2, n1 + 1, "records: original {n1}, restored+1 {n2}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_tool_defaults_to_a_timestamped_directory_under_backups() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let c = d.api().await;
    c.ok(
        "accord_put_artifact",
        json!({"name": "a.txt", "content": "a"}),
    )
    .await;
    let r = c.ok("accord_backup", json!({})).await;
    let dir = std::path::PathBuf::from(r["dir"].as_str().expect("dir"));
    assert!(
        dir.starts_with(d.home.join("backups")),
        "default backup dir {dir:?} is not under backups/"
    );
    assert!(
        dir.join("accord.sqlite3").exists() && r["artifacts"] == 1,
        "{r}"
    );
    // The backup never contains the user's token.
    assert!(
        !dir.join("user.token").exists(),
        "the backup contains user.token"
    );
    let leak = d.token();
    let db = std::fs::read(dir.join("accord.sqlite3")).unwrap();
    assert!(
        !db.windows(leak.len()).any(|w| w == leak.as_bytes()),
        "the user token is stored in the database"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_during_writes_is_consistent() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let api = d.api().await;
    let (obj, _) = api
        .start_objective(&sb.trusted_repo(&d.home).await, "bkw-seed", &["seed"])
        .await;
    let stop = Arc::new(AtomicBool::new(false));
    let mut hs = Vec::new();
    for w in 0..4 {
        let (cl, stop, obj) = (d.api().await, stop.clone(), obj.clone());
        hs.push(tokio::spawn(async move {
            let mut i = 0;
            while !stop.load(Ordering::Relaxed) {
                let rid = format!("bk-{w}-{i}");
                let rc = cl
                    .add_criterion(&obj, &rid, &rid)
                    .await
                    .unwrap_or_else(|e| panic!("write: {e}"));
                let r = &rc["receipt"]["records"][0];
                let _ = cl
                    .update_criterion(
                        r["id"].as_str().unwrap(),
                        &format!("{rid}-u"),
                        &format!("{rid} edited"),
                        r["rev"].as_i64().unwrap(),
                    )
                    .await;
                i += 1;
            }
        }));
    }
    wait_until(Duration::from_secs(20), "writes to start", || {
        let api = api.clone();
        async move { api.status().await["last_event_seq"].as_i64().unwrap_or(0) > 30 }
    })
    .await;
    let mut dirs = Vec::new();
    for i in 0..3 {
        let bk = sb.path(&format!("bk{i}"));
        let r = cli(&d.home, &["backup", bk.to_str().unwrap()]).await;
        assert_eq!(r.code, 0, "backup {i}: {}", r.stderr);
        dirs.push(bk);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.store(true, Ordering::Relaxed);
    for h in hs {
        h.await.expect("writer");
    }
    for (i, bk) in dirs.iter().enumerate() {
        let d2 = Daemon::start(bk, &["--no-scheduler"]).await;
        let c2: Api = d2.api().await;
        let events = c2.all_events(&obj).await;
        let snap = c2.snapshot(&obj).await;
        if let Err(e) = check_snapshot_matches_events(&snap, &events) {
            panic!("backup {i} is internally inconsistent: {e}");
        }
        // Each record's revisions are complete: a second revision never appears without its first.
        for r in records_of(&snap, "criterion") {
            let h = c2.record(r["id"].as_str().unwrap(), true).await;
            assert_eq!(
                h["revisions"].as_array().unwrap().len() as i64,
                r["rev"].as_i64().unwrap(),
                "backup {i} record {}",
                r["id"]
            );
        }
    }
}
