//! Real git in temporary directories.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use accord_config::{Actor, ChangeBy, ConfigRepo};
use accord_core::{Code, TestClock};
use accord_plan::{InitAction, ProjectSpec};

fn open(dir: &Path) -> ConfigRepo {
    ConfigRepo::open(
        dir,
        &accord_core::Config::default(),
        Arc::new(TestClock::default()),
    )
    .unwrap()
}

fn by(a: Actor) -> ChangeBy {
    ChangeBy::new(a)
}

/// A minimal valid plan named `name`, optionally using a skill.
fn plan(name: &str, skill: Option<&str>) -> String {
    let skills = skill
        .map(|s| format!("\n    skills: [{s}]"))
        .unwrap_or_default();
    format!(
        "version: 1\nname: {name}\ndescription: test plan\nacceptance: none\nagents:\n  impl:\n    profile: claude{skills}\nphases:\n  - id: implement\n    kind: implement\n    agent: impl\n"
    )
}

fn count(repo: &ConfigRepo) -> usize {
    repo.history(None, 1000).unwrap().len()
}

#[test]
fn init_is_idempotent() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    assert!(d.path().join("config/.git").is_dir());
    let h1 = r.head().unwrap();
    assert_eq!(count(&r), 1);
    let r2 = open(d.path());
    assert_eq!(r2.head().unwrap(), h1);
    assert_eq!(count(&r2), 1);
    // Local identity in the repository's own config; no remotes.
    let cfg = fs::read_to_string(d.path().join("config/.git/config")).unwrap();
    assert!(cfg.contains("name = Accord"), "{cfg}");
    assert!(cfg.contains("email = accord@localhost"), "{cfg}");
    assert!(!cfg.contains("[remote"), "{cfg}");
    let hist = r.history(None, 10).unwrap();
    assert_eq!(hist[0].author, "Accord <accord@localhost>");
    assert!(hist[0].files.contains(&".gitignore".to_owned()));
}

#[test]
fn existing_files_are_recorded_by_the_initial_commit() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("config/plans")).unwrap();
    fs::write(d.path().join("config/plans/mine.yaml"), plan("mine", None)).unwrap();
    let r = open(d.path());
    assert_eq!(count(&r), 1);
    assert!(r.sync().unwrap().is_none());
    assert!(
        r.list_plans()
            .unwrap()
            .iter()
            .any(|p| p.name == "mine" && p.valid)
    );
}

#[test]
fn save_commits_exactly_one_commit() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let c = r
        .save_plan(
            "tiny",
            &plan("tiny", None),
            &by(Actor::WebEditor).with_message("first try"),
        )
        .unwrap();
    assert!(c.changed);
    assert_eq!(c.subject, "Create plan tiny (by web editor)");
    assert_eq!(c.files, vec!["plans/tiny.yaml"]);
    assert!(c.outside_edits.is_none());
    let h = r.history(None, 10).unwrap();
    assert_eq!(h.len(), 2);
    assert_eq!(h[0].id, c.commit);
    assert_eq!(h[0].subject, "Create plan tiny (by web editor)");
    assert_eq!(h[0].actor, Some(Actor::WebEditor));
    assert!(!h[0].outside_edit);
    assert!(h[0].message.contains("first try"));
    assert!(!h[0].message.contains("Accord-Actor"));
    assert_eq!(h[0].files, vec!["plans/tiny.yaml"]);
    assert_eq!(h[0].time.unix_timestamp(), TestClock::default().now_ts());

    // Saving the same content again: no commit.
    let again = r
        .save_plan("tiny", &plan("tiny", None), &by(Actor::Cli))
        .unwrap();
    assert!(!again.changed);
    assert_eq!(again.commit, c.commit);
    assert_eq!(count(&r), 2);

    // An update names itself as such.
    let upd = r
        .save_plan(
            "tiny",
            &plan("tiny", None).replace("test plan", "changed"),
            &by(Actor::User),
        )
        .unwrap();
    assert_eq!(upd.subject, "Update plan tiny (by user)");
    assert_eq!(count(&r), 3);
    let doc = r.get_plan("tiny").unwrap();
    assert_eq!(doc.summary.description, "changed");
    assert_eq!(doc.parsed.unwrap()["name"], "tiny");
}

trait Ts {
    fn now_ts(&self) -> i64;
}
impl Ts for TestClock {
    fn now_ts(&self) -> i64 {
        accord_core::Clock::now(self).unix_timestamp()
    }
}

