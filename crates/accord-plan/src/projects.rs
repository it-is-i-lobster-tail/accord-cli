//! Per-project defaults (`projects.yaml`).

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use accord_core::json::null_default;
use serde::{Deserialize, Serialize};

use crate::error::{PlanError, Problem, Result};
use crate::files;
use crate::library::PlanLibrary;
use crate::selector::{SelectorOverride, SelectorSpec};
use crate::validate::ValidationContext;

/// The projects file format version this crate understands.
pub const PROJECTS_VERSION: u32 = 1;

/// `projects.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectsSpec {
    /// File format version; must be [`PROJECTS_VERSION`].
    pub version: u32,
    /// The projects.
    #[serde(default, deserialize_with = "null_default")]
    pub projects: Vec<ProjectSpec>,
}

impl Default for ProjectsSpec {
    /// No projects.
    fn default() -> Self {
        ProjectsSpec {
            version: PROJECTS_VERSION,
            projects: Vec::new(),
        }
    }
}

/// One project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSpec {
    /// Unique name.
    pub name: String,
    /// Absolute path of the repository, matched against the objective's.
    pub repo: String,
    /// Default plan; `None` lets the selector decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Selector fields overriding `selector.yaml` for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<SelectorOverride>,
    /// Free text for apps and the selector agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl ProjectSpec {
    /// Content revision for independently editing this project entry.
    pub fn revision(&self) -> String {
        accord_core::ids::sha256_hex(
            serde_json::to_vec(self).expect("ProjectSpec serializes as JSON"),
        )
    }

    /// The selector for this project: `base` with the project's override.
    pub fn selector(&self, base: &SelectorSpec) -> SelectorSpec {
        match &self.selector {
            Some(ov) => base.merged(ov),
            None => base.clone(),
        }
    }
}

/// Lexically normalises an absolute path: removes `.` components, resolves
/// `..` and drops trailing separators. Symbolic links are not resolved (no
/// file-system access). `None` for a relative path.
pub fn normalize_repo_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    Some(out)
}

impl ProjectsSpec {
    /// Parses `projects.yaml` (not validated; see [`ProjectsSpec::validate`]).
    pub fn from_yaml(text: &str) -> Result<ProjectsSpec> {
        crate::yaml::decode(text).map_err(|p| PlanError::invalid("projects", vec![p]))
    }

    /// Reads `<config>/projects.yaml`; no projects when it does not exist.
    pub fn load(config_dir: &Path) -> Result<ProjectsSpec> {
        let path = files::projects_path(config_dir);
        match files::read_optional(&path)? {
            None => Ok(ProjectsSpec::default()),
            Some(text) => crate::yaml::decode(&text)
                .map_err(|p| PlanError::invalid(path.display().to_string(), vec![p])),
        }
    }

    /// The project whose normalised `repo` equals the normalised `repo`.
    pub fn find(&self, repo: &Path) -> Option<&ProjectSpec> {
        let want = normalize_repo_path(repo)?;
        self.projects
            .iter()
            .find(|p| normalize_repo_path(Path::new(&p.repo)).as_ref() == Some(&want))
            .or_else(|| {
                // Git resolves e.g. macOS /var to /private/var. Prefer a lexical match.
                let real = want.canonicalize().ok()?;
                self.projects
                    .iter()
                    .find(|p| Path::new(&p.repo).canonicalize().as_ref().ok() == Some(&real))
            })
    }

    /// The project named `name`.
    pub fn get(&self, name: &str) -> Option<&ProjectSpec> {
        self.projects.iter().find(|p| p.name == name)
    }

