//! `accord` end to end against a real in-process `accordd` (engine +
//! Streamable HTTP), driving the CLI through `accord_cli::run`.

use std::path::{Path, PathBuf};
use std::process::Command;

use accord_cli::{Buffer, EXIT_ERROR, EXIT_NOT_RUNNING, EXIT_OK, EXIT_USAGE, Io};
use accordd::{Args, Service};
use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
    bytes: Vec<u8>,
}

impl Out {
    fn json(&self) -> Value {
        assert_eq!(self.code, EXIT_OK, "stderr: {}", self.stderr);
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| panic!("json: {e}: {}", self.stdout))
    }
}

async fn accord_stdin(home: &Path, args: &[&str], stdin: &[u8]) -> Out {
    let out = Buffer::default();
    let err = Buffer::default();
    let io = Io {
        stdin: Box::new(std::io::Cursor::new(stdin.to_vec())),
        stdout: Box::new(out.clone()),
        stderr: Box::new(err.clone()),
    };
    let home = home.display().to_string();
    let mut argv = vec!["accord", "--home", home.as_str()];
    argv.extend_from_slice(args);
    let code = Box::pin(accord_cli::run(argv, io)).await;
    Out {
        code,
        stdout: out.text(),
        stderr: err.text(),
        bytes: out.bytes(),
    }
}

async fn accord(home: &Path, args: &[&str]) -> Out {
    Box::pin(accord_stdin(home, args, b"")).await
}

fn git_repo() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    let run = |args: &[&str], cwd: &Path| {
        let out = Command::new("git")
            .args(["-c", "user.email=t@example.invalid", "-c", "user.name=t"])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    run(
        &["init", "-q", "-b", "main", repo.to_str().expect("utf8")],
        dir.path(),
    );
    run(&["commit", "-q", "--allow-empty", "-m", "init"], &repo);
    (dir, repo)
}

// Run the Git subprocesses in the CLI integration binary, separate from
// unit tests that release and immediately reacquire advisory file locks.
#[tokio::test]
async fn checkpoint_permissions_and_restore() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    let (temp, repo) = git_repo();
    let parent = temp.path().canonicalize()?;
    let home = parent.join("source");
    accord_store::Store::open(&home, Arc::new(accord_core::SystemClock))?.close()?;
    std::fs::rename(repo, home.join("config"))?;
    let archive = parent.join("archive");
    let path = archive.to_str().expect("UTF-8 fixture path");
    let created = accord(&home, &["checkpoint", "create", path]).await;
    assert_eq!(created.code, EXIT_OK, "{}", created.stderr);
    let mode =
        |p: &Path| -> std::io::Result<u32> { Ok(p.metadata()?.permissions().mode() & 0o777) };
    assert_eq!(mode(&archive)?, 0o700);
    assert_eq!(mode(&archive.join("config.bundle"))?, 0o600);
    let restored = accord(&parent.join("restored"), &["checkpoint", "restore", path]).await;
    assert_eq!(restored.code, EXIT_OK, "{}", restored.stderr);
    Ok(())
}

async fn start(home: &Path) -> (Service, CancellationToken) {
    let mut a = Args::for_home(home);
    a.bind = Some("127.0.0.1:0".parse().expect("addr"));
    a.no_scheduler = true;
    let ct = CancellationToken::new();
    let svc = Service::start(&a, ct.clone()).await.expect("start accordd");
    (svc, ct)
}