#[test]
fn invalid_save_is_refused_and_nothing_is_written() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let head = r.head().unwrap();
    // Unknown profile, unknown skill.
    let bad = plan("bad", Some("missing-skill")).replace("profile: claude", "profile: nobody");
    let e = r.save_plan("bad", &bad, &by(Actor::User)).unwrap_err();
    assert!(e.is(Code::Invalid));
    let problems = e.details.unwrap()["problems"].as_array().unwrap().clone();
    assert!(problems.len() >= 2, "{problems:?}");
    assert!(!d.path().join("config/plans/bad.yaml").exists());
    // Name mismatch.
    let e = r
        .save_plan("other", &plan("tiny", None), &by(Actor::User))
        .unwrap_err();
    assert!(e.is(Code::Invalid));
    // Unparseable selector, unknown plan in projects.
    assert!(
        r.save_selector("version: 1\nbogus: 1\n", &by(Actor::User))
            .is_err()
    );
    assert!(
        r.save_projects(
            "version: 1\nprojects:\n  - {name: a, repo: /r/a, plan: nope}\n",
            &by(Actor::User)
        )
        .is_err()
    );
    assert!(!d.path().join("config/selector.yaml").exists());
    assert!(!d.path().join("config/projects.yaml").exists());
    // Empty skill.
    assert!(r.save_skill("s", "  \n", &by(Actor::User)).is_err());
    // The supported per-skill size is checked before a plan can launch it.
    let large = "s".repeat(accord_config::MAX_SKILL_BYTES + 1);
    let e = r.save_skill("s", &large, &by(Actor::User)).unwrap_err();
    assert!(e.is(Code::Invalid));
    assert!(e.details.unwrap().to_string().contains("at most 262144"));
    assert!(!d.path().join("config/skills").exists());
    assert_eq!(r.head().unwrap(), head);
    assert_eq!(count(&r), 1);
    // Validation without saving reports the same.
    let v = r.validate_plan(&bad, Some("bad")).unwrap();
    assert!(!v.valid);
    assert!(v.problems.len() >= 2);
    let v = r.validate_plan(&plan("tiny", None), None).unwrap();
    assert!(v.valid, "{:?}", v.problems);
}

#[test]
fn saving_a_plan_that_breaks_the_selector_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    let two = format!(
        "{}  - id: integrate\n    kind: integrate\n    agent: impl\n",
        plan("two", None)
    );
    r.save_plan("two", &two, &u).unwrap();
    // Invalid on its own: skips a phase the plan does not have.
    assert!(
        r.save_selector(
            "version: 1\ndefault_plan: two\nrules:\n  small: {plan: two, skip: [nope]}\n",
            &u,
        )
        .is_err()
    );
    r.save_selector(
        "version: 1\ndefault_plan: two\nrules:\n  small: {plan: two, skip: [integrate]}\n",
        &u,
    )
    .unwrap();
    let n = count(&r);
    // Dropping the phase the selector skips would break the selector.
    let e = r.save_plan("two", &plan("two", None), &u).unwrap_err();
    assert!(e.is(Code::Invalid));
    assert!(e.message.contains("selector.yaml"), "{}", e.message);
    assert_eq!(count(&r), n);
    assert_eq!(
        fs::read_to_string(d.path().join("config/plans/two.yaml")).unwrap(),
        two
    );
    // Deleting it is refused because the selector names it.
    let e = r.delete_plan("two", &u).unwrap_err();
    assert!(e.is(Code::Invalid));
    assert_eq!(e.details.unwrap()["referrers"][0], "selector.yaml");
    assert!(d.path().join("config/plans/two.yaml").exists());
}

#[test]
fn hand_edits_are_committed_by_sync_and_invalid_ones_reported() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let cfg = d.path().join("config");
    fs::create_dir_all(cfg.join("plans")).unwrap();
    fs::write(cfg.join("plans/good.yaml"), plan("good", None)).unwrap();
    fs::write(
        cfg.join("plans/broken.yaml"),
        "version: 1\nname: broken\nbogus: [\n",
    )
    .unwrap();
    fs::write(cfg.join("notes.txt"), "hello").unwrap();
    let rep = r.sync().unwrap().expect("hand edits");
    assert_eq!(
        rep.files,
        vec!["notes.txt", "plans/broken.yaml", "plans/good.yaml"]
    );
    let bad: Vec<&str> = rep.problems.iter().map(|p| p.file.as_str()).collect();
    assert_eq!(bad, vec!["notes.txt", "plans/broken.yaml"]);
    let h = r.history(None, 10).unwrap();
    assert_eq!(h.len(), 2);
    assert!(h[0].subject.starts_with("Edited outside Accord: "));
    assert!(h[0].subject.contains("plans/broken.yaml"));
    assert!(h[0].outside_edit);
    assert_eq!(h[0].actor, None);
    // Nothing left: the next sync is a no-op.
    assert!(r.sync().unwrap().is_none());
    // Invalid plans are listed, not selectable.
    let plans = r.list_plans().unwrap();
    let broken = plans.iter().find(|p| p.name == "broken").unwrap();
    assert!(!broken.valid);
    assert!(!r.loaded().unwrap().library.names().contains(&"broken"));

    // A removal by hand is picked up by the next write, which reports it.
    fs::remove_file(cfg.join("notes.txt")).unwrap();
    let c = r
        .save_skill("house-style", "# House style\n", &by(Actor::App))
        .unwrap();
    let outside = c.outside_edits.expect("removal synced first");
    assert_eq!(outside.files, vec!["notes.txt"]);
    assert_eq!(c.files, vec!["skills/house-style/SKILL.md"]);
    assert_eq!(count(&r), 4);
}

