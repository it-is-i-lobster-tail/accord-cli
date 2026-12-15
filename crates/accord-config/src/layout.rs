//! Repository-relative paths of the known layout (docs/PLANS.md, "Files").

use std::fmt;
use std::str::FromStr;

use accord_plan::files;
use serde::{Serialize, Serializer};

/// One file of the configuration layout, as a caller names it
/// (`plans/<name>.yaml`, `selector.yaml`, `projects.yaml`,
/// `skills/<name>/SKILL.md`).
///
/// Parsing is the only way a caller-supplied path reaches git: it accepts
/// exactly these shapes with valid names, so a parsed file can never be
/// absolute, contain `..`, or start with `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigFile {
    /// `plans/<name>.yaml`.
    Plan(String),
    /// `selector.yaml`.
    Selector,
    /// `projects.yaml`.
    Projects,
    /// `skills/<name>/SKILL.md`.
    Skill(String),
}

impl ConfigFile {
    /// Parses a repository-relative path; `None` when it is not part of the
    /// layout.
    pub fn from_rel(path: &str) -> Option<ConfigFile> {
        let parts: Vec<&str> = path.split('/').collect();
        match parts.as_slice() {
            [f] if *f == files::SELECTOR_FILE => Some(ConfigFile::Selector),
            [f] if *f == files::PROJECTS_FILE => Some(ConfigFile::Projects),
            [d, f] if *d == files::PLANS_DIR => {
                let name = f.strip_suffix(&format!(".{}", files::PLAN_EXTENSION))?;
                files::is_valid_name(name).then(|| ConfigFile::Plan(name.to_owned()))
            }
            [d, n, f] if *d == files::SKILLS_DIR && *f == files::SKILL_FILE => {
                files::is_valid_name(n).then(|| ConfigFile::Skill((*n).to_owned()))
            }
            _ => None,
        }
    }

    /// The repository-relative path.
    pub fn rel_path(&self) -> String {
        match self {
            ConfigFile::Plan(n) => format!("{}/{n}.{}", files::PLANS_DIR, files::PLAN_EXTENSION),
            ConfigFile::Selector => files::SELECTOR_FILE.to_owned(),
            ConfigFile::Projects => files::PROJECTS_FILE.to_owned(),
            ConfigFile::Skill(n) => format!("{}/{n}/{}", files::SKILLS_DIR, files::SKILL_FILE),
        }
    }
}

impl fmt::Display for ConfigFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.rel_path())
    }
}

impl Serialize for ConfigFile {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.rel_path())
    }
}

impl FromStr for ConfigFile {
    type Err = accord_core::Error;

    /// [`ConfigFile::from_rel`], with an `invalid` error naming the layout.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ConfigFile::from_rel(s).ok_or_else(|| {
            accord_core::Error::invalid(format!(
                "{s:?} is not a configuration file: expected plans/<name>.yaml, selector.yaml, \
                 projects.yaml or skills/<name>/SKILL.md (names {})",
                files::NAME_RULE
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        for (s, want) in [
            ("plans/full.yaml", ConfigFile::Plan("full".into())),
            ("selector.yaml", ConfigFile::Selector),
            ("projects.yaml", ConfigFile::Projects),
            (
                "skills/house-style/SKILL.md",
                ConfigFile::Skill("house-style".into()),
            ),
        ] {
            let f: ConfigFile = s.parse().unwrap();
            assert_eq!(f, want);
            assert_eq!(f.rel_path(), s);
        }
        for bad in [
            "../x",
            "plans/../selector.yaml",
            "/selector.yaml",
            "./selector.yaml",
            "plans/Full.yaml",
            "plans/a.yml",
            "plans/-x.yaml",
            "--help",
            "skills/a/other.md",
            "skills/a/b/SKILL.md",
            "plans//full.yaml",
            "",
            ".git/config",
        ] {
            assert!(bad.parse::<ConfigFile>().is_err(), "{bad}");
        }
    }
}
