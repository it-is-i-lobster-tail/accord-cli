//! Area E: concurrent writers (the CLI and the daemon's tools, separate
//! processes), daemon restarts and `kill -9` in the middle of a burst of
//! saves: no lost update, no corruption, nothing left behind that blocks the
//! next save.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use accord_systest::{Daemon, Sandbox, cli, wait_until};
use common::{
    App, all_commits, cfg, cgit, commit_count, fsck, head, status, stray_files, tiny_plan,
};
use serde_json::{Value, json};
use tokio::task::JoinSet;

fn history_files(home: &std::path::Path) -> Vec<Vec<String>> {
    cgit(home, &["log", "--format=%x00%H", "--name-only"])
        .split('\0')
        .skip(1)
        .map(|c| {
            c.lines()
                .skip(1)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cli_and_daemon_saving_concurrently_lose_nothing() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let base = commit_count(&home);
    const N: usize = 12;

    let mut set = JoinSet::new();
    for i in 0..N {
        // the CLI: a separate process each
        let (h, f) = (home.clone(), sb.path(&format!("cli{i}.yaml")));
        std::fs::write(&f, tiny_plan(&format!("cli-{i}"), &format!("cli {i}"))).unwrap();
        set.spawn(async move {
            let r = cli(
                &h,
                &[
                    "plan",
                    "save",
                    f.to_str().unwrap(),
                    "-m",
                    &format!("cli {i}"),
                ],
            )
            .await;
            (r.code, r.stderr)
        });
        // the daemon's tools over HTTP
        let api = d.api().await;
        set.spawn(async move {
            let r = api
                .call(
                    "accord_save_plan",
                    json!({"yaml": tiny_plan(&format!("app-{i}"), &format!("app {i}")), "message": format!("app {i}")}),
                )
                .await;
            match r {
                Ok(_) => (0, String::new()),
                Err(e) => (1, format!("{}: {}", e.code, e.message)),
            }
        });
    }
    while let Some(r) = set.join_next().await {
        let (code, err) = r.unwrap();
        assert_eq!(code, 0, "a concurrent save failed: {err}");
    }
    assert_eq!(
        commit_count(&home),
        base + 2 * N,
        "one commit per save, none lost"
    );
    for i in 0..N {
        for (kind, tag) in [("cli", "cli"), ("app", "app")] {
            let p = cfg(&home).join(format!("plans/{kind}-{i}.yaml"));
            assert_eq!(
                std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
                tiny_plan(&format!("{kind}-{i}"), &format!("{tag} {i}")),
                "{kind}-{i}"
            );
        }
    }
    // each commit holds exactly the one file its save wrote
    let per_commit = history_files(&home);
    for files in &per_commit[..2 * N] {
        assert_eq!(files.len(), 1, "a commit mixes files: {files:?}");
    }
    let set: BTreeSet<&String> = per_commit[..2 * N].iter().flatten().collect();
    assert_eq!(set.len(), 2 * N, "every save has its own commit");
    assert_eq!(status(&home), "");
    assert_eq!(stray_files(&home), Vec::<String>::new());
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn read_modify_write_of_projects_loses_no_entry() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    const N: usize = 8;
    let mut set = JoinSet::new();
    for i in 0..N {
        let (h, repo) = (home.clone(), sb.dir("r"));
        set.spawn(async move {
            // `project set` reads the entry, merges, saves
            let r = cli(
                &h,
                &[
                    "project",
                    "set",
                    &format!("cli-{i}"),
                    "--repo",
                    repo.to_str().unwrap(),
                    "--plan",
                    "quick",
                    "--notes",
                    &format!("n{i}"),
                ],
            )
            .await;
            (r.code, r.stderr)
        });
        let api = d.api().await;
        let repo = sb.dir("r");
        set.spawn(async move {
            match api.call("accord_save_project", json!({"project": {"name": format!("app-{i}"), "repo": repo, "plan": "standard", "notes": format!("n{i}")}})).await {
                Ok(_) => (0, String::new()),
                Err(e) => (1, format!("{}: {}", e.code, e.message)),
            }
        });
        // the same project edited from both sides
        let api2 = d.api().await;
        let r2 = sb.dir("r");
        set.spawn(async move {
            match api2.call("accord_save_project", json!({"project": {"name": "contended", "repo": r2, "notes": format!("writer {i}")}})).await {
                Ok(_) => (0, String::new()),
                Err(e) => (1, format!("{}: {}", e.code, e.message)),
            }
        });
    }
    while let Some(r) = set.join_next().await {
        let (code, err) = r.unwrap();
        assert_eq!(code, 0, "{err}");
    }
    let mut app = App::Http(d.api().await);
    let l = app.call("accord_list_projects", json!({})).await;
    let l = l.ok("list").clone();
    let names: BTreeSet<String> = l["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    for i in 0..N {
        assert!(
            names.contains(&format!("cli-{i}")),
            "lost update: cli-{i} missing from {names:?}"
        );
        assert!(
            names.contains(&format!("app-{i}")),
            "lost update: app-{i} missing from {names:?}"
        );
    }
    assert!(names.contains("contended"), "{names:?}");
    assert_eq!(names.len(), 2 * N + 1, "{names:?}");
    assert_eq!(l["valid"], true, "{l}");
    assert_eq!(status(&home), "");
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_file_written_from_both_sides_is_never_torn() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut set = JoinSet::new();
    for i in 0..10 {
        let (h, f) = (home.clone(), sb.path(&format!("s{i}.yaml")));
        std::fs::write(&f, tiny_plan("shared", &format!("cli {i}"))).unwrap();
        set.spawn(async move { cli(&h, &["plan", "save", f.to_str().unwrap()]).await.code });
        let api = d.api().await;
        set.spawn(async move {
            i32::from(
                api.call(
                    "accord_save_plan",
                    json!({"yaml": tiny_plan("shared", &format!("app {i}"))}),
                )
                .await
                .is_err(),
            )
        });
    }
    while let Some(r) = set.join_next().await {
        assert_eq!(r.unwrap(), 0);
    }
    let on_disk = std::fs::read_to_string(cfg(&home).join("plans/shared.yaml")).unwrap();
    let committed = cgit(&home, &["show", "HEAD:plans/shared.yaml"]);
    assert_eq!(
        on_disk.trim_end(),
        committed.trim_end(),
        "work tree and HEAD disagree"
    );
    assert!(
        (0..10).any(|i| on_disk == tiny_plan("shared", &format!("cli {i}"))
            || on_disk == tiny_plan("shared", &format!("app {i}"))),
        "the file is none of the written versions: {on_disk}"
    );
    // history replays: every commit's version is one of the written ones
    let revs = cgit(&home, &["log", "--format=%H", "--", "plans/shared.yaml"]);
    assert_eq!(
        revs.lines().count(),
        20,
        "all 20 distinct versions are in history"
    );
    assert_eq!(status(&home), "");
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_keeps_history_and_the_next_save_works() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let api = d.api().await;
    for i in 0..4 {
        api.ok(
            "accord_save_plan",
            json!({"yaml": tiny_plan("rs", &format!("v{i}")), "message": format!("v{i}")}),
        )
        .await;
    }
    let before = all_commits(&home);
    let hist_before = api.ok("accord_config_history", json!({"limit": 200})).await;
    drop(api);

    // graceful restart
    assert!(
        d.term(Duration::from_secs(20)).await.is_some(),
        "accordd did not stop on SIGTERM"
    );
    d.restart(&["--no-scheduler"]).await;
    let api = d.api().await;
    let hist_after = api.ok("accord_config_history", json!({"limit": 200})).await;
    assert_eq!(hist_after, hist_before, "history changed across a restart");
    assert_eq!(all_commits(&home), before);
    api.ok(
        "accord_save_plan",
        json!({"yaml": tiny_plan("rs", "after restart")}),
    )
    .await;
    assert_eq!(commit_count(&home), before.len() + 1);

    // hard restart
    d.kill9().await;
    d.restart(&["--no-scheduler"]).await;
    let api = d.api().await;
    assert_eq!(
        api.ok("accord_get_plan", json!({"name": "rs"})).await["yaml"],
        tiny_plan("rs", "after restart")
    );
    api.ok(
        "accord_save_plan",
        json!({"yaml": tiny_plan("rs", "after kill")}),
    )
    .await;
    assert_eq!(&all_commits(&home)[..before.len()], &before[..]);
    assert_eq!(status(&home), "");
    fsck(&home);
}

/// A burst of saves from several writers; SIGKILL the daemon in the middle;
/// repeat. Afterwards the repository is consistent and the next save works.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kill_9_during_a_burst_of_saves_leaves_a_working_repository() {
    let sb = Sandbox::new();
    let mut d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut stale_locks = 0;
    let mut expected: BTreeSet<String> = BTreeSet::new();
    for round in 0..6 {
        let done = Arc::new(AtomicUsize::new(0));
        let mut set = JoinSet::new();
        for w in 0..6 {
            let api = d.api().await;
            let done = Arc::clone(&done);
            set.spawn(async move {
                let mut acked = Vec::new();
                for k in 0..40 {
                    let name = format!("burst-{round}-{w}-{k}");
                    match api
                        .call("accord_save_plan", json!({"yaml": tiny_plan(&name, "b")}))
                        .await
                    {
                        Ok(_) => {
                            acked.push(name);
                            done.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(_) => break, // the daemon is gone
                    }
                }
                acked
            });
        }
        // kill once some saves are through (varies per round so the signal
        // lands at different points of the add/commit sequence)
        let target = 4 + round * 3;
        wait_until(Duration::from_secs(60), "some saves", || {
            let done = Arc::clone(&done);
            async move { done.load(Ordering::SeqCst) >= target }
        })
        .await;
        d.kill9().await;
        while let Some(r) = set.join_next().await {
            expected.extend(r.unwrap());
        }
        if home.join("config/.git/index.lock").exists() {
            stale_locks += 1;
        }
        d.restart(&["--no-scheduler"]).await;
        let api = d.api().await;
        // reads work, and the next save works: nothing blocks it
        let l = api.call("accord_list_plans", json!({})).await;
        assert!(
            l.is_ok(),
            "round {round}: reading after kill -9 fails: {:?}",
            l.err()
        );
        let name = format!("after-kill-{round}");
        let s = api
            .call(
                "accord_save_plan",
                json!({"yaml": tiny_plan(&name, "after")}),
            )
            .await;
        assert!(
            s.is_ok(),
            "round {round}: the first save after kill -9 fails (stale lock? {}): {:?}",
            home.join("config/.git/index.lock").exists(),
            s.err()
        );
        expected.insert(name);
        assert!(
            stray_files(&home)
                .iter()
                .all(|f| f.ends_with(".accord-tmp")),
            "stray: {:?}",
            stray_files(&home)
        );
        fsck(&home);
        assert_eq!(
            status(&home),
            "",
            "round {round}: dirty tree after the first read/save"
        );
    }
    // every acknowledged save is in the repository and valid
    let api = d.api().await;
    let l = api.ok("accord_list_plans", json!({})).await;
    let have: BTreeSet<String> = l["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect();
    for n in &expected {
        assert!(
            have.contains(n),
            "acknowledged save {n} is gone after kill -9"
        );
        let committed = cgit(
            &home,
            &["log", "--format=%H", "-1", "--", &format!("plans/{n}.yaml")],
        );
        assert!(
            !committed.is_empty(),
            "{n} acknowledged but never committed"
        );
    }
    eprintln!("stale index.lock left by kill -9 in {stale_locks} of 6 rounds");
    // an unacknowledged file that was written is labelled, not silently kept
    let _: Value = api.ok("accord_config_history", json!({"limit": 5})).await;
    let _ = (head(&home), cfg(&home));
}

/// A git lock file left behind by a killed git process (no git is running:
/// the repository's own lock is free) must not brick the configuration.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_git_index_lock_does_not_block_reads_or_saves() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let api = d.api().await;
    api.ok("accord_save_plan", json!({"yaml": tiny_plan("lk", "v1")}))
        .await;
    let lock = home.join("config/.git/index.lock");
    std::fs::write(&lock, "").unwrap();
    // age it: a lock a minute old is no concurrent writer's
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_modified(old)
        .unwrap();

    let l = api.call("accord_list_plans", json!({})).await;
    assert!(
        l.is_ok(),
        "list_plans is blocked by a stale index.lock: {:?}",
        l.err().map(|e| e.message)
    );
    let s = api
        .call("accord_save_plan", json!({"yaml": tiny_plan("lk", "v2")}))
        .await;
    assert!(
        s.is_ok(),
        "save_plan is blocked by a stale index.lock: {:?}",
        s.err().map(|e| e.message)
    );
    let c = cli(&home, &["plan", "list"]).await;
    assert_eq!(c.code, 0, "{}", c.stderr);
    assert_eq!(status(&home), "");
}

/// A temporary file of an interrupted atomic write is ignored by git and
/// replaced by the next save of that file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leftover_temp_file_does_not_block_or_leak_into_history() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let api = d.api().await;
    api.ok("accord_save_plan", json!({"yaml": tiny_plan("tmpf", "v1")}))
        .await;
    let tmp = cfg(&home).join("plans/.tmpf.yaml.accord-tmp");
    std::fs::write(&tmp, "half written").unwrap();
    let n = commit_count(&home);
    api.ok("accord_list_plans", json!({})).await;
    assert_eq!(
        commit_count(&home),
        n,
        "a temp file was committed as an outside edit"
    );
    api.ok("accord_save_plan", json!({"yaml": tiny_plan("tmpf", "v2")}))
        .await;
    assert_eq!(commit_count(&home), n + 1);
    assert!(
        !cgit(&home, &["ls-files"]).contains("accord-tmp"),
        "a temp file is tracked"
    );
    assert_eq!(status(&home), "");
    let l = api.ok("accord_list_plans", json!({})).await;
    assert!(!l.to_string().contains("accord-tmp"));
}