#[test]
fn delete_guards() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    r.save_skill(
        "house-style",
        "---\ndescription: Our style\n---\nBe terse.\n",
        &u,
    )
    .unwrap();
    // A plan using a missing skill is refused; with the skill it saves.
    assert!(
        r.save_plan("styled", &plan("styled", Some("nope")), &u)
            .is_err()
    );
    r.save_plan("styled", &plan("styled", Some("house-style")), &u)
        .unwrap();
    let skills = r.list_skills().unwrap();
    assert_eq!(skills[0].description.as_deref(), Some("Our style"));
    assert_eq!(skills[0].referenced_by, vec!["plans/styled.yaml"]);

    let e = r.delete_skill("house-style", &u).unwrap_err();
    assert!(e.is(Code::Invalid));
    assert_eq!(e.details.unwrap()["referrers"][0], "plans/styled.yaml");
    assert!(d.path().join("config/skills/house-style/SKILL.md").exists());

    // Plan referenced by a project.
    r.save_project(
        &ProjectSpec {
            name: "acc".into(),
            repo: "/src/acc".into(),
            plan: Some("styled".into()),
            selector: None,
            notes: Some("notes".into()),
        },
        &u,
    )
    .unwrap();
    let e = r.delete_plan("styled", &u).unwrap_err();
    assert!(e.is(Code::Invalid));
    assert!(
        e.details.unwrap()["referrers"][0]
            .as_str()
            .unwrap()
            .starts_with("projects.yaml")
    );
    // Remove the project, then the plan, then the skill.
    let before = count(&r);
    let c = r.delete_project("acc", &u).unwrap();
    assert_eq!(c.subject, "Delete project acc (by user)");
    r.delete_plan("styled", &u).unwrap();
    let c = r.delete_skill("house-style", &u).unwrap();
    assert_eq!(c.files, vec!["skills/house-style/SKILL.md"]);
    assert!(!d.path().join("config/skills/house-style").exists());
    assert_eq!(count(&r), before + 3);

    // Unknown things.
    assert!(
        r.delete_skill("house-style", &u)
            .unwrap_err()
            .is(Code::NotFound)
    );
    assert!(r.delete_plan("nope", &u).unwrap_err().is(Code::NotFound));
    assert!(r.delete_project("acc", &u).unwrap_err().is(Code::NotFound));
    // A built-in without a user file cannot be deleted.
    assert!(r.delete_plan("full", &u).unwrap_err().is(Code::Invalid));
}

#[test]
fn deleting_an_override_brings_back_the_builtin() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::Cli);
    let init = r.init_builtins(false, &u).unwrap();
    assert_eq!(init.files.len(), 4);
    assert!(init.files.iter().all(|f| f.action == InitAction::Written));
    assert!(
        init.committed.problems.is_empty(),
        "{:?}",
        init.committed.problems
    );
    let again = r.init_builtins(false, &u).unwrap();
    assert!(again.files.iter().all(|f| f.action == InitAction::Kept));
    assert!(!again.committed.changed);
    let forced = r.init_builtins(true, &u).unwrap();
    assert!(
        forced
            .files
            .iter()
            .all(|f| f.action == InitAction::Overwritten)
    );
    assert!(!forced.committed.changed);

    let plans = r.list_plans().unwrap();
    let full = plans.iter().find(|p| p.name == "full").unwrap();
    assert_eq!(full.source, accord_config::PlanSource::Override);
    // The selector names `full`, but a built-in remains: allowed.
    let c = r.delete_plan("full", &u).unwrap();
    assert_eq!(c.subject, "Delete plan override full (by CLI)");
    let plans = r.list_plans().unwrap();
    let full = plans.iter().find(|p| p.name == "full").unwrap();
    assert_eq!(full.source, accord_config::PlanSource::Builtin);
}

