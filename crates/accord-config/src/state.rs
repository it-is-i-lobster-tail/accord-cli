//! An in-memory snapshot of the work tree and its validation.
//!
//! Every write is checked by applying it to a copy of the [`State`] and
//! evaluating both: the target file must be valid, and no other file that
//! was valid may become invalid.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use accord_plan::{
    PlanEntry, PlanLibrary, PlanOrigin, Problem, ProjectsSpec, SelectorSpec, ValidationContext,
    builtin, files,
};
use serde::Serialize;

use crate::layout::ConfigFile;

/// Validation problems of one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileProblems {
    /// The repository-relative path.
    pub file: String,
    /// Every problem; never empty.
    pub problems: Vec<Problem>,
}

/// The configuration files as they are on disk (or would be after a
/// change).
#[derive(Debug, Clone)]
pub(crate) struct State {
    pub roots: Vec<(&'static str, PathBuf)>,
    installed: std::cell::OnceCell<crate::installed::Catalog>,
    pub root: PathBuf,
    /// `plans/<stem>.yaml` → text (every `*.yaml`, valid name or not).
    pub plans: BTreeMap<String, String>,
    pub selector: Option<String>,
    pub projects: Option<String>,
    /// `skills/<name>/SKILL.md` → text (valid names only).
    pub skills: BTreeMap<String, String>,
}

fn read_text(path: &Path) -> io::Result<Option<String>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_dir_sorted(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    let mut out = match fs::read_dir(dir) {
        Ok(rd) => rd.collect::<io::Result<Vec<_>>>()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    out.sort_by_key(fs::DirEntry::file_name);
    Ok(out)
}

impl State {
    pub fn read(root: &Path) -> io::Result<State> {
        let mut plans = BTreeMap::new();
        for ent in read_dir_sorted(&files::plans_dir(root))? {
            let p = ent.path();
            if ent.file_type()?.is_file()
                && p.extension().and_then(|e| e.to_str()) == Some(files::PLAN_EXTENSION)
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && let Some(text) = read_text(&p)?
            {
                plans.insert(stem.to_owned(), text);
            }
        }
        let mut skills = BTreeMap::new();
        for ent in read_dir_sorted(&files::skills_dir(root))? {
            let name = ent.file_name().to_string_lossy().into_owned();
            if ent.file_type()?.is_dir()
                && files::is_valid_name(&name)
                && let Some(text) = read_text(&ent.path().join(files::SKILL_FILE))?
            {
                skills.insert(name, text);
            }
        }
        Ok(State {
            roots: Vec::new(),
            installed: Default::default(),
            root: root.to_path_buf(),
            plans,
            selector: read_text(&files::selector_path(root))?,
            projects: read_text(&files::projects_path(root))?,
            skills,
        })
    }

    pub fn plan_rel(stem: &str) -> String {
        format!("{}/{stem}.{}", files::PLANS_DIR, files::PLAN_EXTENSION)
    }

    /// The text of a layout file in this state.
    pub fn get(&self, f: &ConfigFile) -> Option<&String> {
        match f {
            ConfigFile::Plan(n) => self.plans.get(n),
            ConfigFile::Selector => self.selector.as_ref(),
            ConfigFile::Projects => self.projects.as_ref(),
            ConfigFile::Skill(n) => self.skills.get(n),
        }
    }

    /// Sets (`Some`) or removes (`None`) a layout file in this state.
    pub fn set(&mut self, f: &ConfigFile, text: Option<String>) {
        fn put<K: Ord>(m: &mut BTreeMap<K, String>, k: K, v: Option<String>) {
            match v {
                Some(v) => {
                    m.insert(k, v);
                }
                None => {
                    m.remove(&k);
                }
            }
        }
        match f {
            ConfigFile::Plan(n) => put(&mut self.plans, n.clone(), text),
            ConfigFile::Selector => self.selector = text,
            ConfigFile::Projects => self.projects = text,
            ConfigFile::Skill(n) => put(&mut self.skills, n.clone(), text),
        }
    }

    pub fn installed(&self) -> &crate::installed::Catalog {
        self.installed.get_or_init(|| {
            let mut catalog = crate::installed::discover(&self.roots);
            catalog.retain(|name, _| !self.skills.contains_key(name));
            catalog
        })
    }

    pub fn evaluate(&self, config: &accord_core::Config) -> Evaluated {
        let ctx = Ctx {
            config,
            state: self,
        };
        let mut library = PlanLibrary::builtin(&ctx);
        let mut problems = BTreeMap::new();
        for (stem, text) in &self.plans {
            let entry = PlanEntry::from_yaml(
                stem,
                PlanOrigin::User {
                    path: files::plans_dir(&self.root)
                        .join(format!("{stem}.{}", files::PLAN_EXTENSION)),
                    overrides_builtin: builtin::builtin_yaml(stem).is_some(),
                },
                text.clone(),
                &ctx,
            );
            problems.insert(State::plan_rel(stem), entry.problems.clone());
            library.insert(entry);
        }
        let (selector_parsed, selector_problems) = match &self.selector {
            None => (None, Vec::new()),
            Some(text) => {
                let v = accord_plan::validate_selector_yaml(text, &library, &ctx);
                (v.value, v.problems)
            }
        };
        if self.selector.is_some() {
            problems.insert(files::SELECTOR_FILE.to_owned(), selector_problems);
        }
        let selector = selector_parsed.clone().unwrap_or_default();
        let projects_parsed = match &self.projects {
            None => None,
            Some(text) => {
                let v = accord_plan::validate_projects_yaml(text, &library, &selector, &ctx);
                problems.insert(files::PROJECTS_FILE.to_owned(), v.problems);
                v.value
            }
        };
        for (name, text) in &self.skills {
            let rel = ConfigFile::Skill(name.clone()).rel_path();
            problems.insert(rel, skill_problems(text));
        }
        Evaluated {
            projects: projects_parsed.clone().unwrap_or_default(),
            library,
            selector,
            selector_parsed,
            projects_parsed,
            problems,
        }
    }
}

/// Problems of a skill's text.
pub(crate) fn skill_problems(text: &str) -> Vec<Problem> {
    let mut out = Vec::new();
    if text.trim().is_empty() {
        out.push(Problem::new("", "SKILL.md is empty"));
    }
    if text.len() > crate::MAX_SKILL_BYTES {
        out.push(Problem::new(
            "",
            format!(
                "SKILL.md is {} bytes; at most {} are allowed",
                text.len(),
                crate::MAX_SKILL_BYTES
            ),
        ));
    }
    out
}

/// Profiles from the service configuration, skills from a [`State`].
struct Ctx<'a> {
    config: &'a accord_core::Config,
    state: &'a State,
}

impl ValidationContext for Ctx<'_> {
    fn profile_exists(&self, name: &str) -> Option<String> {
        self.config.profiles.get(name).map(|p| p.provider.clone())
    }
    fn skill_exists(&self, name: &str) -> bool {
        self.state.skills.contains_key(name) || self.state.installed().contains_key(name)
    }
}

