//! Area B: history and rollback of the configuration repository through
//! tools and CLI, checked against plain `git` in `<home>/config`; hand
//! edits; identical saves; delete guards.

mod common;

use accord_systest::{Daemon, Sandbox, cli, git};
use common::{App, all_commits, cfg, cgit, commit_count, fsck, head, status, tiny_plan};
use serde_json::{Value, json};

async fn save(app: &mut App, name: &str, tag: &str, msg: &str) -> String {
    let r = app
        .call(
            "accord_save_plan",
            json!({"yaml": tiny_plan(name, tag), "message": msg}),
        )
        .await;
    let v = r.ok("save plan");
    assert_eq!(v["changed"], true, "{v}");
    v["commit"].as_str().unwrap().to_owned()
}

fn ids(history: &Value) -> Vec<String> {
    history["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_diff_and_rollback_agree_with_git() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);

    let base = commit_count(&home);
    let a1 = save(&mut app, "alpha", "v1", "alpha first").await;
    let b1 = save(&mut app, "beta", "v1", "beta first").await;
    let a2 = save(&mut app, "alpha", "v2", "alpha second").await;
    let sel = app
        .call(
            "accord_save_selector",
            json!({"yaml": "version: 1\nmode: fixed\ndefault_plan: alpha\n", "message": "alpha is default"}),
        )
        .await;
    let sel = sel.ok("selector")["commit"].as_str().unwrap().to_owned();
    let a3 = save(&mut app, "alpha", "v3", "alpha third").await;
    assert_eq!(commit_count(&home), base + 5);
    assert_eq!(status(&home), "");

    // ---- history agrees with git, newest first, with who and why.
    let h = app
        .call("accord_config_history", json!({"limit": 200}))
        .await;
    let h = h.ok("history").clone();
    let git_ids: Vec<String> = cgit(&home, &["log", "--format=%H"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(ids(&h), git_ids, "history lists exactly git log");
    let first = &h["commits"][0];
    assert_eq!(first["id"], json!(a3));
    assert_eq!(first["actor"], "app");
    assert_eq!(first["files"], json!(["plans/alpha.yaml"]));
    assert!(
        first["message"].as_str().unwrap().contains("alpha third"),
        "{first}"
    );
    assert!(first["time"].is_string() && first["short_id"].is_string());
    assert_eq!(
        h["commits"].as_array().unwrap().last().unwrap()["actor"],
        Value::Null,
        "the initial commit has no actor"
    );
    // limit
    let two = app.call("accord_config_history", json!({"limit": 2})).await;
    assert_eq!(ids(two.ok("limit 2")), git_ids[..2].to_vec());
    // file filter
    let fa = app
        .call("accord_config_history", json!({"file": "plans/alpha.yaml"}))
        .await;
    assert_eq!(ids(fa.ok("filter")), [a3.clone(), a2.clone(), a1.clone()]);
    let git_fa: Vec<String> = cgit(&home, &["log", "--format=%H", "--", "plans/alpha.yaml"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(ids(fa.ok("filter")), git_fa);
    let fs_ = app
        .call("accord_config_history", json!({"file": "selector.yaml"}))
        .await;
    assert_eq!(ids(fs_.ok("selector filter")), std::slice::from_ref(&sel));

    // ---- diff of one commit, limited to its file.
    let df = app
        .call(
            "accord_config_history",
            json!({"file": "plans/alpha.yaml", "limit": 1, "diff_commit": a2}),
        )
        .await;
    let diff = df.ok("diff")["diff"]["diff"].as_str().unwrap().to_owned();
    assert!(
        diff.contains("-description: Tiny plan v1") && diff.contains("+description: Tiny plan v2"),
        "{diff}"
    );
    assert!(!diff.contains("beta"), "diff limited to the file: {diff}");
    let full = app
        .call(
            "accord_config_history",
            json!({"limit": 1, "diff_commit": sel}),
        )
        .await;
    assert!(
        full.ok("selector diff")["diff"]["diff"]
            .as_str()
            .unwrap()
            .contains("+default_plan: alpha")
    );
    // CLI agrees
    let c_hist = cli(&home, &["plan", "history", "--file", "plans/alpha.yaml"]).await;
    assert_eq!(c_hist.code, 0, "{}", c_hist.stderr);
    let cli_ids: Vec<String> = c_hist
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(cli_ids, git_fa);
    let c_diff = cli(&home, &["plan", "diff", &a2, "--file", "plans/alpha.yaml"]).await;
    assert!(
        c_diff.stdout.contains("+description: Tiny plan v2"),
        "{}",
        c_diff.stdout
    );

    // ---- rollback ONE file: only it changes; history is only appended.
    let before = all_commits(&home);
    let head_before = head(&home);
    let rb = app
        .call(
            "accord_config_rollback",
            json!({"commit": a1, "file": "plans/alpha.yaml", "message": "back to v1"}),
        )
        .await;
    let rb = rb.ok("rollback file").clone();
    assert_eq!(rb["changed"], true, "{rb}");
    assert_eq!(rb["files"], json!(["plans/alpha.yaml"]));
    let on_disk = |n: &str| std::fs::read_to_string(cfg(&home).join("plans").join(n)).unwrap();
    assert_eq!(on_disk("alpha.yaml"), tiny_plan("alpha", "v1"));
    assert_eq!(
        on_disk("beta.yaml"),
        tiny_plan("beta", "v1"),
        "beta untouched"
    );
    assert!(
        std::fs::read_to_string(cfg(&home).join("selector.yaml"))
            .unwrap()
            .contains("alpha")
    );
    assert_eq!(
        commit_count(&home),
        before.len() + 1,
        "exactly one new commit"
    );
    assert_eq!(
        cgit(&home, &["rev-parse", "HEAD~1"]),
        head_before,
        "append only"
    );
    let after = all_commits(&home);
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "no old commit was rewritten"
    );
    for c in [&a1, &b1, &a2, &sel, &a3] {
        git(&cfg(&home), &["cat-file", "-e", &format!("{c}^{{commit}}")]);
    }
    assert!(cgit(&home, &["log", "-1", "--format=%B"]).contains("back to v1"));
    assert_eq!(status(&home), "");
    // a rollback can itself be rolled back
    let again = app
        .call(
            "accord_config_rollback",
            json!({"commit": a3, "file": "plans/alpha.yaml"}),
        )
        .await;
    again.ok("rollback the rollback");
    assert_eq!(on_disk("alpha.yaml"), tiny_plan("alpha", "v3"));

    // ---- rollback the WHOLE repository to just after beta v1: selector.yaml
    // did not exist then, so it is removed; alpha is v1 again.
    let rb = app
        .call("accord_config_rollback", json!({"commit": b1}))
        .await;
    rb.ok("whole rollback");
    assert_eq!(on_disk("alpha.yaml"), tiny_plan("alpha", "v1"));
    assert_eq!(on_disk("beta.yaml"), tiny_plan("beta", "v1"));
    assert!(
        !cfg(&home).join("selector.yaml").exists(),
        "a file absent at the commit is removed"
    );
    assert_eq!(status(&home), "");
    assert!(all_commits(&home).len() >= before.len() + 3);
    let now = all_commits(&home);
    assert_eq!(&now[..before.len()], &before[..], "still append-only");
    // rollback to the commit that is already the content: no new commit
    let n = commit_count(&home);
    let noop = app
        .call("accord_config_rollback", json!({"commit": head(&home)}))
        .await;
    assert_eq!(noop.ok("noop rollback")["changed"], false, "{}", noop.body);
    assert_eq!(commit_count(&home), n);

    // ---- CLI rollback of a file.
    let r = cli(
        &home,
        &[
            "plan",
            "rollback",
            &a3,
            "--file",
            "plans/alpha.yaml",
            "-m",
            "cli says v3",
        ],
    )
    .await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(on_disk("alpha.yaml"), tiny_plan("alpha", "v3"));
    let latest = cgit(&home, &["log", "-1", "--format=%B"]);
    assert!(
        latest.contains("cli says v3") && latest.to_lowercase().contains("cli"),
        "{latest}"
    );
    let hist = app.call("accord_config_history", json!({"limit": 1})).await;
    assert_eq!(hist.ok("h")["commits"][0]["actor"], "cli");
    // unknown / ambiguous commits
    let nf = app
        .call(
            "accord_config_rollback",
            json!({"commit": "deadbeefdeadbeef"}),
        )
        .await;
    assert_eq!(nf.code("unknown commit"), "not_found");
    fsck(&home);
    assert_eq!(status(&home), "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hand_edits_are_committed_and_labelled() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    save(&mut app, "gamma", "v1", "gamma").await;
    let n = commit_count(&home);

    // a valid edit of an existing file plus a new file, by hand
    std::fs::write(
        cfg(&home).join("plans/gamma.yaml"),
        tiny_plan("gamma", "by hand"),
    )
    .unwrap();
    std::fs::write(
        cfg(&home).join("plans/delta.yaml"),
        tiny_plan("delta", "by hand"),
    )
    .unwrap();
    assert_ne!(status(&home), "", "git sees the hand edit");
    let h = app.call("accord_config_history", json!({"limit": 3})).await;
    let h = h.ok("history picks up hand edits").clone();
    let top = &h["commits"][0];
    assert_eq!(top["outside_edit"], true, "{top}");
    assert_eq!(top["actor"], Value::Null, "{top}");
    assert!(
        top["subject"]
            .as_str()
            .unwrap()
            .starts_with("Edited outside Accord"),
        "{top}"
    );
    let files: Vec<&str> = top["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        files.contains(&"plans/gamma.yaml") && files.contains(&"plans/delta.yaml"),
        "{top}"
    );
    assert_eq!(commit_count(&home), n + 1);
    assert_eq!(status(&home), "", "committed");
    // reading again does not commit again
    app.call("accord_list_plans", json!({})).await.ok("list");
    assert_eq!(commit_count(&home), n + 1, "an idempotent sync");
    // the plan written by hand is usable
    let l = app.call("accord_list_plans", json!({})).await;
    let l = l.ok("list").clone();
    let delta = l["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "delta")
        .unwrap();
    assert_eq!(
        (delta["valid"].clone(), delta["source"].clone()),
        (json!(true), json!("user"))
    );

    // an INVALID hand edit is still committed, and reported
    std::fs::write(
        cfg(&home).join("plans/gamma.yaml"),
        tiny_plan("gamma", "x").replace("kind: implement", "kind: verify"),
    )
    .unwrap();
    let l = app.call("accord_list_plans", json!({})).await;
    let l = l.ok("list after invalid edit").clone();
    let g = l["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "gamma")
        .unwrap();
    assert_eq!(g["valid"], false, "{g}");
    assert!(!g["problems"].as_array().unwrap().is_empty(), "{g}");
    assert_eq!(status(&home), "", "even an invalid edit is committed");
    let h = app.call("accord_config_history", json!({"limit": 1})).await;
    assert_eq!(h.ok("h")["commits"][0]["outside_edit"], true);
    // an invalid plan cannot be selected
    let repo = sb.trusted_repo(&home).await;
    let st = app
        .call(
            "accord_start_objective",
            json!({"title": "t", "description": "d", "repo_path": repo, "request_id": "inv-1",
                   "criteria": [{"text": "c"}], "plan": "gamma"}),
        )
        .await;
    assert!(
        st.is_error,
        "an invalid plan must not start an objective: {}",
        st.body
    );
    // and can be repaired through a save
    save(&mut app, "gamma", "fixed", "repair").await;
    let g = app.call("accord_get_plan", json!({"name": "gamma"})).await;
    assert_eq!(g.ok("get")["valid"], true);

    // the CLI reading also syncs: an edit made while the daemon is idle
    std::fs::write(
        cfg(&home).join("selector.yaml"),
        "version: 1\nmode: fixed\ndefault_plan: delta\n",
    )
    .unwrap();
    let before = commit_count(&home);
    let c = cli(&home, &["plan", "history", "--limit", "1"]).await;
    assert_eq!(c.code, 0, "{}", c.stderr);
    assert_eq!(c.json()[0]["outside_edit"], true);
    assert_eq!(commit_count(&home), before + 1);
    fsck(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_saves_make_no_commit() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    save(&mut app, "eps", "v1", "first").await;
    let check = |what: &'static str, out: common::Out, n: usize| {
        let v = out.ok(what).clone();
        let changed = v.get("committed").map_or(&v["changed"], |c| &c["changed"]);
        assert_eq!(changed, &json!(false), "{what}: {v}");
        assert_eq!(commit_count(&home), n, "{what} made a commit");
    };
    let n = commit_count(&home);
    check(
        "plan",
        app.call("accord_save_plan", json!({"yaml": tiny_plan("eps", "v1")}))
            .await,
        n,
    );
    let sel = "version: 1\nmode: fixed\ndefault_plan: eps\n";
    app.call("accord_save_selector", json!({"yaml": sel}))
        .await
        .ok("sel");
    let n = commit_count(&home);
    check(
        "selector",
        app.call("accord_save_selector", json!({"yaml": sel})).await,
        n,
    );
    let p = json!({"name": "site", "repo": sb.repo(), "plan": "eps"});
    app.call("accord_save_project", json!({"project": p}))
        .await
        .ok("proj");
    let n = commit_count(&home);
    check(
        "project",
        app.call("accord_save_project", json!({"project": p})).await,
        n,
    );
    let sk = "---\nname: sk\ndescription: d\n---\nhello\n";
    app.call("accord_save_skill", json!({"name": "sk", "content": sk}))
        .await
        .ok("sk");
    let n = commit_count(&home);
    check(
        "skill",
        app.call("accord_save_skill", json!({"name": "sk", "content": sk}))
            .await,
        n,
    );
    app.call("accord_init_plans", json!({})).await.ok("init");
    let n = commit_count(&home);
    check(
        "init again",
        app.call("accord_init_plans", json!({})).await,
        n,
    );
    // the same through the CLI (file with the same text)
    let f = sb.path("eps.yaml");
    std::fs::write(&f, tiny_plan("eps", "v1")).unwrap();
    let r = cli(&home, &["plan", "save", f.to_str().unwrap()]).await;
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(commit_count(&home), n, "CLI identical save");
    assert_eq!(status(&home), "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_guards_name_their_referrers() {
    let sb = Sandbox::new();
    let d = Daemon::start(&sb.home(), &["--no-scheduler"]).await;
    let home = d.home.clone();
    let mut app = App::Http(d.api().await);
    save(&mut app, "zeta", "v1", "zeta").await;

    // referenced by the selector (rule) and by a project
    let sel = "version: 1\nmode: fixed\ndefault_plan: full\nrules:\n  small: {plan: zeta}\n";
    app.call("accord_save_selector", json!({"yaml": sel}))
        .await
        .ok("sel");
    let repo = sb.repo();
    app.call(
        "accord_save_project",
        json!({"project": {"name": "site", "repo": repo, "plan": "zeta"}}),
    )
    .await
    .ok("project");
    let n = commit_count(&home);
    let r = app
        .call("accord_delete_plan", json!({"name": "zeta"}))
        .await;
    assert_eq!(r.code("delete referenced plan"), "invalid");
    let refs = r.body["details"]["referrers"].clone();
    let refs: Vec<&str> = refs
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(refs.iter().any(|s| s.contains("selector.yaml")), "{refs:?}");
    assert!(
        refs.iter()
            .any(|s| s.contains("projects.yaml") && s.contains("site")),
        "{refs:?}"
    );
    assert_eq!(commit_count(&home), n, "refused delete changed nothing");
    assert!(cfg(&home).join("plans/zeta.yaml").exists());
    // CLI too
    let c = cli(&home, &["plan", "delete", "zeta"]).await;
    assert_ne!(c.code, 0);
    assert!(c.stderr.contains("selector.yaml"), "{}", c.stderr);
    assert_eq!(commit_count(&home), n);
    // remove the referrers, then it goes
    app.call(
        "accord_save_selector",
        json!({"yaml": "version: 1\nmode: fixed\ndefault_plan: full\n"}),
    )
    .await
    .ok("sel2");
    let r = app
        .call("accord_delete_plan", json!({"name": "zeta"}))
        .await;
    assert_eq!(r.code("still named by the project"), "invalid");
    app.call("accord_delete_project", json!({"name": "site"}))
        .await
        .ok("del project");
    app.call("accord_delete_plan", json!({"name": "zeta"}))
        .await
        .ok("delete plan");
    assert!(!cfg(&home).join("plans/zeta.yaml").exists());

    // a skill used by a plan
    let skill = "---\nname: house-style\ndescription: Our style.\n---\nBe terse.\n";
    let bad = app
        .call(
            "accord_save_plan",
            json!({"yaml": plan_with_skill("uses-skill", "house-style")}),
        )
        .await;
    assert_eq!(
        bad.code("missing skill"),
        "invalid",
        "a plan may not name a skill that does not exist: {}",
        bad.body
    );
    app.call(
        "accord_save_skill",
        json!({"name": "house-style", "content": skill}),
    )
    .await
    .ok("skill");
    app.call(
        "accord_save_plan",
        json!({"yaml": plan_with_skill("uses-skill", "house-style")}),
    )
    .await
    .ok("plan with skill");
    let n = commit_count(&home);
    let r = app
        .call("accord_delete_skill", json!({"name": "house-style"}))
        .await;
    assert_eq!(r.code("delete used skill"), "invalid");
    let refs = r.body["details"]["referrers"].to_string();
    assert!(refs.contains("uses-skill"), "{refs}");
    assert_eq!(commit_count(&home), n);
    let gs = app
        .call("accord_get_skill", json!({"name": "house-style"}))
        .await;
    assert!(
        gs.ok("get skill")["referenced_by"]
            .to_string()
            .contains("uses-skill")
    );
    let ls = app.call("accord_list_skills", json!({})).await;
    assert!(ls.ok("list skills").to_string().contains("uses-skill"));
    app.call("accord_delete_plan", json!({"name": "uses-skill"}))
        .await
        .ok("remove user");
    app.call("accord_delete_skill", json!({"name": "house-style"}))
        .await
        .ok("skill goes");

    // built-ins without a file cannot be deleted; an override can, and the built-in returns
    let r = app
        .call("accord_delete_plan", json!({"name": "standard"}))
        .await;
    assert!(r.is_error, "{}", r.body);
    save(&mut app, "standard", "override", "override").await;
    let l = app.call("accord_list_plans", json!({})).await;
    let std = l.ok("l")["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "standard")
        .unwrap()
        .clone();
    assert_eq!(std["source"], "override");
    app.call("accord_delete_plan", json!({"name": "standard"}))
        .await
        .ok("delete override");
    let l = app.call("accord_list_plans", json!({})).await;
    let std = l.ok("l")["plans"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "standard")
        .unwrap()
        .clone();
    assert_eq!(std["source"], "builtin");
    fsck(&home);
    assert_eq!(status(&home), "");
}

fn plan_with_skill(name: &str, skill: &str) -> String {
    tiny_plan(name, "skill").replace(
        "    profile: claude\n",
        &format!("    profile: claude\n    skills: [{skill}]\n"),
    )
}