#[test]
fn history_filter_diff_and_show() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    let a1 = r.save_plan("a", &plan("a", None), &u).unwrap();
    r.save_plan("b", &plan("b", None), &u).unwrap();
    let a2 = r
        .save_plan("a", &plan("a", None).replace("test plan", "second"), &u)
        .unwrap();
    let ha = r.history(Some("plans/a.yaml"), 100).unwrap();
    assert_eq!(
        ha.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        vec![a2.commit.clone(), a1.commit.clone()]
    );
    assert_eq!(r.history(Some("plans/b.yaml"), 100).unwrap().len(), 1);
    assert_eq!(r.history(None, 2).unwrap().len(), 2);
    assert!(r.history(Some("selector.yaml"), 10).unwrap().is_empty());

    let diff = r.diff(&a2.commit, None).unwrap();
    assert!(diff.contains("-description: test plan"), "{diff}");
    assert!(diff.contains("+description: second"), "{diff}");
    let diff = r.diff(&a2.short_id, Some("plans/b.yaml")).unwrap();
    assert!(diff.is_empty(), "{diff}");
    // The initial commit diffs against nothing.
    let first = r.history(None, 100).unwrap().last().unwrap().id.clone();
    assert!(r.diff(&first, None).unwrap().contains("+.*.accord-tmp"));

    assert_eq!(r.show(&a1.commit, "plans/a.yaml").unwrap(), plan("a", None));
    assert!(
        r.show(&a1.commit, "plans/b.yaml")
            .unwrap_err()
            .is(Code::NotFound)
    );
    assert!(
        r.show("deadbeef", "plans/a.yaml")
            .unwrap_err()
            .is(Code::NotFound)
    );
}

#[test]
fn rollback_one_file_and_whole_tree() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    let a1 = r.save_plan("a", &plan("a", None), &u).unwrap();
    r.save_plan("a", &plan("a", None).replace("test plan", "v2"), &u)
        .unwrap();
    r.save_plan("b", &plan("b", None), &u).unwrap();
    let n = count(&r);

    let c = r
        .rollback(&a1.short_id, Some("plans/a.yaml"), &by(Actor::WebEditor))
        .unwrap();
    assert!(c.changed);
    assert_eq!(
        c.subject,
        format!("Roll back plans/a.yaml to {} (by web editor)", a1.short_id)
    );
    assert_eq!(c.files, vec!["plans/a.yaml"]);
    assert_eq!(count(&r), n + 1);
    assert_eq!(
        fs::read_to_string(d.path().join("config/plans/a.yaml")).unwrap(),
        plan("a", None)
    );
    assert!(d.path().join("config/plans/b.yaml").exists());
    // The old commits are all still there.
    assert!(
        r.history(None, 100)
            .unwrap()
            .iter()
            .any(|h| h.id == a1.commit)
    );

    // Whole tree back to before "b" existed: b is removed.
    let c = r.rollback(&a1.commit, None, &u).unwrap();
    assert!(c.changed);
    assert!(c.subject.starts_with("Roll back configuration to "));
    assert_eq!(c.files, vec!["plans/b.yaml"]);
    assert!(!d.path().join("config/plans/b.yaml").exists());
    assert_eq!(count(&r), n + 2);
    assert!(r.sync().unwrap().is_none());

    // Whole tree to the initial commit: a is gone too.
    let first = r.history(None, 100).unwrap().last().unwrap().id.clone();
    let c = r.rollback(&first, None, &u).unwrap();
    assert_eq!(c.files, vec!["plans/a.yaml"]);
    assert_eq!(count(&r), n + 3);
    // Rolling back to the same state again changes nothing.
    let c = r.rollback(&first, None, &u).unwrap();
    assert!(!c.changed);
    assert_eq!(count(&r), n + 3);
}

#[test]
fn rollback_to_an_invalid_state_is_allowed_and_reported() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    r.save_skill("s1", "skill\n", &u).unwrap();
    let before_skill_used = r.head().unwrap();
    r.save_plan("p", &plan("p", Some("s1")), &u).unwrap();
    // Rolling the plan back before it existed removes it; rolling the skill
    // back before it existed (while the plan uses it) is allowed but
    // reported.
    let first = r.history(None, 100).unwrap().last().unwrap().id.clone();
    let c = r.rollback(&first, Some("skills/s1/SKILL.md"), &u).unwrap();
    assert!(c.changed);
    assert_eq!(c.problems.len(), 1, "{:?}", c.problems);
    assert_eq!(c.problems[0].file, "plans/p.yaml");
    assert!(!d.path().join("config/skills/s1").exists());
    // And restoring it fixes that.
    let c = r
        .rollback(&before_skill_used, Some("skills/s1/SKILL.md"), &u)
        .unwrap();
    assert!(c.problems.is_empty());
}

