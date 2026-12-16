//! `accord plan|selector|project|skill|ui` against a real in-process
//! `accordd`, driving the CLI through `accord_cli::run` (same pattern as
//! cli.rs).

use std::path::Path;
use std::process::Command;

use accord_cli::{Buffer, EXIT_OK, Io};
use accordd::{Args, Service};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

const DOCS_PLAN: &str = "version: 1
name: docs
description: One writer, the user accepts.
use_when: Documentation-only changes.
acceptance: user
agents:
  writer:
    profile: claude
  editor:
    profile: [claude, codex]
phases:
  - id: write
    kind: implement
    agent: writer
    check:
      agent: editor
      max_rounds: 2
      on_no_accord: accept
";

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        assert_eq!(self.code, EXIT_OK, "stderr: {}", self.stderr);
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| panic!("json: {e}: {}", self.stdout))
    }
}

async fn accord(home: &Path, args: &[&str]) -> Out {
    let out = Buffer::default();
    let err = Buffer::default();
    let io = Io {
        stdin: Box::new(std::io::Cursor::new(Vec::new())),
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
    }
}

async fn start(home: &Path) -> (Service, CancellationToken) {
    let mut a = Args::for_home(home);
    a.bind = Some("127.0.0.1:0".parse().expect("addr"));
    a.no_scheduler = true;
    let ct = CancellationToken::new();
    let svc = Service::start(&a, ct.clone()).await.expect("start accordd");
    (svc, ct)
}

