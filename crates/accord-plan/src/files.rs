//! The configuration repository layout (`<data>/config/`) and name rules.
//!
//! These are pure path functions shared by the library, the tools and the
//! web editor. Every name that becomes part of a path is checked against
//! [`is_valid_name`], so no name can escape its directory.

use std::path::{Path, PathBuf};

use crate::error::{PlanError, Problem, Result};

/// The configuration repository, relative to the data directory.
pub const CONFIG_DIR: &str = "config";
/// User plans, relative to the configuration repository.
pub const PLANS_DIR: &str = "plans";
/// Skills, relative to the configuration repository.
pub const SKILLS_DIR: &str = "skills";
/// A skill's file inside its directory.
pub const SKILL_FILE: &str = "SKILL.md";
/// The selector file, relative to the configuration repository.
pub const SELECTOR_FILE: &str = "selector.yaml";
/// The projects file, relative to the configuration repository.
pub const PROJECTS_FILE: &str = "projects.yaml";
/// The extension of plan files.
pub const PLAN_EXTENSION: &str = "yaml";
/// The longest accepted name.
pub const MAX_NAME_LEN: usize = 64;

/// The rule [`is_valid_name`] enforces, phrased for messages.
pub const NAME_RULE: &str = "must match [a-z0-9][a-z0-9_-]* (at most 64 characters)";

/// Whether `name` is a valid plan, skill, project, agent or phase name:
/// `[a-z0-9][a-z0-9_-]*`, at most [`MAX_NAME_LEN`] bytes.
pub fn is_valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() <= MAX_NAME_LEN
        && b.first()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

/// `Ok` when `name` is valid, otherwise an invalid error naming `what`.
pub fn check_name(what: &str, name: &str) -> Result<()> {
    if is_valid_name(name) {
        Ok(())
    } else {
        Err(PlanError::invalid(
            format!("{what} name"),
            vec![Problem::new("name", format!("{name:?} {NAME_RULE}"))],
        ))
    }
}

/// `<data>/config`.
pub fn config_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(CONFIG_DIR)
}

/// `<config>/plans`.
pub fn plans_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(PLANS_DIR)
}

/// `<config>/plans/<name>.yaml`; rejects invalid names.
pub fn plan_path(config_dir: &Path, name: &str) -> Result<PathBuf> {
    check_name("plan", name)?;
    Ok(plans_dir(config_dir).join(format!("{name}.{PLAN_EXTENSION}")))
}

/// `<config>/skills`.
pub fn skills_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(SKILLS_DIR)
}

/// `<config>/skills/<name>`; rejects invalid names.
pub fn skill_dir(config_dir: &Path, name: &str) -> Result<PathBuf> {
    check_name("skill", name)?;
    Ok(skills_dir(config_dir).join(name))
}

/// `<config>/skills/<name>/SKILL.md`; rejects invalid names.
pub fn skill_path(config_dir: &Path, name: &str) -> Result<PathBuf> {
    Ok(skill_dir(config_dir, name)?.join(SKILL_FILE))
}

/// `<config>/selector.yaml`.
pub fn selector_path(config_dir: &Path) -> PathBuf {
    config_dir.join(SELECTOR_FILE)
}

/// `<config>/projects.yaml`.
pub fn projects_path(config_dir: &Path) -> PathBuf {
    config_dir.join(PROJECTS_FILE)
}

/// Reads a file, `None` when it does not exist.
pub(crate) fn read_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(PlanError::io(path, e)),
    }
}

/// Writes `contents` to `path` atomically (temporary file + rename),
/// creating parent directories.
pub(crate) fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| PlanError::io(dir, e))?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{file_name}.tmp"));
    std::fs::write(&tmp, contents).map_err(|e| PlanError::io(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| PlanError::io(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["full", "a", "0", "my-plan_2", &"x".repeat(64)] {
            assert!(is_valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            "-a",
            "_a",
            "A",
            "a/b",
            "..",
            ".",
            "a.b",
            "a b",
            "ä",
            &"x".repeat(65),
        ] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn paths() {
        let root = Path::new("/d/config");
        assert_eq!(
            plan_path(root, "full").unwrap(),
            Path::new("/d/config/plans/full.yaml")
        );
        assert_eq!(
            skill_path(root, "house-style").unwrap(),
            Path::new("/d/config/skills/house-style/SKILL.md")
        );
        assert!(plan_path(root, "../x").is_err());
        assert!(skill_path(root, "a/../../b").is_err());
        assert_eq!(selector_path(root), Path::new("/d/config/selector.yaml"));
        assert_eq!(projects_path(root), Path::new("/d/config/projects.yaml"));
        assert_eq!(config_dir(Path::new("/d")), root);
    }

    #[test]
    fn atomic_write_and_optional_read() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a/b.yaml");
        assert_eq!(read_optional(&p).unwrap(), None);
        write_atomic(&p, "x").unwrap();
        assert_eq!(read_optional(&p).unwrap().as_deref(), Some("x"));
    }
}