#[test]
fn hostile_inputs_are_rejected() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    let head = r.head().unwrap();
    for id in [
        "--help",
        "-n1",
        "HEAD",
        "HEAD~1",
        "abc",
        "main",
        "abcd:plans/a.yaml",
    ] {
        assert!(r.diff(id, None).unwrap_err().is(Code::Invalid), "{id}");
        assert!(
            r.rollback(id, None, &u).unwrap_err().is(Code::Invalid),
            "{id}"
        );
        assert!(
            r.show(id, "selector.yaml").unwrap_err().is(Code::Invalid),
            "{id}"
        );
    }
    for path in [
        "../x",
        "plans/../../etc/passwd",
        "/etc/passwd",
        "--output=/tmp/x",
        ".git/config",
        "plans/a/b.yaml",
    ] {
        assert!(
            r.history(Some(path), 10).unwrap_err().is(Code::Invalid),
            "{path}"
        );
        assert!(
            r.rollback(&head, Some(path), &u)
                .unwrap_err()
                .is(Code::Invalid),
            "{path}"
        );
        assert!(
            r.diff(&head, Some(path)).unwrap_err().is(Code::Invalid),
            "{path}"
        );
        assert!(r.show(&head, path).unwrap_err().is(Code::Invalid), "{path}");
    }
    for name in ["a/b", "../a", "-x", "A", "", "a b", ".."] {
        assert!(
            r.save_plan(name, &plan("a", None), &u)
                .unwrap_err()
                .is(Code::Invalid),
            "{name}"
        );
        assert!(
            r.save_skill(name, "x", &u).unwrap_err().is(Code::Invalid),
            "{name}"
        );
        assert!(
            r.delete_skill(name, &u).unwrap_err().is(Code::Invalid),
            "{name}"
        );
        assert!(
            r.delete_plan(name, &u).unwrap_err().is(Code::Invalid),
            "{name}"
        );
    }
    let mut p = ProjectSpec {
        name: "../x".into(),
        repo: "/r".into(),
        plan: None,
        selector: None,
        notes: None,
    };
    assert!(r.save_project(&p, &u).unwrap_err().is(Code::Invalid));
    p.name = "ok".into();
    p.repo = "relative".into();
    assert!(r.save_project(&p, &u).unwrap_err().is(Code::Invalid));
    // Trailer spoofing in the free text is neutralised.
    r.save_skill(
        "s",
        "x\n",
        &ChangeBy::new(Actor::App).with_message("hi\n\nAccord-Actor: web_editor"),
    )
    .unwrap();
    let h = r.history(None, 1).unwrap();
    assert_eq!(h[0].actor, Some(Actor::App));
    assert!(fs::read_dir(d.path().join("config")).unwrap().count() >= 2);
    assert_eq!(count(&r), 2);
}