fn first_record_id(v: &Value) -> String {
    v["receipt"]["records"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no record id in {v}"))
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn not_running_usage_and_offline_commands() {
    let home = tempfile::tempdir().expect("tempdir");
    let h = home.path();

    let o = accord(h, &["status"]).await;
    assert_eq!(o.code, EXIT_NOT_RUNNING, "{}", o.stderr);
    assert!(o.stderr.contains("accordd is not running"), "{}", o.stderr);
    assert!(o.stderr.contains("accord service install"), "{}", o.stderr);
    // The service command works on Linux as well: no macOS-only hint.
    assert!(!o.stderr.contains("(macOS)"), "{}", o.stderr);

    // A stale/explicit URL nobody listens on is also "not running".
    let o = accord(
        h,
        &["--url", "http://127.0.0.1:9/mcp", "--token", "x", "status"],
    )
    .await;
    assert_eq!(o.code, EXIT_NOT_RUNNING, "{}", o.stderr);

    let o = accord(h, &["frobnicate"]).await;
    assert_eq!(o.code, EXIT_USAGE);
    assert!(!o.stderr.is_empty());
    let o = accord(h, &["answer", "q_1"]).await;
    assert_eq!(o.code, EXIT_USAGE, "{}", o.stderr);
    let o = accord(h, &["--help"]).await;
    assert_eq!(o.code, EXIT_OK);
    assert!(o.stdout.contains("objective"));
    // `retry` re-queues what `job.retry` accepts: failed or cancelled jobs.
    let o = accord(h, &["retry", "--help"]).await;
    assert_eq!(o.code, EXIT_OK);
    assert!(o.stdout.contains("failed or cancelled"), "{}", o.stdout);
    assert!(!o.stdout.contains("escalated"), "{}", o.stdout);

    let o = accord(h, &["version"]).await;
    assert_eq!(o.code, EXIT_OK);
    assert_eq!(o.stdout, format!("accord {}\n", accord_cli::VERSION));

    let o = accord(h, &["config", "path"]).await;
    assert_eq!(o.code, EXIT_OK);
    assert!(o.stdout.contains("endpoint.json") && o.stdout.contains("user.token"));
    let o = accord(h, &["config", "validate"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    let o = accord(h, &["config", "show"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    let _: Value = serde_json::from_str(&o.stdout).expect("config json");
    std::fs::write(h.join("config.json"), b"{not json").expect("write");
    let o = accord(h, &["config", "validate"]).await;
    assert_eq!(o.code, EXIT_ERROR);
    std::fs::remove_file(h.join("config.json")).expect("rm");

    // The plist renders everywhere.
    let o = accord(h, &["service", "plist", "--accordd", "/opt/a&b/accordd"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(
        o.stdout.contains("<string>/opt/a&amp;b/accordd</string>"),
        "{}",
        o.stdout
    );
    assert!(o.stdout.contains("com.accord.accordd"));
    let o = accord(
        h,
        &["service", "unit", "--accordd", "/opt/%h profile/accordd"],
    )
    .await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(
        o.stdout
            .contains(r#"ExecStart=:/usr/bin/env "/opt/%%h profile/accordd""#)
    );
    assert!(o.stdout.contains("WantedBy=default.target"));
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let o = accord(h, &["service", "status"]).await;
        assert_eq!(o.code, EXIT_ERROR);
        assert!(o.stderr.contains("only available on macOS"), "{}", o.stderr);
    }

    // connect works without the service; the stdio form needs no URL.
    let v = accord(h, &["connect"]).await.json();
    assert_eq!(
        v["claude_desktop"]["mcpServers"]["accord"]["args"][0],
        "mcp"
    );
    assert!(v["claude_code"].as_str().expect("cc").ends_with(" mcp"));
    assert!(v["http"]["url"].is_null());
    assert!(
        v["codex"]
            .as_str()
            .expect("codex")
            .starts_with("codex mcp add accord -- ")
    );
    assert_eq!(v["hermes"]["mcp_servers"]["accord"]["args"][2], "mcp");
    assert!(v.get("windows_stdio").is_none());
    let v = accord(
        h,
        &[
            "connect",
            "--wsl-distro",
            "Debian Demo",
            "--wsl-user",
            "demo",
        ],
    )
    .await
    .json();
    let entry = &v["windows_stdio"];
    assert_eq!(entry["command"], "wsl.exe");
    let args = entry["args"].as_array().expect("stdio arguments");
    assert_eq!(
        &args[..5],
        &["--distribution", "Debian Demo", "--user", "demo", "--exec"]
    );
    assert_eq!(args[5], v["hermes"]["mcp_servers"]["accord"]["command"]);
    assert_eq!(args[6], "--home");
    assert_eq!(args[7], h.display().to_string());
    assert_eq!(args[8], "mcp");
    assert_ne!(
        accord(h, &["connect", "--wsl-distro", "Debian"]).await.code,
        EXIT_OK
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn main_commands_end_to_end() {
    let home = tempfile::tempdir().expect("tempdir");
    let h = home.path();
    let (_repo_dir, repo) = git_repo();
    let (svc, ct) = start(h).await;

    let health = accord(h, &["doctor"]).await.json();
    assert_eq!(health["matching_service"], true);
    assert_eq!(health["scheduler_on"], false);
    assert!(!health.to_string().contains(h.to_str().unwrap()));
    let refused = accord(h, &["doctor", "--repo", repo.to_str().unwrap()]).await;
    assert_eq!(refused.code, EXIT_ERROR);
    assert!(refused.stdout.contains("No valid repository grant"));
    assert!(!refused.stdout.contains(repo.to_str().unwrap()));
    assert!(accord_core::trust::require(h, &repo).is_err());
    let st = accord(h, &["status"]).await.json();
    assert_eq!(st["scheduler_on"], false);
    let o = accord(h, &["--pretty", "status"]).await;
    assert_eq!(o.code, EXIT_OK);
    assert!(
        o.stdout.contains("scheduler") && o.stdout.contains("false"),
        "{}",
        o.stdout
    );

    let o = accord(h, &["--token", "nope", "status"]).await;
    assert_eq!(o.code, EXIT_ERROR);
    assert!(
        o.stderr.starts_with("accord: unauthorized:"),
        "{}",
        o.stderr
    );

    // objective create / list / show.
    let repo_s = repo.display().to_string();
    accord(h, &["trust", "grant", &repo_s]).await.json();
    let created = accord(
        h,
        &[
            "objective",
            "create",
            "--title",
            "CSV export",
            "--description",
            "Export the table as CSV.",
            "--repo",
            &repo_s,
            "--criterion",
            "unit:exports a header row",
            "--criterion",
            "optional:manual:looks right in Excel",
            "--request-id",
            "req_cli_create",
        ],
    )
    .await
    .json();
    assert_eq!(created["request_id"], "req_cli_create");
    let obj = created["receipt"]["objective_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| first_record_id(&created));
    assert!(obj.starts_with("obj_"), "{created}");
    // Same request id: replayed, same objective.
    let again = accord(
        h,
        &[
            "objective",
            "create",
            "--title",
            "CSV export",
            "--description",
            "Export the table as CSV.",
            "--repo",
            &repo_s,
            "--criterion",
            "unit:exports a header row",
            "--criterion",
            "optional:manual:looks right in Excel",
            "--request-id",
            "req_cli_create",
        ],
    )
    .await
    .json();
    assert_eq!(
        again["receipt"]["objective_id"],
        created["receipt"]["objective_id"]
    );
    assert_eq!(again["receipt"]["replayed"], true);

    let list = accord(h, &["objective", "list"]).await.json();
    assert_eq!(list.as_array().expect("array").len(), 1);
    assert_eq!(list[0]["id"], obj.as_str());
    let o = accord(h, &["--pretty", "objective", "list"]).await;
    assert!(
        o.stdout.starts_with("ID") && o.stdout.contains("CSV export"),
        "{}",
        o.stdout
    );
    let show = accord(h, &["objective", "show", &obj]).await.json();
    assert_eq!(show["record"]["data"]["title"], "CSV export");

    // board / snapshot / activity / record.
    let b = accord(h, &["board", &obj]).await.json();
    assert!(b.is_object());
    accord(h, &["board", &obj, "acceptance"]).await.json();
    let o = accord(h, &["board", &obj, "nonsense"]).await;
    assert_eq!(o.code, EXIT_ERROR);
    assert!(
        o.stderr.starts_with("accord: invalid_arguments:"),
        "{}",
        o.stderr
    );
    let snap = accord(h, &["snapshot", &obj, "--kind", "criterion"])
        .await
        .json();
    let crits: Vec<String> = snap["records"]
        .as_array()
        .expect("records")
        .iter()
        .map(|r| r["id"].as_str().expect("id").to_owned())
        .collect();
    assert_eq!(crits.len(), 2);
    let act = accord(h, &["activity", &obj]).await.json();
    assert!(
        act["jobs"].as_array().is_some_and(|j| !j.is_empty()),
        "{act}"
    );
    let rec = accord(h, &["record", &crits[0], "--history"]).await.json();
    assert_eq!(rec["record"]["data"]["check"], "unit");

    // criterion add / update / remove.
    let added = accord(
        h,
        &[
            "criterion",
            "add",
            "--objective",
            &obj,
            "handles commas",
            "--check",
            "unit",
        ],
    )
    .await
    .json();
    let cid = first_record_id(&added);
    let up = accord(
        h,
        &[
            "criterion",
            "update",
            &cid,
            "--text",
            "quotes fields with commas",
        ],
    )
    .await
    .json();
    assert_eq!(up["receipt"]["records"][0]["rev"], 2);
    // A stale expected rev is a conflict with the hint and the request id.
    let o = accord(
        h,
        &[
            "criterion",
            "update",
            &cid,
            "--required",
            "false",
            "--expected-rev",
            "1",
            "--request-id",
            "req_stale",
        ],
    )
    .await;
    assert_eq!(o.code, EXIT_ERROR);
    assert!(o.stderr.starts_with("accord: conflict:"), "{}", o.stderr);
    assert!(o.stderr.contains("hint:"), "{}", o.stderr);
    assert!(o.stderr.contains("request_id: req_stale"), "{}", o.stderr);
    accord(h, &["criterion", "remove", &cid, "--reason", "dup"])
        .await
        .json();
    let o = accord(h, &["criterion", "update", &cid]).await;
    assert_eq!(o.code, EXIT_USAGE);

    // finding open / dismiss / resolve; exception accept / revoke.
    let f = accord(
        h,
        &[
            "finding",
            "open",
            "--objective",
            &obj,
            "--title",
            "typo",
            "--detail",
            "in README",
            "--route",
            "code",
            "--severity",
            "non_blocking",
        ],
    )
    .await
    .json();
    let fid = first_record_id(&f);
    accord(h, &["finding", "dismiss", &fid, "--reason", "not ours"])
        .await
        .json();
    // --detail is optional (the README's example omits it).
    let f2 = accord(
        h,
        &[
            "finding",
            "open",
            "--objective",
            &obj,
            "--title",
            "slow",
            "--route",
            "product",
            "--severity",
            "non_blocking",
        ],
    )
    .await
    .json();
    let fid2 = first_record_id(&f2);
    accord(h, &["finding", "resolve", &fid2, "--reason", "fixed"])
        .await
        .json();
    let ex = accord(
        h,
        &[
            "exception",
            "accept",
            "--objective",
            &obj,
            "--criterion",
            &crits[1],
            "--rationale",
            "later",
        ],
    )
    .await
    .json();
    let exid = first_record_id(&ex);
    accord(
        h,
        &["exception", "revoke", &exid, "--reason", "changed my mind"],
    )
    .await
    .json();
    let o = accord(
        h,
        &[
            "exception",
            "accept",
            "--objective",
            &obj,
            "--rationale",
            "x",
        ],
    )
    .await;
    assert_eq!(o.code, EXIT_USAGE);

    // questions: none open; answering an unknown one is not_found.
    let qs = accord(h, &["questions"]).await.json();
    assert_eq!(qs, Value::Array(vec![]));
    let o = accord(h, &["--pretty", "questions", &obj]).await;
    assert_eq!(o.stdout, "no open questions\n");
    let o = accord(h, &["answer", "q_nope", "--option", "a"]).await;
    assert_eq!(o.code, EXIT_ERROR);
    assert!(o.stderr.starts_with("accord: not_found:"), "{}", o.stderr);
    // --value takes JSON (a typed answer); anything else is a usage error.
    let o = accord(
        h,
        &[
            "answer",
            "q_nope",
            "--option",
            "answer",
            "--value",
            "{\"n\": 1}",
        ],
    )
    .await;
    assert_eq!(o.code, EXIT_ERROR);
    assert!(o.stderr.starts_with("accord: not_found:"), "{}", o.stderr);
    let o = accord(h, &["answer", "q_nope", "--value", "not json"]).await;
    assert_eq!(o.code, EXIT_USAGE, "{}", o.stderr);
    let o = accord(h, &["answer", "--help"]).await;
    assert!(o.stdout.contains("--value"), "{}", o.stdout);
    // finding open --phase reaches the engine (no such custom phase here).
    let o = accord(
        h,
        &[
            "finding",
            "open",
            "--objective",
            &obj,
            "--title",
            "t",
            "--route",
            "code",
            "--detail",
            "d",
            "--phase",
            "ghost",
        ],
    )
    .await;
    assert_eq!(o.code, EXIT_ERROR);
    assert!(o.stderr.contains("ghost"), "{}", o.stderr);

    // decide on something that is not a decidable record.
    let o = accord(
        h,
        &[
            "decide",
            &crits[0],
            "--rev",
            "1",
            "--verdict",
            "approve",
            "--rationale",
            "ok",
        ],
    )
    .await;
    assert_eq!(o.code, EXIT_ERROR, "{}", o.stdout);

    // retry of a job that has not failed is refused.
    let job = act["jobs"][0]["id"].as_str().expect("job").to_owned();
    let o = accord(h, &["retry", &job, "--objective", &obj]).await;
    assert_eq!(o.code, EXIT_ERROR, "{}", o.stdout);
    assert!(o.stderr.starts_with("accord: "), "{}", o.stderr);

    // report --file - (raw report on stdin).
    let body = format!(
        r#"{{"objective_id": "{obj}", "changes": [{{"op": "objective.update", "data": {{"title": "CSV export v2"}}}}]}}"#
    );
    let r = accord_stdin(
        h,
        &["report", "--file", "-", "--request-id", "req_raw"],
        body.as_bytes(),
    )
    .await
    .json();
    assert_eq!(r["request_id"], "req_raw");
    let show = accord(h, &["objective", "show", &obj]).await.json();
    assert_eq!(show["record"]["data"]["title"], "CSV export v2");
    let o = accord_stdin(h, &["report", "--file", "-"], b"[1]").await;
    assert_eq!(o.code, EXIT_USAGE);

    // pause / resume / events --ack / ack.
    accord(h, &["objective", "pause", &obj, "--reason", "lunch"])
        .await
        .json();
    let show = accord(h, &["objective", "show", &obj]).await.json();
    assert_eq!(show["record"]["state"], "paused");
    let args = [
        "events",
        "--consumer",
        "important-cli",
        "--objective",
        &obj,
        "--important",
    ];
    let filtered = accord(h, &args).await.json();
    let signals = filtered["events"].as_array().unwrap();
    assert!(
        signals
            .iter()
            .any(|e| e["payload"]["signal"] == "objective_status"
                && e["payload"]["state"] == "paused")
    );
    assert!(!filtered.to_string().contains("lunch"));
    assert_eq!(filtered["cursor"], 0);
    let mut first = args.to_vec();
    first.extend(["--limit", "1", "--ack"]);
    let first = accord(h, &first).await;
    assert_eq!(first.json()["events"], serde_json::json!([]));
    assert!(first.stderr.contains("acknowledged through seq"));
    assert_eq!(
        accord(h, &args).await.json()["cursor"],
        first.json()["next_seq"]
    );
    accord(h, &["objective", "resume", &obj]).await.json();
    let page = accord(
        h,
        &["events", "--consumer", "cli-test", "--limit", "5", "--ack"],
    )
    .await;
    let pj = page.json();
    assert_eq!(pj["events"].as_array().expect("events").len(), 5);
    assert!(
        page.stderr.contains("acknowledged through seq"),
        "{}",
        page.stderr
    );
    let next = accord(h, &["events", "--consumer", "cli-test", "--limit", "1"])
        .await
        .json();
    assert!(
        next["events"][0]["seq"].as_i64().expect("seq") > pj["next_seq"].as_i64().expect("next")
    );
    let o = accord(
        h,
        &[
            "--pretty",
            "events",
            "--consumer",
            "cli-test",
            "--limit",
            "2",
        ],
    )
    .await;
    assert!(
        o.stdout.starts_with("SEQ") && o.stdout.contains("cursor="),
        "{}",
        o.stdout
    );
    let tail = accord(h, &["status"]).await.json()["last_event_seq"]
        .as_i64()
        .expect("seq");
    let a = accord(
        h,
        &["ack", "--consumer", "cli-test", "--seq", &tail.to_string()],
    )
    .await
    .json();
    assert_eq!(a["cursor"], tail);
    // Nothing new: --wait returns an empty page after waiting.
    let t0 = std::time::Instant::now();
    let empty = accord(h, &["events", "--consumer", "cli-test", "--wait", "1"])
        .await
        .json();
    assert!(empty["events"].as_array().expect("events").is_empty());
    assert!(t0.elapsed() >= std::time::Duration::from_millis(800));

    // artifact put / get round-trip (binary).
    let blob: Vec<u8> = (0u8..=255).collect();
    let f = h.join("blob.bin");
    std::fs::write(&f, &blob).expect("write");
    let put = accord(h, &["artifact", "put", &f.display().to_string()])
        .await
        .json();
    let sha = put["sha256"].as_str().expect("sha").to_owned();
    let got = accord(h, &["artifact", "get", &sha]).await;
    assert_eq!(got.code, EXIT_OK, "{}", got.stderr);
    assert_eq!(got.bytes, blob);
    let dest = h.join("copy.bin");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&dest, b"old").unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let o = accord(
        h,
        &["artifact", "get", &sha, "-o", &dest.display().to_string()],
    )
    .await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert_eq!(std::fs::read(&dest).expect("read"), blob);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let target = h.join("target");
        let link = h.join("link");
        std::fs::write(&target, b"original").unwrap();
        symlink(&target, &link).unwrap();
        let o = accord(h, &["artifact", "get", &sha, "-o", link.to_str().unwrap()]).await;
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(std::fs::symlink_metadata(&link).unwrap().is_file());
        assert_eq!(std::fs::read(link).unwrap(), blob);
        assert_eq!(std::fs::read(target).unwrap(), b"original");
    }
    let txt = h.join("notes.md");
    std::fs::write(&txt, "# hi\n").expect("write");
    let put = accord(
        h,
        &[
            "artifact",
            "put",
            &txt.display().to_string(),
            "--name",
            "n.md",
        ],
    )
    .await
    .json();
    let got = accord(
        h,
        &["artifact", "get", put["sha256"].as_str().expect("sha")],
    )
    .await;
    assert_eq!(got.stdout, "# hi\n");

    // backup to an explicit directory.
    let dest = h.join("bk");
    let b = accord(h, &["backup", &dest.display().to_string()])
        .await
        .json();
    assert!(dest.is_dir(), "{b}");

    // connect shows the running URL.
    let v = accord(h, &["connect", "--show-token"]).await.json();
    assert_eq!(v["http"]["url"], svc.url());
    let token = accord_core::config::read_user_token(h).expect("token");
    assert_eq!(
        v["http"]["headers"]["Authorization"],
        format!("Bearer {token}")
    );
    let v = accord(h, &["connect"]).await.json();
    assert!(!v.to_string().contains(&token), "token hidden by default");

    // cancel.
    accord(
        h,
        &["objective", "cancel", &obj, "--reason", "done testing"],
    )
    .await
    .json();
    let show = accord(h, &["objective", "show", &obj]).await.json();
    assert_eq!(show["record"]["state"], "cancelled");

    ct.cancel();
    svc.wait().await.expect("stop");
    let o = accord(h, &["status"]).await;
    assert_eq!(o.code, EXIT_NOT_RUNNING);
}

/// `endpoint.json` left behind by a dead service whose port another Accord
/// service now uses: the CLI checks the instance before sending the token,
/// so it reports "not running" (exit 3), never "unauthorized".
#[tokio::test(flavor = "multi_thread")]
async fn stale_endpoint_served_by_another_service_is_not_running() {
    let mine = tempfile::tempdir().expect("tempdir");
    let theirs = tempfile::tempdir().expect("tempdir");
    let (svc, ct) = start(theirs.path()).await;
    accord_core::config::ensure_user_token(mine.path()).expect("token");
    accord_core::config::write_endpoint(
        mine.path(),
        &accord_core::config::Endpoint {
            url: svc.url().to_owned(),
            pid: 1,
            instance_key: "the-dead-service-key".into(),
        },
    )
    .expect("endpoint");
    let o = accord(mine.path(), &["status"]).await;
    assert_eq!(o.code, EXIT_NOT_RUNNING, "{}", o.stderr);
    assert!(o.stderr.contains("not the accordd"), "{}", o.stderr);
    assert!(!o.stderr.contains("unauthorized"), "{}", o.stderr);
    // Its own endpoint works.
    let o = accord(theirs.path(), &["status"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    ct.cancel();
    svc.wait().await.expect("stop");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn service_install_rejects_unusable_daemons_before_contacting_the_manager() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let log = dir.path().join("control-log");
    for tool in ["launchctl", "systemctl", "id"] {
        let path = dir.path().join(tool);
        std::fs::write(
            &path,
            "#!/bin/sh\nprintf called >> \"$CONTROL_LOG\"\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let nonexec = dir.path().join("nonexec");
    std::fs::write(&nonexec, b"not executable").unwrap();
    std::fs::set_permissions(&nonexec, std::fs::Permissions::from_mode(0o600)).unwrap();
    for bad in [dir.path().to_owned(), nonexec, dir.path().join("missing")] {
        let out = Command::new(env!("CARGO_BIN_EXE_accord"))
            .env_clear()
            .env("HOME", dir.path())
            .env("PATH", dir.path())
            .env("CONTROL_LOG", &log)
            .arg("--home")
            .arg(&data)
            .args(["service", "install", "--label", "test.invalid", "--accordd"])
            .arg(bad)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("accordd binary"));
        assert!(!log.exists() && !data.exists());
        assert!(!dir.path().join("Library").exists() && !dir.path().join(".config").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_reports_available_bytes_without_creating_the_home_or_disclosing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("private-doctor-home");
    let out = accord(&home, &["doctor"]).await;
    assert!(out.json()["available_disk_bytes"].as_u64().is_some());
    assert!(!out.stdout.contains(home.to_str().unwrap()) && !home.exists());
    std::fs::create_dir(&home).unwrap();
    std::os::unix::fs::symlink(dir.path(), home.join("artifacts")).unwrap();
    let out = accord(&home, &["doctor"]).await;
    assert_ne!(out.code, EXIT_OK);
    let diagnostic: Value = serde_json::from_str(&out.stdout).unwrap();
    assert!(diagnostic["available_disk_bytes"].is_null());
    assert!(!out.stdout.contains(home.to_str().unwrap()));
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn first_use_installs_once_waits_for_daemon_and_respects_uninstall() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("Library/Application Support/Accord");
    let keg = root.join("Cellar/accord/1/libexec");
    std::fs::create_dir_all(&keg).unwrap();
    std::fs::create_dir(root.join("opt")).unwrap();
    symlink(keg.parent().unwrap(), root.join("opt/accord")).unwrap();
    let cli = keg.join("accord");
    std::fs::copy(env!("CARGO_BIN_EXE_accord"), &cli).unwrap();
    std::fs::write(keg.join("accordd"), "#!/bin/sh\nexit 1\n").unwrap();
    let manager = root.join("launchctl");
    std::fs::write(
        &manager,
        r#"#!/bin/sh
case "$1" in
  print) echo "Could not find service" >&2; exit 1 ;;
  bootstrap) echo start >> "$HOME/starts" ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    for path in [manager, keg.join("accordd")] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    symlink("/usr/bin/id", root.join("id")).unwrap();
    let run = |args: &[&str]| {
        Command::new(&cli)
            .env_clear()
            .env("HOME", &root)
            .env("PATH", &root)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    for args in [
        &["--help"][..],
        &["doctor"],
        &["--home", "/dev/null", "status"],
        &["--token", "test", "status"],
    ] {
        run(args).wait_with_output().unwrap();
    }
    let starts = root.join("starts");
    assert!(!starts.exists());
    let first = run(&["status"]);
    let second = run(&["status"]);
    for _ in 0..100 {
        if starts.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let plist = accord_cli::launchd::plist_path(&root, accord_cli::launchd::DEFAULT_LABEL);
    assert!(
        std::fs::read_to_string(&plist)
            .unwrap()
            .contains("/opt/accord/libexec/accordd")
    );
    let (svc, ct) = start(&data).await;
    for child in [first, second, run(&["status"])] {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["scheduler_on"],
            false
        );
    }
    ct.cancel();
    svc.wait().await.unwrap();
    assert!(
        run(&["service", "uninstall"])
            .wait_with_output()
            .unwrap()
            .status
            .success()
    );
    assert!(!plist.exists());
    assert_eq!(
        run(&["status"]).wait_with_output().unwrap().status.code(),
        Some(EXIT_NOT_RUNNING)
    );
    assert_eq!(std::fs::read_to_string(starts).unwrap(), "start\n");
    assert!(!plist.exists());
}
