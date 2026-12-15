//! `accordd` start-up, single-instance lock, endpoint file and shutdown.

use std::time::Duration;

use accord_core::config;
use accord_mcp::Client;
use accordd::{Args, DaemonError, Service};
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn args(home: &std::path::Path) -> Args {
    let mut a = Args::for_home(home);
    a.bind = Some("127.0.0.1:0".parse().expect("addr"));
    a.no_scheduler = true;
    a
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_serves_and_cleans_up() {
    let home = tempfile::tempdir().expect("tempdir");
    let ct = CancellationToken::new();
    let svc = Service::start(&args(home.path()), ct.clone())
        .await
        .expect("start");
    for sub in ["logs", "worktrees", "backups", "artifacts"] {
        assert!(home.path().join(sub).is_dir(), "{sub}");
    }
    let ep = config::read_endpoint(home.path()).expect("endpoint");
    assert_eq!(ep.url, svc.url());
    assert_eq!(ep.pid, std::process::id());
    let token = config::read_user_token(home.path()).expect("token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(config::user_token_file(home.path()))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let c = Client::connect(&ep.url, Some(&token))
        .await
        .expect("connect");
    let st = c.call("accord_status", json!({})).await.expect("status");
    assert_eq!(st["version"], accordd::VERSION);
    assert_eq!(st["scheduler_on"], false);
    assert_eq!(c.server_info().expect("info").name, "accord");
    let e = Client::connect(&ep.url, Some("wrong"))
        .await
        .expect_err("401");
    assert_eq!(e.code, "unauthorized");

    // A second instance on the same home refuses, whatever its address.
    let mut other = args(home.path());
    other.bind = Some("127.0.0.1:0".parse().expect("addr"));
    match Service::start(&other, CancellationToken::new()).await {
        Err(DaemonError::AlreadyRunning(p)) => {
            assert!(p.ends_with(home.path().file_name().expect("name")))
        }
        other => panic!("second instance: {other:?}"),
    }
    // The first one still serves.
    c.call("accord_status", json!({})).await.expect("still up");

    ct.cancel();
    tokio::time::timeout(Duration::from_secs(20), svc.wait())
        .await
        .expect("stops in time")
        .expect("clean stop");
    assert!(
        config::read_endpoint(home.path()).is_err(),
        "endpoint removed"
    );

    // The lock is released: it starts again, with the same token.
    let ct = CancellationToken::new();
    let svc = Service::start(&args(home.path()), ct.clone())
        .await
        .expect("restart");
    assert_eq!(config::read_user_token(home.path()).expect("token"), token);
    let run = tokio::spawn(svc.wait());
    ct.cancel();
    run.await.expect("join").expect("stop");
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_config_refuses_to_start() {
    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(config::config_path(home.path()), br#"{"bogus": 1}"#).expect("write");
    match Service::start(&args(home.path()), CancellationToken::new()).await {
        Err(DaemonError::Config(m)) => assert!(m.contains("bogus"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(config::read_endpoint(home.path()).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduler_runs_by_default() {
    let home = tempfile::tempdir().expect("tempdir");
    let mut a = args(home.path());
    a.no_scheduler = false;
    let ct = CancellationToken::new();
    let svc = Service::start(&a, ct.clone()).await.expect("start");
    let token = config::read_user_token(home.path()).expect("token");
    let c = Client::connect(svc.url(), Some(&token))
        .await
        .expect("connect");
    let st = c.call("accord_status", json!({})).await.expect("status");
    assert_eq!(st["scheduler_on"], true);
    ct.cancel();
    svc.wait().await.expect("stop");
}

#[test]
fn parses_flags() {
    use clap::Parser;
    let a = Args::try_parse_from([
        "accordd",
        "--home",
        "/tmp/x",
        "--bind",
        "127.0.0.1:9000",
        "--allow-host",
        "a.example",
        "--allow-host",
        "b.example",
        "--allow-origin",
        "https://claude.ai",
        "--no-scheduler",
        "--tick",
        "500ms",
        "-v",
    ])
    .expect("parse");
    assert_eq!(a.data_dir(), std::path::PathBuf::from("/tmp/x"));
    assert_eq!(a.allow_host, ["a.example", "b.example"]);
    assert_eq!(a.tick.to_std(), Duration::from_millis(500));
    assert!(a.no_scheduler && a.verbose);
    assert!(Args::try_parse_from(["accordd", "--tick", "soon"]).is_err());
    let e = Args::try_parse_from(["accordd", "--version"]).expect_err("version");
    assert_eq!(e.kind(), clap::error::ErrorKind::DisplayVersion);
}

#[tokio::test(flavor = "multi_thread")]
async fn artifact_retention_prunes_old_unreferenced_artifacts_at_start() {
    use accord_core::timefmt::GO_ZERO;
    use accord_core::{Kind, Record};
    use std::sync::Arc;

    let home = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        home.path().join("config.json"),
        br#"{"retention": {"artifact_days": 1}}"#,
    )
    .expect("config");
    // Two old artifacts; a record mentions one of them.
    let (kept, dropped, fresh) = {
        let s = accord_store::Store::open(home.path(), Arc::new(accord_core::SystemClock))
            .expect("store");
        let kept = s.put_artifact("kept", "text/plain", b"kept").expect("put");
        let dropped = s
            .put_artifact("dropped", "text/plain", b"dropped")
            .expect("put");
        let fresh = s
            .put_artifact("fresh", "text/plain", b"fresh")
            .expect("put");
        s.write(|tx| {
            tx.create_record(
                Record {
                    id: "obj_1".into(),
                    kind: Kind::Objective,
                    objective_id: "obj_1".into(),
                    key: String::new(),
                    rev: 0,
                    state: "active".into(),
                    data: json!({"title": "t", "description": format!("see {}", kept.sha256)}),
                    created_at: GO_ZERO,
                    updated_at: GO_ZERO,
                    updated_by: String::new(),
                },
                "user",
                "r1",
            )
            .map(|_| ())
        })
        .expect("record");
        let old = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        for sha in [&kept.sha256, &dropped.sha256] {
            let p = s.artifacts().path(sha).expect("path");
            std::fs::File::options()
                .write(true)
                .open(p)
                .and_then(|f| f.set_modified(old))
                .expect("backdate");
        }
        s.close().expect("close");
        (kept.sha256, dropped.sha256, fresh.sha256)
    };
    let ct = CancellationToken::new();
    let svc = Service::start(&args(home.path()), ct.clone())
        .await
        .expect("start");
    let arts = svc.engine().store().artifacts().clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    // The file is unlinked before the transaction deleting its metadata commits.
    loop {
        if !arts.has(&dropped) {
            match svc
                .engine()
                .store()
                .read(|tx| tx.get_artifact_meta(&dropped))
            {
                Err(err) if err.is_not_found() => break,
                Err(err) => panic!("read artifact index: {err}"),
                Ok(_) => {}
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "old unreferenced artifact still present on disk or in the index"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(arts.has(&kept), "a referenced artifact was pruned");
    assert!(arts.has(&fresh), "a recent artifact was pruned");
    ct.cancel();
    tokio::time::timeout(Duration::from_secs(20), svc.wait())
        .await
        .expect("stops in time")
        .expect("clean stop");
}
