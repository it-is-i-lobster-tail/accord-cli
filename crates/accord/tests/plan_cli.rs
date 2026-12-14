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
    assert_eq!(names(&l), ["full", "quick", "standard"]);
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

    // The web editor link carries the user token in the fragment.
    let o = accord(h, &["ui"]).await;
    assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
    let token = std::fs::read_to_string(h.join("user.token")).expect("user token");
    assert_eq!(
        o.stdout.trim(),
        format!("{}#token={}", svc.ui_url(), token.trim())
    );
    assert!(o.stdout.contains("/ui/#token="), "{}", o.stdout);
    let help = accord(h, &["ui", "--help"]).await;
    assert!(help.stdout.contains("fragment"), "{}", help.stdout);
    assert!(help.stdout.contains("do not share"), "{}", help.stdout);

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
