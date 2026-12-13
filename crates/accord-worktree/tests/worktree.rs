//! Worktree management against real git repositories.

use std::path::{Path, PathBuf};
use std::process::Command;

use accord_worktree::{Error, Repo, commit_all, diff_stat, head_of, is_ancestor, is_dirty, merge};
use tempfile::TempDir;

/// Runs plain git (isolated from the user's global/system config) and
/// returns trimmed stdout; panics on failure.
fn try_run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@x",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("spawn git");
    if !out.status.success() {
        return Err(format!(
            "git {args:?}: {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run(dir: &Path, args: &[&str]) -> String {
    try_run(dir, args).unwrap_or_else(|e| panic!("{e}"))
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

struct Fixture {
    _tmp: TempDir,
    repo: Repo,
    base: String,
    wts: PathBuf,
}

/// A repo (in a path with spaces) with one commit on main.
fn new_repo() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("my projects");
    let main = base.join("main repo");
    std::fs::create_dir_all(&main).unwrap();
    run(&main, &["init", "-q", "-b", "main"]);
    write(&main.join("a.txt"), "line1\nline2\nline3\n");
    write(&main.join(".gitignore"), "build/\n");
    run(&main, &["add", "-A"]);
    run(&main, &["commit", "-q", "-m", "init"]);
    let repo = Repo::open(main.join(".")).unwrap();
    let head = run(&main, &["rev-parse", "HEAD"]);
    Fixture {
        _tmp: tmp,
        repo,
        base: head,
        wts: base.join("worktrees dir"),
    }
}

/// Everything that must not change in the user's checkout.
fn main_state(r: &Repo) -> String {
    let p = r.path();
    format!(
        "{}|{}|{}",
        run(p, &["rev-parse", "HEAD"]),
        run(p, &["symbolic-ref", "HEAD"]),
        run(p, &["status", "--porcelain", "--untracked-files=all"])
    )
}

#[test]
fn open() {
    let f = new_repo();
    let r = &f.repo;
    let sub = r.path().join("sub dir");
    std::fs::create_dir_all(&sub).unwrap();
    let r2 = Repo::open(&sub).unwrap();
    assert_eq!(r2.path(), r.path());

    let not_repo = tempfile::tempdir().unwrap();
    assert!(matches!(
        Repo::open(not_repo.path()),
        Err(Error::NotRepo(_))
    ));
    assert!(matches!(
        Repo::open(not_repo.path().join("missing")),
        Err(Error::NotRepo(_))
    ));

    assert_eq!(r.current_branch().unwrap().as_deref(), Some("main"));
    let h = r.head("main").unwrap();
    assert_eq!(h.len(), 40);
    assert!(matches!(
        r.head("no-such-ref"),
        Err(Error::UnknownCommit { .. })
    ));
    assert!(r.head("--help").is_err(), "option-like ref accepted");

    // Detached main checkout reports no branch.
    run(r.path(), &["checkout", "-q", "--detach"]);
    assert_eq!(r.current_branch().unwrap(), None);
}

#[test]
fn task_isolation_and_idempotence() {
    let f = new_repo();
    let (r, base, wts) = (&f.repo, f.base.as_str(), &f.wts);
    let before = main_state(r);
    let (d1, d2) = (wts.join("task one"), wts.join("task two"));
    let (b1, b2) = ("accord/obj_1/task_1", "accord/obj_1/task_2");
    r.ensure_task(&d1, b1, base).unwrap();
    r.ensure_task(&d2, b2, base).unwrap();
    write(&d1.join("one.txt"), "1");
    write(&d2.join("two.txt"), "2");
    let (c1, committed) = commit_all(&d1, "task 1 work", "Implementer", "impl@accord").unwrap();
    assert!(committed);
    assert!(!d2.join("one.txt").exists(), "task 2 sees task 1's file");
    assert!(
        !r.path().join("one.txt").exists(),
        "main checkout sees task file"
    );
    assert_eq!(main_state(r), before, "main checkout changed");
    assert_eq!(
        run(&d1, &["log", "-1", "--format=%an <%ae>|%cn"]),
        "Implementer <impl@accord>|Implementer"
    );
    assert_eq!(head_of(&d1).unwrap(), c1);

    // Idempotent: existing worktree left as-is (uncommitted + committed work kept).
    write(&d1.join("wip.txt"), "wip");
    r.ensure_task(&d1, b1, base).unwrap();
    assert_eq!(head_of(&d1).unwrap(), c1, "EnsureTask moved HEAD");
    assert_eq!(read(&d1.join("wip.txt")), "wip", "wip lost");
    // Wrong branch for an existing worktree is an error.
    assert!(
        r.ensure_task(&d1, b2, base).is_err(),
        "branch mismatch accepted"
    );

    // Worktree removed but branch kept: recreated on the existing branch.
    r.remove(&d1).unwrap();
    assert!(!d1.exists(), "dir still exists");
    r.remove(&d1).unwrap();
    r.ensure_task(&d1, b1, base).unwrap();
    assert_eq!(head_of(&d1).unwrap(), c1, "recreated worktree lost commits");

    // Directory deleted behind git's back: pruned and recreated.
    std::fs::remove_dir_all(&d2).unwrap();
    r.ensure_task(&d2, b2, base).unwrap();
    assert_eq!(head_of(&d2).unwrap(), base);

    // A non-empty foreign directory is refused.
    let foreign = wts.join("foreign");
    write(&foreign.join("x"), "x");
    assert!(
        r.ensure_task(&foreign, "accord/obj_1/task_3", base)
            .is_err(),
        "non-empty foreign dir accepted"
    );
    // The main checkout itself is refused, also via a symlink to it.
    assert!(r.ensure_detached(r.path(), base).is_err());
    let link = wts.join("link to main");
    std::os::unix::fs::symlink(r.path(), &link).unwrap();
    assert!(r.ensure_task(&link, "accord/obj_1/task_4", base).is_err());
    assert!(r.remove(r.path()).is_err());
    assert!(r.remove(&link).is_err());
    assert_eq!(main_state(r), before, "main checkout changed");
    assert_eq!(r.current_branch().unwrap().as_deref(), Some("main"));
}

#[test]
fn commit_all_clean() {
    let f = new_repo();
    let (r, base, wts) = (&f.repo, f.base.as_str(), &f.wts);
    let d = wts.join("t");
    r.ensure_task(&d, "accord/o/t", base).unwrap();
    let (h, committed) = commit_all(&d, "nothing", "A", "a@x").unwrap();
    assert!(!committed);
    assert_eq!(h, base);
    // Ignored files don't make it dirty and aren't committed.
    write(&d.join("build").join("out.bin"), "x");
    assert!(!is_dirty(&d).unwrap(), "ignored file counted as dirty");
    write(&d.join("a.txt"), "changed\n");
    std::fs::remove_file(d.join(".gitignore")).unwrap();
    write(&d.join(".gitignore"), "build/\n");
    assert!(is_dirty(&d).unwrap());
    let (h, committed) = commit_all(&d, "change", "A", "a@x").unwrap();
    assert!(committed);
    assert_ne!(h, base);
    assert!(!is_dirty(&d).unwrap(), "still dirty after commit");
    assert_eq!(
        run(&d, &["show", "--name-only", "--format=", "HEAD"]),
        "a.txt"
    );
    assert!(is_ancestor(r.path(), base, &h).unwrap());
    assert!(!is_ancestor(r.path(), &h, base).unwrap());
    let stat = diff_stat(r.path(), base, &h).unwrap();
    assert!(
        stat.contains("a.txt") && stat.contains("1 file changed"),
        "{stat}"
    );
    assert!(is_ancestor(r.path(), "--x", base).is_err());
    assert!(diff_stat(r.path(), base, "-p").is_err());
}

#[test]
fn commit_all_default_identity_and_message() {
    let f = new_repo();
    let d = f.wts.join("t");
    f.repo.ensure_task(&d, "accord/o/t", &f.base).unwrap();
    write(&d.join("n.txt"), "n");
    commit_all(&d, "  ", "", "").unwrap();
    assert_eq!(
        run(&d, &["log", "-1", "--format=%an <%ae>|%s"]),
        "Accord <accord@localhost>|accord: commit worktree changes"
    );
}

#[test]
fn hooks_are_disabled() {
    let f = new_repo();
    let d = f.wts.join("t");
    f.repo.ensure_task(&d, "accord/o/t", &f.base).unwrap();
    let hooks = f.repo.path().join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let marker = f._tmp.path().join("hook ran");
    let hook = hooks.join("pre-commit");
    write(
        &hook,
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    );
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    write(&d.join("n.txt"), "n");
    let (_, committed) = commit_all(&d, "x", "A", "a@x").unwrap();
    assert!(committed);
    assert!(!marker.exists(), "hook ran");
}

#[test]
fn detached() {
    let f = new_repo();
    let (r, base, wts) = (&f.repo, f.base.as_str(), &f.wts);
    let td = wts.join("task");
    r.ensure_task(&td, "accord/o/t", base).unwrap();
    write(&td.join("new.txt"), "n");
    let (c, _) = commit_all(&td, "x", "A", "a@x").unwrap();
    let rd = wts.join("review dir");
    r.ensure_detached(&rd, &c[..12]).unwrap();
    assert_eq!(head_of(&rd).unwrap(), c);
    assert_eq!(
        run(&rd, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "HEAD",
        "not detached"
    );
    // Same commit: left as-is.
    write(&rd.join("scratch"), "s");
    r.ensure_detached(&rd, &c).unwrap();
    assert!(
        rd.join("scratch").exists(),
        "same-commit detached worktree was recreated"
    );
    // Different commit: recreated cleanly.
    r.ensure_detached(&rd, base).unwrap();
    assert_eq!(head_of(&rd).unwrap(), base);
    assert!(
        !rd.join("scratch").exists(),
        "old content survived recreate"
    );
    assert!(!rd.join("new.txt").exists(), "wrong checkout");
    assert!(matches!(
        r.ensure_detached(wts.join("bad"), "deadbeef"),
        Err(Error::UnknownCommit { .. })
    ));
}

fn make_task(f: &Fixture, dir: &Path, branch: &str, file: &str, content: &str) -> String {
    f.repo.ensure_task(dir, branch, &f.base).unwrap();
    write(&dir.join(file), content);
    commit_all(dir, &format!("work on {file}"), "Impl", "impl@x")
        .unwrap()
        .0
}

#[test]
fn integration_merge() {
    let f = new_repo();
    let (r, base, wts) = (&f.repo, f.base.as_str(), &f.wts);
    let before = main_state(r);
    let c1 = make_task(&f, &wts.join("t1"), "accord/o/t1", "one.txt", "1");
    let c2 = make_task(&f, &wts.join("t2"), "accord/o/t2", "two.txt", "2");
    let id = wts.join("integration dir");
    r.ensure_integration(&id, "accord/o/integration", base)
        .unwrap();
    merge(&id, &[&c1, &c2], "Integrator", "int@x").unwrap();
    let head = head_of(&id).unwrap();
    for c in [&c1, &c2] {
        assert!(is_ancestor(r.path(), c, &head).unwrap(), "{c} not merged");
    }
    let parents = run(&id, &["log", "-1", "--format=%P"]);
    assert_eq!(
        parents.split_whitespace().count(),
        2,
        "not a merge commit (no-ff)"
    );
    assert_eq!(run(&id, &["log", "-1", "--format=%an"]), "Integrator");
    assert!(!is_dirty(&id).unwrap(), "dirty after merge");

    // Re-ensure resets the branch to base and cleans the tree (even ignored files).
    write(&id.join("junk.txt"), "j");
    write(&id.join("build").join("x"), "x");
    r.ensure_integration(&id, "accord/o/integration", base)
        .unwrap();
    assert_eq!(head_of(&id).unwrap(), base, "integration not reset");
    assert_eq!(
        r.head("accord/o/integration").unwrap(),
        base,
        "branch not reset"
    );
    for name in ["junk.txt", "build", "one.txt"] {
        assert!(!id.join(name).exists(), "{name} survived reset");
    }
    assert_eq!(main_state(r), before, "main checkout changed");
}

#[test]
fn merge_conflict() {
    let f = new_repo();
    let (r, base, wts) = (&f.repo, f.base.as_str(), &f.wts);
    let c1 = make_task(&f, &wts.join("t1"), "accord/o/t1", "a.txt", "task one\n");
    let c2 = make_task(&f, &wts.join("t2"), "accord/o/t2", "a.txt", "task two\n");
    let c3 = make_task(&f, &wts.join("t3"), "accord/o/t3", "three.txt", "3");
    let id = wts.join("int");
    r.ensure_integration(&id, "accord/o/int", base).unwrap();
    match merge(&id, &[&c1, &c2, &c3], "I", "i@x") {
        Err(Error::Conflict { commit, files }) => {
            assert_eq!(commit, c2);
            assert_eq!(files, vec!["a.txt".to_string()]);
        }
        other => panic!("want Conflict, got {other:?}"),
    }
    // Aborted: clean tree at the first merge, no MERGE_HEAD.
    assert!(!is_dirty(&id).unwrap(), "dirty after aborted merge");
    let head = head_of(&id).unwrap();
    assert!(
        is_ancestor(r.path(), &c1, &head).unwrap(),
        "first merge lost"
    );
    assert!(
        !is_ancestor(r.path(), &c2, &head).unwrap(),
        "conflicting commit merged"
    );
    assert!(
        try_run(&id, &["rev-parse", "--verify", "MERGE_HEAD"]).is_err(),
        "merge still in progress"
    );
    assert_eq!(read(&id.join("a.txt")), "task one\n");
    assert!(
        merge(&id, &["--bogus"], "I", "i@x").is_err(),
        "option-like commit accepted"
    );

    // An integration re-ensure after a conflict starts clean.
    r.ensure_integration(&id, "accord/o/int", base).unwrap();
    assert_eq!(head_of(&id).unwrap(), base);
}

#[test]
fn invalid_branch() {
    let f = new_repo();
    for b in ["", "-x", "bad..name", "has space"] {
        assert!(
            f.repo.ensure_task(f.wts.join("x"), b, &f.base).is_err(),
            "branch {b:?} accepted"
        );
        assert!(
            f.repo
                .ensure_integration(f.wts.join("x"), b, &f.base)
                .is_err()
        );
    }
}

#[test]
fn concurrent_ensure() {
    let f = new_repo();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..8u8)
            .map(|i| {
                let f = &f;
                s.spawn(move || {
                    let n = ((b'a' + i) as char).to_string();
                    f.repo
                        .ensure_task(f.wts.join(&n), &format!("accord/o/{n}"), &f.base)
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap().unwrap();
        }
    });
}