/// The library, selector and projects of a [`State`], with every file's
/// problems.
#[derive(Debug, Clone)]
pub(crate) struct Evaluated {
    pub library: PlanLibrary,
    /// The parsed selector, or the default when absent or unparseable.
    pub selector: SelectorSpec,
    pub selector_parsed: Option<SelectorSpec>,
    /// The parsed projects, or none when absent or unparseable.
    pub projects: ProjectsSpec,
    pub projects_parsed: Option<ProjectsSpec>,
    /// Every existing layout file → its problems (possibly empty).
    pub problems: BTreeMap<String, Vec<Problem>>,
}

impl Evaluated {
    pub fn problems_of(&self, rel: &str) -> Vec<Problem> {
        self.problems.get(rel).cloned().unwrap_or_default()
    }

    /// Every file with problems.
    pub fn all_problems(&self) -> Vec<FileProblems> {
        self.problems
            .iter()
            .filter(|(_, p)| !p.is_empty())
            .map(|(f, p)| FileProblems {
                file: f.clone(),
                problems: p.clone(),
            })
            .collect()
    }

    /// Problems of the files in `changed` and of the files whose validity
    /// depends on them (plans on skills; selector and projects on plans;
    /// projects on the selector). A changed file outside the layout is
    /// reported as ignored.
    pub fn affected(&self, changed: &[String], state: &State) -> Vec<FileProblems> {
        let mut report: BTreeSet<String> = BTreeSet::new();
        let mut out = Vec::new();
        for rel in changed {
            if self.problems.contains_key(rel) {
                report.insert(rel.clone());
                match ConfigFile::from_rel(rel) {
                    Some(ConfigFile::Skill(_)) => {
                        report.extend(state.plans.keys().map(|s| State::plan_rel(s)));
                    }
                    Some(ConfigFile::Plan(_)) => {
                        report.insert(files::SELECTOR_FILE.to_owned());
                        report.insert(files::PROJECTS_FILE.to_owned());
                    }
                    Some(ConfigFile::Selector) => {
                        report.insert(files::PROJECTS_FILE.to_owned());
                    }
                    _ => {}
                }
            } else {
                match ConfigFile::from_rel(rel) {
                    // Deleted layout files: their dependents may break.
                    Some(ConfigFile::Skill(_)) => {
                        report.extend(state.plans.keys().map(|s| State::plan_rel(s)));
                    }
                    Some(ConfigFile::Plan(_)) => {
                        report.insert(files::SELECTOR_FILE.to_owned());
                        report.insert(files::PROJECTS_FILE.to_owned());
                    }
                    Some(ConfigFile::Selector) => {
                        report.insert(files::PROJECTS_FILE.to_owned());
                    }
                    Some(ConfigFile::Projects) => {}
                    None => {
                        let is_plan_dir_yaml = rel.starts_with("plans/")
                            && rel.ends_with(".yaml")
                            && !rel["plans/".len()..].contains('/');
                        if is_plan_dir_yaml {
                            // A plan file with an invalid name: listed by
                            // the library with its problems.
                            report.insert(rel.clone());
                        } else if rel != crate::GITIGNORE && state.root.join(rel).exists() {
                            out.push(FileProblems {
                                file: rel.clone(),
                                problems: vec![Problem::new(
                                    "",
                                    "not part of the configuration layout (plans/<name>.yaml, \
                                     selector.yaml, projects.yaml, skills/<name>/SKILL.md); \
                                     ignored by Accord",
                                )],
                            });
                        }
                    }
                }
            }
        }
        for rel in report {
            if let Some(p) = self.problems.get(&rel)
                && !p.is_empty()
            {
                out.push(FileProblems {
                    file: rel,
                    problems: p.clone(),
                });
            }
        }
        out.sort_by(|a, b| a.file.cmp(&b.file));
        out
    }