    /// Every problem: version; names valid and unique; repos absolute and
    /// unique after normalisation; `plan` names a valid plan; the selector
    /// override's plans exist, its rules' skips are legal and its agent
    /// profile exists. Problems of `selector` itself are not repeated.
    pub fn validate(
        &self,
        library: &PlanLibrary,
        selector: &SelectorSpec,
        ctx: &dyn ValidationContext,
    ) -> Vec<Problem> {
        let mut out = Vec::new();
        if self.version != PROJECTS_VERSION {
            out.push(Problem::new(
                "version",
                format!(
                    "unknown version {} (supported: {PROJECTS_VERSION})",
                    self.version
                ),
            ));
        }
        let mut names: BTreeMap<&str, usize> = BTreeMap::new();
        let mut repos: BTreeMap<PathBuf, usize> = BTreeMap::new();
        for (i, p) in self.projects.iter().enumerate() {
            let base = format!("projects[{i}]");
            if !files::is_valid_name(&p.name) {
                out.push(Problem::new(
                    format!("{base}.name"),
                    format!("project name {:?} {}", p.name, files::NAME_RULE),
                ));
            }
            if let Some(first) = names.insert(&p.name, i) {
                out.push(Problem::new(
                    format!("{base}.name"),
                    format!("project name {:?} repeats projects[{first}]", p.name),
                ));
            }
            match normalize_repo_path(Path::new(&p.repo)) {
                None => out.push(Problem::new(
                    format!("{base}.repo"),
                    format!("repo {:?} must be an absolute path", p.repo),
                )),
                Some(n) => {
                    if let Some(first) = repos.insert(n, i) {
                        out.push(Problem::new(
                            format!("{base}.repo"),
                            format!("repo {:?} repeats projects[{first}]", p.repo),
                        ));
                    }
                }
            }
            if let Some(plan) = &p.plan
                && let Err(e) = library.lookup(plan)
            {
                out.push(Problem::new(format!("{base}.plan"), e.to_string()));
            }
            if let Some(ov) = &p.selector {
                let merged = selector.merged(ov);
                let touched = |path: &str| -> bool {
                    (ov.default_plan.is_some() && path.starts_with("default_plan"))
                        || (ov.agent.as_ref().is_some_and(|a| a.profile.is_some())
                            && path.starts_with("agent"))
                        || ov
                            .rules
                            .keys()
                            .any(|d| path.starts_with(&format!("rules.{d}")))
                        || (ov.default_plan.is_some() && path.starts_with("rules."))
                };
                for prob in merged.validate(library, ctx) {
                    if touched(&prob.path) {
                        out.push(prob.prefixed(&format!("{base}.selector")));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::tests::ctx;

    #[test]
    fn normalisation_and_find() {
        assert_eq!(
            normalize_repo_path(Path::new("/a/./b/../c/")),
            Some(PathBuf::from("/a/c"))
        );
        assert_eq!(normalize_repo_path(Path::new("a/b")), None);
        let p = ProjectsSpec::from_yaml(
            "version: 1\nprojects:\n  - {name: one, repo: /src/one/}\n  - {name: two, repo: /src/x/../two, plan: quick}\n",
        )
        .unwrap();
        assert_eq!(p.find(Path::new("/src/one")).unwrap().name, "one");
        assert_eq!(p.find(Path::new("/src/./two")).unwrap().name, "two");
        assert!(p.find(Path::new("/src/three")).is_none());
        assert!(p.find(Path::new("src/one")).is_none());
        assert_eq!(p.get("two").unwrap().plan.as_deref(), Some("quick"));
    }

    #[test]
    fn parse_errors() {
        let e = ProjectsSpec::from_yaml(
            "version: 1\nprojects:\n  - name: a\n    repo: /a\n    selector: {rules: {small: {plan: quick, x: 1}}}\n",
        )
        .unwrap_err();
        assert_eq!(e.problems()[0].path, "projects[0].selector.rules.small.x");
        let e = ProjectsSpec::from_yaml("version: 1\nprojects:\n  - {name: a}\n").unwrap_err();
        assert!(e.problems()[0].message.contains("repo"), "{e}");
    }

    #[test]
    fn validation() {
        let lib = PlanLibrary::builtin(&ctx());
        let sel = SelectorSpec::default();
        let p = ProjectsSpec::from_yaml(
            "version: 3
projects:
  - {name: a, repo: /r/a, plan: nope}
  - {name: a, repo: /r/a/, selector: {default_plan: gone}}
  - {name: Bad, repo: relative}
  - name: c
    repo: /r/c
    selector:
      agent: {profile: nobody}
      rules:
        trivial: {plan: missing}
        small: {plan: quick, skip: [implement]}
        large: {plan: full, skip: [research]}
",
        )
        .unwrap();
        let ps = p.validate(&lib, &sel, &ctx());
        let paths: Vec<&str> = ps.iter().map(|p| p.path.as_str()).collect();
        for want in [
            "version",
            "projects[0].plan",
            "projects[1].name",
            "projects[1].repo",
            "projects[1].selector.default_plan",
            "projects[2].name",
            "projects[2].repo",
            "projects[3].selector.agent.profile",
            "projects[3].selector.rules.trivial.plan",
            "projects[3].selector.rules.small.skip",
        ] {
            assert!(paths.contains(&want), "{want} missing in {ps:?}");
        }
        assert!(!paths.iter().any(|p| p.contains("rules.large")), "{ps:?}");
        assert_eq!(ProjectsSpec::default().validate(&lib, &sel, &ctx()), vec![]);
    }

    #[test]
    fn missing_file_is_empty() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            ProjectsSpec::load(d.path()).unwrap(),
            ProjectsSpec::default()
        );
    }
}