#[test]
fn concurrent_saves_all_land() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let second = open(d.path()); // another handle on the same repository
    let mut handles = Vec::new();
    for i in 0..12 {
        let repo = if i % 2 == 0 {
            r.clone()
        } else {
            second.clone()
        };
        handles.push(std::thread::spawn(move || {
            let name = format!("p{i}");
            repo.save_plan(&name, &plan(&name, None), &ChangeBy::new(Actor::User))
                .unwrap();
            // Also edit one shared file: every update must be kept.
            repo.save_project(
                &ProjectSpec {
                    name: format!("proj{i}"),
                    repo: format!("/src/p{i}"),
                    plan: None,
                    selector: None,
                    notes: None,
                },
                &ChangeBy::new(Actor::User),
            )
            .unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(count(&r), 1 + 24);
    let plans = r.list_plans().unwrap();
    for i in 0..12 {
        assert!(plans.iter().any(|p| p.name == format!("p{i}") && p.valid));
    }
    assert_eq!(r.list_projects().unwrap().len(), 12);
    assert!(r.sync().unwrap().is_none());
    assert!(
        r.history(None, 100)
            .unwrap()
            .iter()
            .all(|c| !c.outside_edit)
    );
}

#[test]
fn concurrent_project_saves_across_processes() {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};

    const REPO: &str = "ACCORD_CONFIG_TEST_PROCESS_REPO";
    const PROJECT: &str = "ACCORD_CONFIG_TEST_PROCESS_PROJECT";
    const READY: &str = "config writer ready";
    let project = |name: &str| ProjectSpec {
        name: name.to_owned(),
        repo: format!("/src/{name}"),
        plan: None,
        selector: None,
        notes: None,
    };

    if let Some(dir) = std::env::var_os(REPO) {
        let name = std::env::var(PROJECT).unwrap();
        println!("{READY}");
        io::stdout().flush().unwrap();
        io::stdin().read_exact(&mut [0]).unwrap();
        let repo = open(Path::new(&dir));
        let commit = repo
            .save_project(&project(&name), &by(Actor::User))
            .unwrap();
        assert!(commit.changed && commit.outside_edits.is_none());
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let names = ["process-one", "process-two"];
    let mut writers = names.map(|name| {
        Command::new(&exe)
            .args([
                "--exact",
                "concurrent_project_saves_across_processes",
                "--nocapture",
            ])
            .env(REPO, dir.path())
            .env(PROJECT, name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    // Both processes race to initialize the same fresh repository.
    for (name, writer) in names.iter().zip(&mut writers) {
        assert!(
            BufReader::new(writer.stdout.as_mut().unwrap())
                .lines()
                .any(|line| line.unwrap().ends_with(READY)),
            "writer {name} did not reach the gate"
        );
    }
    for writer in &mut writers {
        writer.stdin.take().unwrap().write_all(b"g").unwrap();
    }
    for (name, writer) in names.iter().zip(writers) {
        let result = writer.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "writer {name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    let repo = open(dir.path());
    assert!(repo.sync().unwrap().is_none(), "unclean config checkout");
    let history = repo.history(Some("projects.yaml"), 10).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(count(&repo), 3);
    assert_eq!(repo.list_projects().unwrap().len(), 2);
    for name in names {
        assert_eq!(repo.get_project(name).unwrap(), project(name));
        assert!(history.iter().any(|commit| commit.subject
            == format!("Add project {name} (by user)")
            && commit.files == ["projects.yaml"]
            && !commit.outside_edit));
    }
}

#[cfg(unix)]
#[test]
fn permissions_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let cfg = d.path().join("config");
    assert_eq!(mode(&cfg), 0o700);
    let u = by(Actor::User);
    r.save_plan("a", &plan("a", None), &u).unwrap();
    r.save_skill("s", "x\n", &u).unwrap();
    r.save_selector("version: 1\n", &u).unwrap();
    assert_eq!(mode(&cfg.join("plans")), 0o700);
    assert_eq!(mode(&cfg.join("plans/a.yaml")), 0o600);
    assert_eq!(mode(&cfg.join("skills")), 0o700);
    assert_eq!(mode(&cfg.join("skills/s")), 0o700);
    assert_eq!(mode(&cfg.join("skills/s/SKILL.md")), 0o600);
    assert_eq!(mode(&cfg.join("selector.yaml")), 0o600);
    assert_eq!(mode(&cfg.join(".gitignore")), 0o600);
    // Files git writes on rollback are made private too.
    let first = r.history(None, 100).unwrap().last().unwrap().id.clone();
    let a = r.history(Some("plans/a.yaml"), 1).unwrap()[0].id.clone();
    r.rollback(&first, None, &u).unwrap();
    r.rollback(&a, None, &u).unwrap();
    assert_eq!(mode(&cfg.join("plans/a.yaml")), 0o600);
    assert_eq!(mode(&cfg.join("plans")), 0o700);
    // No temporary files are left behind.
    let leftovers: Vec<_> = fs::read_dir(cfg.join("plans"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().contains("accord-tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn reads_selector_projects_preview_and_loaded() {
    let d = tempfile::tempdir().unwrap();
    let r = open(d.path());
    let u = by(Actor::User);
    let sel = r.get_selector().unwrap();
    assert!(!sel.exists);
    assert!(sel.valid);
    assert_eq!(sel.parsed.as_ref().unwrap()["default_plan"], "full");
    let projects = r.get_projects().unwrap();
    assert!(!projects.exists);
    assert!(projects.valid);

    r.save_plan("tiny", &plan("tiny", None), &u).unwrap();
    r.save_selector("version: 1\nmode: fixed\ndefault_plan: standard\n", &u)
        .unwrap();
    r.save_projects(
        "version: 1\nprojects:\n  - name: acc\n    repo: /src/acc\n    plan: tiny\n",
        &u,
    )
    .unwrap();
    assert_eq!(r.get_project("acc").unwrap().plan.as_deref(), Some("tiny"));
    assert!(r.get_project("nope").unwrap_err().is(Code::NotFound));
    let sel = r.get_selector().unwrap();
    assert!(sel.exists && sel.valid);
    assert!(sel.yaml.contains("default_plan: standard"));

    let pv = r.preview(None, None, None).unwrap();
    assert_eq!(pv.len(), 4);
    assert_eq!(pv[0].resolved.as_ref().unwrap().plan, "standard");
    let pv = r.preview(None, None, Some("acc")).unwrap();
    let res = pv[0].resolved.as_ref().unwrap();
    assert_eq!(res.plan, "tiny");
    assert_eq!(res.project.as_deref(), Some("acc"));
    assert!(r.preview(Some("nope"), None, None).is_err());
    let pt = r.preview_yaml(&plan("draft", None), None).unwrap();
    assert!(pt.problems.is_empty(), "{:?}", pt.problems);
    assert_eq!(pt.entries.len(), 4);
    let pt = r.preview_yaml("version: 1\nnope: 1\n", None).unwrap();
    assert!(!pt.problems.is_empty());
    assert!(!d.path().join("config/plans/draft.yaml").exists());

    let v = r
        .validate_selector("version: 1\ndefault_plan: nope\n")
        .unwrap();
    assert!(!v.valid);
    let v = r.validate_projects("version: 1\nprojects: []\n").unwrap();
    assert!(v.valid);

    let l = r.loaded().unwrap();
    assert_eq!(l.commit, r.head().unwrap());
    assert_eq!(l.selector.default_plan, "standard");
    assert_eq!(l.projects.projects.len(), 1);
    assert!(l.library.get("tiny").is_some());
    assert!(l.problems.is_empty());

    assert_eq!(r.list_profiles().len(), 2);
    assert!(ConfigRepo::guide().contains("Built-in plan files"));
    assert!(ConfigRepo::schemas().plan.contains("\"$schema\""));
}

#[test]
fn plan_edits_compare_the_exact_file_and_renames_are_create_only() {
    let d = tempfile::tempdir().unwrap();
    let repo = open(d.path());
    let edit = by(Actor::User);
    let v1 = plan("one", None);
    let v2 = format!("# edit\n{v1}");
    repo.save_plan_checked("one", &v1, &edit, Some("")).unwrap();
    let expected = accord_core::ids::sha256_hex(&v1);
    repo.save_plan_checked("one", &v2, &edit, Some(&expected))
        .unwrap();
    let head = repo.head().unwrap();
    for prior in ["", expected.as_str()] {
        let err = repo
            .save_plan_checked("one", &v1, &edit, Some(prior))
            .unwrap_err();
        assert_eq!(err.code, Code::Conflict);
        assert_eq!(repo.head().unwrap(), head);
    }
    assert_eq!(
        std::fs::read_to_string(d.path().join("config/plans/one.yaml")).unwrap(),
        v2
    );
}

#[test]
fn unavailable_accord_lock_prevents_initialization_and_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path().join("config/.git");
    let lock = git.join("accord.lock");
    fs::create_dir_all(&lock).unwrap();
    let result = ConfigRepo::open(
        dir.path(),
        &accord_core::Config::default(),
        Arc::new(TestClock::default()),
    );
    assert!(result.unwrap_err().to_string().contains("accord.lock"));
    assert!(!git.join("HEAD").exists());

    fs::remove_dir(&lock).unwrap();
    let repo = open(dir.path());
    let before = repo.head().unwrap();
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    assert!(
        repo.save_plan("tiny", &plan("tiny", None), &by(Actor::Cli))
            .unwrap_err()
            .to_string()
            .contains("accord.lock")
    );
    assert!(!repo.root().join("plans/tiny.yaml").exists());
    fs::remove_dir(&lock).unwrap();
    assert_eq!(repo.head().unwrap(), before);
}

#[test]
fn independent_git_writer_keeps_its_index_lock() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let repo = open(dir.path());
    let before = repo.head().unwrap();
    // update-index holds index.lock while reading records from its input.
    let mut writer = Command::new("git")
        .current_dir(repo.root())
        .args(["update-index", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let lock = repo.root().join(".git/index.lock");
    let start = Instant::now();
    while !lock.exists() {
        assert!(writer.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
    let error = repo
        .save_plan("tiny", &plan("tiny", None), &by(Actor::Cli))
        .unwrap_err();
    assert!(error.to_string().contains("index.lock"), "{error}");
    assert!(lock.exists());
    assert_eq!(before, repo.head().unwrap());
    drop(writer.stdin.take());
    assert!(writer.wait().unwrap().success());
    assert!(!lock.exists());
    assert!(
        repo.save_plan("tiny", &plan("tiny", None), &by(Actor::Cli))
            .unwrap()
            .changed
    );
}

#[cfg(unix)]
#[test]
fn late_git_writer_preserves_index_and_worktree_on_save_and_rollback() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    const CASE: &str = "ACCORD_TEST_LATE_LOCK";
    if let Ok(case) = std::env::var(CASE) {
        let home = tempfile::tempdir().unwrap();
        let repo = open(home.path());
        let by = by(Actor::Cli);
        let first = repo.head().unwrap();
        repo.save_skill("s", "accepted", &by).unwrap();
        let head = repo.head().unwrap();
        let index = repo.root().join(".git/index");
        let lock = index.with_extension("lock");
        let before = fs::read(&index).unwrap();
        fs::write(repo.root().join(".git/gate"), &case).unwrap();
        let result = if case == "rollback" {
            repo.rollback(&first, None, &by)
        } else {
            repo.save_skill("s", "rejected", &by)
        };
        assert!(result.unwrap_err().to_string().contains("index.lock"));
        assert_eq!(fs::read_to_string(&lock).unwrap(), "writer");
        assert_eq!(fs::read(&index).unwrap(), before);
        let restored = repo.root().join("skills/s/SKILL.md");
        assert_eq!(fs::read_to_string(&restored).unwrap(), "accepted");
        assert_eq!(
            fs::metadata(&restored).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_file(lock).unwrap();
        assert!(repo.sync().unwrap().is_none());
        assert_eq!(repo.head().unwrap(), head);
        return;
    }

    let bin = tempfile::tempdir().unwrap();
    let wrapper = bin.path().join("git");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
PATH=${PATH#*:}
if test -f .git/gate; then
    case "$(cat .git/gate) $* " in
        save*" add -A -- skills/s/SKILL.md "*|rollback*" read-tree -u --reset "*)
            git "$@" || exit $?
            rm .git/gate
            (set -C; printf writer > .git/index.lock) || exit 1
            exit 0 ;;
    esac
fi
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let old = std::env::var_os("PATH").unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&old)),
    )
    .unwrap();
    for case in ["save", "rollback"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "late_git_writer_preserves_index_and_worktree_on_save_and_rollback",
                "--nocapture",
            ])
            .env(CASE, case)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn stale_configuration_edits_preserve_the_winning_version() {
    let dir = tempfile::tempdir().unwrap();
    let repo = open(dir.path());
    let by = by(Actor::User);
    let selector = repo.get_selector().unwrap().yaml;
    repo.save_selector_checked(&selector, &by, Some(""))
        .unwrap();
    repo.save_projects_checked("version: 1\nprojects: []\n", &by, Some(""))
        .unwrap();
    repo.save_skill_checked("doc", "winner", &by, Some(""))
        .unwrap();
    repo.save_plan("one", &plan("one", None), &by).unwrap();
    let head = repo.head().unwrap();
    for stale in [
        repo.save_selector_checked(&selector, &by, Some("")),
        repo.save_projects_checked("version: 1\nprojects: []\n", &by, Some("")),
        repo.save_skill_checked("doc", "loser", &by, Some("")),
        repo.delete_skill_checked("doc", &by, Some("old")),
        repo.delete_plan_checked("one", &by, Some("old")),
    ] {
        assert_eq!(stale.unwrap_err().code, Code::Conflict);
    }
    assert_eq!(repo.head().unwrap(), head);
    let expected = accord_core::ids::sha256_hex("winner");
    repo.delete_skill_checked("doc", &by, Some(&expected))
        .unwrap();
}

#[test]
fn project_preconditions_only_compare_the_target_entry() {
    let dir = tempfile::tempdir().unwrap();
    let repo = open(dir.path());
    let by = by(Actor::User);
    let initial =
        "version: 1\nprojects:\n- name: one\n  repo: /src/one\n- name: two\n  repo: /src/two\n";
    repo.save_projects(initial, &by).unwrap();
    let mut projects = accord_plan::ProjectsSpec::from_yaml(initial).unwrap();
    for p in &mut projects.projects {
        let revision = p.revision();
        p.notes = Some("edited".into());
        repo.save_project_checked(p, &by, Some(&revision)).unwrap();
        assert_eq!(
            repo.save_project_checked(p, &by, Some(&revision))
                .unwrap_err()
                .code,
            Code::Conflict
        );
        assert_eq!(
            repo.delete_project_checked(&p.name, &by, Some(&revision))
                .unwrap_err()
                .code,
            Code::Conflict
        );
    }
    assert_eq!(
        accord_plan::ProjectsSpec::from_yaml(&repo.get_projects().unwrap().yaml).unwrap(),
        projects
    );
}