fn editor_link<'a>(stdout: &'a str, stderr: &str, base: &str, owner: &str) -> &'a str {
    let link = stdout.trim();
    let editor = link
        .strip_prefix(&format!("{base}#token="))
        .expect("accord ui must print a link with a token fragment");
    assert!(
        !editor.is_empty()
            && editor
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "the editor token must be URL-safe"
    );
    assert!(!stdout.contains(owner), "stdout leaked the owner token");
    assert!(!stderr.contains(owner), "stderr leaked the owner token");
    link
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("array")
        .iter()
        .filter_map(|p| p["name"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_init_list_save_validate_history_rollback() {
    let home = tempfile::tempdir().expect("tempdir");
    let h = home.path();
    let (svc, ct) = start(h).await;

    let l = accord(h, &["plan", "list"]).await.json();
    assert_eq!(names(&l), ["full", "planning", "quick", "standard"]);
    assert!(
        l.as_array()
            .expect("plans")
            .iter()
            .all(|p| p["source"] == "builtin")
    );

    let o = accord(h, &["plan", "init"]).await.json();
    assert_eq!(o["committed"]["changed"], true, "{o}");
    let l = accord(h, &["plan", "list"]).await.json();
    assert!(
        l.as_array()
            .expect("plans")
            .iter()
            .all(|p| p["source"] == "override"),
        "{l}"
    );

    // Validate: exit 1 with located problems on stderr.
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = dir.path().join("bad.yaml");
    std::fs::write(&bad, DOCS_PLAN.replace("max_rounds: 2", "max_rounds: 0")).expect("write");
    let bad = bad.display().to_string();
    let o = accord(h, &["plan", "validate", &bad]).await;
    assert_ne!(o.code, EXIT_OK);
    assert!(
        o.stderr.contains("phases[0].check.max_rounds"),
        "{}",
        o.stderr
    );
    assert!(o.stderr.contains("line 17"), "{}", o.stderr);
    let o = accord(h, &["plan", "save", &bad]).await;
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("not saved"), "{}", o.stderr);

    let good = dir.path().join("docs.yaml");
    std::fs::write(&good, DOCS_PLAN).expect("write");
    let good = good.display().to_string();
    let v = accord(h, &["plan", "validate", &good]).await.json();
    assert_eq!(v["valid"], true);
    // An unsaved file previews too.
    let p = accord(h, &["--pretty", "plan", "preview", "--file", &good]).await;
    assert_eq!(p.code, EXIT_OK, "{}", p.stderr);
    assert!(p.stdout.contains("write"), "{}", p.stdout);
    let o = accord(h, &["plan", "preview", "docs"]).await;
    assert_ne!(o.code, EXIT_OK, "not saved yet");
    let s = accord(h, &["plan", "save", &good, "-m", "docs plan"])
        .await
        .json();
    assert_eq!(s["plan"], "docs");
    assert_eq!(s["changed"], true);
    let first = s["commit"].as_str().expect("commit").to_owned();

    let o = accord(h, &["plan", "show", "docs"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert_eq!(o.stdout, DOCS_PLAN);

    // A second version, then history and rollback to the first.
    std::fs::write(&good, DOCS_PLAN.replace("max_rounds: 2", "max_rounds: 3")).expect("write");
    let s2 = accord(h, &["plan", "save", &good]).await.json();
    assert_eq!(s2["changed"], true);
    let hist = accord(h, &["plan", "history", "--file", "plans/docs.yaml"])
        .await
        .json();
    let commits = hist.as_array().expect("commits");
    assert_eq!(commits.len(), 2, "{hist}");
    assert_eq!(commits[0]["actor"], "cli");
    assert_eq!(commits[1]["id"], first.as_str());
    let o = accord(
        h,
        &["plan", "diff", &first[..10], "--file", "plans/docs.yaml"],
    )
    .await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(o.stdout.contains("+name: docs"), "{}", o.stdout);

    let r = accord(
        h,
        &[
            "plan",
            "rollback",
            &first,
            "--file",
            "plans/docs.yaml",
            "-m",
            "undo",
        ],
    )
    .await
    .json();
    assert_eq!(r["changed"], true, "{r}");
    let o = accord(h, &["plan", "show", "docs"]).await;
    assert_eq!(o.stdout, DOCS_PLAN);

    // The repository is a plain git repo: the CLI's commits are there.
    let log = Command::new("git")
        .args(["-C"])
        .arg(h.join("config"))
        .args(["log", "--format=%s"])
        .output()
        .expect("git log");
    let log = String::from_utf8_lossy(&log.stdout);
    assert!(log.lines().count() >= 4, "{log}");

    let p = accord(h, &["--pretty", "plan", "preview", "docs"]).await;
    assert_eq!(p.code, EXIT_OK, "{}", p.stderr);
    assert!(p.stdout.contains("write"), "{}", p.stdout);

    // Projects: set, show by name, delete.
    let repo = dir.path().display().to_string();
    let o = accord(h, &["project", "set", "site", "--plan", "docs"]).await;
    assert_ne!(o.code, EXIT_OK, "a new project needs --repo");
    let o = accord(
        h,
        &["project", "set", "site", "--repo", &repo, "--plan", "docs"],
    )
    .await
    .json();
    assert_eq!(o["changed"], true, "{o}");
    let o = accord(h, &["project", "show", "site"]).await.json();
    assert_eq!(o["project"]["plan"], "docs", "{o}");
    let o = accord(h, &["plan", "delete", "docs"]).await;
    assert_ne!(o.code, EXIT_OK, "docs is used by project site");
    let o = accord(h, &["project", "delete", "site"]).await.json();
    assert_eq!(o["changed"], true);
    let o = accord(h, &["plan", "delete", "docs"]).await.json();
    assert_eq!(o["changed"], true);

    // Selector show prints YAML.
    let o = accord(h, &["selector", "show"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    assert!(!o.stdout.trim().is_empty());

    // The web editor link carries a separate session token in the fragment.
    let o = accord(h, &["ui"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    let token = std::fs::read_to_string(h.join("user.token")).expect("user token");
    editor_link(&o.stdout, &o.stderr, &svc.ui_url(), token.trim());
    let help = accord(h, &["ui", "--help"]).await;
    for expected in ["fragment", "one hour", "private"] {
        assert!(help.stdout.contains(expected), "{}", help.stdout);
    }

    ct.cancel();
    svc.wait().await.expect("stop");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test(flavor = "multi_thread")]
async fn ui_open_passes_only_the_editor_link_to_the_browser() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("home");
    let fixture = tempfile::tempdir().expect("opener fixture");
    let (svc, ct) = start(home.path()).await;
    let owner = std::fs::read_to_string(home.path().join("user.token")).expect("user token");
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let opener = fixture.path().join(opener);
    let args = fixture.path().join("opener-args");
    std::fs::write(
        &opener,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ACCORD_TEST_OPEN_ARGS\"\n",
    )
    .expect("write fake opener");
    std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o700))
        .expect("make the fake opener executable");
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(fixture.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .expect("PATH");

    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_accord"))
        .arg("--home")
        .arg(home.path())
        .args(["ui", "--open"])
        .env("PATH", path)
        .env("ACCORD_TEST_OPEN_ARGS", &args)
        .output()
        .await
        .expect("accord ui --open");
    let stdout = std::str::from_utf8(&out.stdout).expect("stdout");
    let stderr = std::str::from_utf8(&out.stderr).expect("stderr");
    assert!(out.status.success(), "accord ui --open failed");
    let link = editor_link(stdout, stderr, &svc.ui_url(), owner.trim());
    let args = std::fs::read_to_string(args).expect("read opener arguments");
    assert!(
        args == format!("{link}\n"),
        "the opener should receive just the printed editor link"
    );
    assert!(
        !args.contains(owner.trim()),
        "the opener saw the owner token"
    );

    ct.cancel();
    svc.wait().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread")]
async fn skill_install_export_show() {
    let home = tempfile::tempdir().expect("tempdir");
    let h = home.path();
    let dir = tempfile::tempdir().expect("tempdir");
    let skills = dir.path().join("skills");
    let skills_s = skills.display().to_string();

    let o = accord(h, &["skill", "show"]).await;
    assert_eq!(o.code, EXIT_OK);
    assert!(
        o.stdout.starts_with("---\nname: accord-plan-author"),
        "{}",
        o.stdout
    );
    let shipped = o.stdout;

    let v = accord(h, &["skill", "install", "--dir", &skills_s])
        .await
        .json();
    assert_eq!(v["changed"], true);
    let file = skills.join("accord-plan-author").join("SKILL.md");
    assert_eq!(std::fs::read_to_string(&file).expect("skill"), shipped);
    let v = accord(h, &["skill", "install", "--dir", &skills_s])
        .await
        .json();
    assert_eq!(v["changed"], false);

    std::fs::write(&file, "edited").expect("write");
    let o = accord(h, &["skill", "install", "--dir", &skills_s]).await;
    assert_ne!(o.code, EXIT_OK);
    assert!(o.stderr.contains("--force"), "{}", o.stderr);
    assert_eq!(std::fs::read_to_string(&file).expect("skill"), "edited");
    let v = accord(h, &["skill", "install", "--dir", &skills_s, "--force"])
        .await
        .json();
    assert_eq!(v["changed"], true);
    assert_eq!(std::fs::read_to_string(&file).expect("skill"), shipped);

    let zip = dir.path().join("skill.zip");
    let zip_s = zip.display().to_string();
    let v = accord(h, &["skill", "export", "--out", &zip_s])
        .await
        .json();
    assert_eq!(v["contains"][0], "accord-plan-author/SKILL.md");
    let t = Command::new("unzip").arg("-t").arg(&zip).output();
    match t {
        Ok(t) => {
            let s = String::from_utf8_lossy(&t.stdout);
            assert!(t.status.success(), "unzip -t: {s}");
            assert!(s.contains("accord-plan-author/SKILL.md"), "{s}");
            assert!(s.contains("No errors"), "{s}");
            let p = Command::new("unzip")
                .args(["-p"])
                .arg(&zip)
                .arg("accord-plan-author/SKILL.md")
                .output()
                .expect("unzip -p");
            assert_eq!(String::from_utf8_lossy(&p.stdout), shipped);
        }
        Err(e) => eprintln!("unzip not available, skipped the archive check: {e}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_port_skips_busy_ports_and_preserves_mcp_and_preference() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let (svc, stop) = start(home).await;
    let mcp = svc.url().to_owned();
    let (busy, preferred) = (20000..30000u16)
        .find_map(|n| {
            let a = std::net::TcpListener::bind(("127.0.0.1", n)).ok()?;
            let b = std::net::TcpListener::bind(("127.0.0.1", n + 1)).ok()?;
            std::net::TcpListener::bind(("127.0.0.1", n + 2)).ok()?;
            Some(((a, b), n))
        })
        .unwrap();
    for invalid in ["0", "65536"] {
        assert_eq!(
            accord(home, &["ui", "set", "port", invalid]).await.code,
            accord_cli::EXIT_USAGE
        );
    }
    let cmd = ["ui", "set", "port", &preferred.to_string()];
    let session = accord(home, &["ui"]).await.stdout;
    let editor = session.trim().split_once("#token=").unwrap().1;
    assert_ne!(
        accord(
            home,
            &[
                "--token",
                editor,
                "ui",
                "set",
                "port",
                &preferred.to_string()
            ]
        )
        .await
        .code,
        EXIT_OK
    );
    assert!(!home.join("ui-port").exists());
    for _ in 0..2 {
        let result = accord(home, &cmd).await.json();
        assert_eq!(result["port"], preferred + 2);
        assert_eq!(result["preferred_port"], preferred);
        let out = accord(home, &["ui"]).await;
        assert!(
            out.stdout
                .starts_with(&format!("http://127.0.0.1:{}/ui/#token=", preferred + 2)),
            "{}",
            out.stderr
        );
        assert_eq!(accord_core::config::read_endpoint(home).unwrap().url, mcp);
        accord(home, &["status"]).await.json();
    }
    drop(busy);
    stop.cancel();
    svc.wait().await.unwrap();
    let (svc, stop) = start(home).await;
    assert_eq!(svc.ui_url(), format!("http://127.0.0.1:{preferred}/ui/"));
    stop.cancel();
    svc.wait().await.unwrap();
}
