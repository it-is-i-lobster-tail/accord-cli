//! The caller's git environment cannot redirect the configuration
//! repository. In its own test binary because it sets process environment.

use std::fs;
use std::process::Command;
use std::sync::Arc;

use accord_config::{Actor, ChangeBy, ConfigRepo};

#[test]
#[allow(unsafe_code)]
fn caller_git_env_is_ignored() {
    let other = tempfile::tempdir().unwrap();
    let st = Command::new("git")
        .args(["init", "-q"])
        .current_dir(other.path())
        .status()
        .unwrap();
    assert!(st.success());
    let other_git = other.path().join(".git");
    let hooks = tempfile::tempdir().unwrap();
    // SAFETY: this test binary has a single test; nothing else reads the
    // environment concurrently.
    unsafe {
        std::env::set_var("GIT_DIR", &other_git);
        std::env::set_var("GIT_WORK_TREE", other.path());
        std::env::set_var("GIT_INDEX_FILE", other.path().join("bogus-index"));
        std::env::set_var("GIT_AUTHOR_NAME", "Mallory");
        std::env::set_var("GIT_COMMITTER_NAME", "Mallory");
        std::env::set_var("GIT_CONFIG_PARAMETERS", "'core.hooksPath'='/nonexistent'");
        std::env::set_var("GIT_TEMPLATE_DIR", hooks.path());
    }
    let d = tempfile::tempdir().unwrap();
    let r = ConfigRepo::open(
        d.path(),
        &accord_core::Config::default(),
        Arc::new(accord_core::TestClock::default()),
    )
    .unwrap();
    r.save_skill("s", "x\n", &ChangeBy::new(Actor::Cli))
        .unwrap();
    assert!(d.path().join("config/.git/HEAD").is_file());
    let h = r.history(None, 10).unwrap();
    assert_eq!(h.len(), 2);
    assert!(h.iter().all(|c| c.author == "Accord <accord@localhost>"));
    // The other repository got nothing.
    assert!(!other_git.join("refs/heads/main").exists());
    assert!(!other_git.join("refs/heads/master").exists());
    assert!(!other.path().join("bogus-index").exists());
    assert!(!other.path().join("skills").exists());
    assert!(fs::read_dir(other.path()).unwrap().count() == 1);
}