    /// Files other than `targets` that are valid in `before` and invalid
    /// here.
    pub fn newly_broken(&self, before: &Evaluated, targets: &[String]) -> Vec<FileProblems> {
        self.problems
            .iter()
            .filter(|(f, p)| {
                !targets.contains(f)
                    && !p.is_empty()
                    && before.problems.get(*f).is_some_and(Vec::is_empty)
            })
            .map(|(f, p)| FileProblems {
                file: f.clone(),
                problems: p.clone(),
            })
            .collect()
    }

    /// The files that name plan `name`: the selector (`default_plan`,
    /// rules) and projects (`plan`, selector overrides).
    pub fn plan_referrers(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(s) = &self.selector_parsed
            && (s.default_plan == name || s.rules.values().any(|r| r.plan.as_deref() == Some(name)))
        {
            out.push(files::SELECTOR_FILE.to_owned());
        }
        if let Some(ps) = &self.projects_parsed {
            for p in &ps.projects {
                let by_override = p.selector.as_ref().is_some_and(|o| {
                    o.default_plan.as_deref() == Some(name)
                        || o.rules.values().any(|r| r.plan.as_deref() == Some(name))
                });
                if p.plan.as_deref() == Some(name) || by_override {
                    out.push(format!("{} (project {})", files::PROJECTS_FILE, p.name));
                }
            }
        }
        out
    }

    /// The valid user plans whose agents use skill `name`.
    pub fn skill_referrers(&self, name: &str) -> Vec<String> {
        self.library
            .entries()
            .filter(|e| !e.is_builtin() && e.is_valid())
            .filter(|e| {
                e.spec.as_ref().is_some_and(|s| {
                    s.agents
                        .values()
                        .any(|a| a.skills.iter().any(|k| k == name))
                })
            })
            .map(|e| State::plan_rel(&e.name))
            .collect()
    }
}
