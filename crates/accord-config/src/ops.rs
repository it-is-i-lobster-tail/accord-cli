//! Validated writes: one commit each.

use accord_core::{Error, Result};
use accord_plan::{InitAction, Problem, ProjectSpec, ProjectsSpec, builtin, files};
use serde::Serialize;

use crate::layout::ConfigFile;
use crate::state::{Evaluated, FileProblems, State};
use crate::{ChangeBy, Committed, ConfigRepo, SyncReport, commit_message, fsutil};

/// One file handled by [`ConfigRepo::init_builtins`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitEntry {
    /// The repository-relative path.
    pub file: String,
    /// What happened to it.
    pub action: InitAction,
}

/// The outcome of [`ConfigRepo::init_builtins`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InitOutcome {
    /// Every built-in plan file and `selector.yaml`.
    pub files: Vec<InitEntry>,
    /// The commit.
    pub committed: Committed,
}

/// A planned change of the work tree.
enum Edit {
    /// Write a layout file.
    Write(ConfigFile, String),
    /// Remove a layout file (for a skill: its whole directory).
    Remove(ConfigFile),
}

impl Edit {
    fn pathspec(&self) -> String {
        match self {
            Edit::Remove(ConfigFile::Skill(n)) => format!("{}/{n}", files::SKILLS_DIR),
            Edit::Write(f, _) | Edit::Remove(f) => f.rel_path(),
        }
    }
}

fn check_revision(expected: Option<&str>, current: Option<&str>) -> Result<()> {
    if let Some(expected) = expected {
        let actual = current
            .map(accord_core::ids::sha256_hex)
            .unwrap_or_default();
        if actual != expected {
            return Err(Error::conflict(
                "Configuration changed. Reload and review the latest version before saving or deleting.",
            ));
        }
    }
    Ok(())
}

fn layout_problem(file: &str, p: &FileProblems) -> Vec<Problem> {
    p.problems
        .iter()
        .map(|q| {
            let at = if q.path.is_empty() {
                String::new()
            } else {
                format!(" {}", q.path)
            };
            Problem::new(
                "",
                format!(
                    "{}{at}: {} (would become invalid by this change to {file})",
                    p.file, q.message
                ),
            )
        })
        .collect()
}

fn check_size(text: &str, max: usize) -> Result<()> {
    if text.len() > max {
        return Err(crate::invalid_with_problems(
            "content",
            vec![Problem::new(
                "",
                format!("{} bytes; at most {max} are allowed", text.len()),
            )],
        ));
    }
    Ok(())
}

/// Refuses text holding a control character other than tab, newline and
/// carriage return (a NUL byte, an escape, ...): the one check for all
/// content entering the repository. `path` locates the text in `what`.
pub(crate) fn check_chars(what: &str, path: &str, text: &str) -> Result<()> {
    match text
        .char_indices()
        .find(|(_, c)| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        None => Ok(()),
        Some((i, c)) => Err(crate::invalid_with_problems(
            what,
            vec![Problem::new(
                path,
                format!(
                    "contains control character U+{:04X} at byte {i}; only tab, newline and carriage return are allowed",
                    u32::from(c)
                ),
            )],
        )),
    }
}

/// [`check_chars`] on every string in `v` (paths like `repo`, `a.b[0]`).
fn check_value_chars(what: &str, path: &str, v: &serde_json::Value) -> Result<()> {
    match v {
        serde_json::Value::String(s) => check_chars(what, path, s),
        serde_json::Value::Array(a) => a
            .iter()
            .enumerate()
            .try_for_each(|(i, x)| check_value_chars(what, &format!("{path}[{i}]"), x)),
        serde_json::Value::Object(m) => m.iter().try_for_each(|(k, x)| {
            check_chars(what, path, k)?;
            let p = if path.is_empty() {
                k.clone()
            } else {
                format!("{path}.{k}")
            };
            check_value_chars(what, &p, x)
        }),
        _ => Ok(()),
    }
}

impl ConfigRepo {
    /// Validates `edits` on a copy of the state and refuses them when the
    /// written files have problems or another valid file would break.
    fn check(
        &self,
        state: &State,
        before: &Evaluated,
        edits: &[Edit],
        what: &str,
    ) -> Result<Evaluated> {
        let mut after = state.clone();
        let mut targets = Vec::new();
        for e in edits {
            match e {
                Edit::Write(f, text) => {
                    check_chars(what, "", text)?;
                    after.set(f, Some(text.clone()));
                    targets.push(f.rel_path());
                }
                Edit::Remove(f) => after.set(f, None),
            }
        }
        let ev = after.evaluate(&self.config());
        let mut problems: Vec<Problem> = targets.iter().flat_map(|t| ev.problems_of(t)).collect();
        let target_names = targets.join(", ");
        for broken in ev.newly_broken(before, &targets) {
            problems.extend(layout_problem(
                if target_names.is_empty() {
                    what
                } else {
                    &target_names
                },
                &broken,
            ));
        }
        if problems.is_empty() {
            Ok(ev)
        } else {
            Err(crate::invalid_with_problems(what, problems))
        }
    }

    /// Applies `edits` to the work tree and commits them; on a failure the
    /// touched paths are restored to HEAD.
    fn apply(
        &self,
        edits: &[Edit],
        subject: &str,
        by: &ChangeBy,
        outside: Option<SyncReport>,
    ) -> Result<Committed> {
        let paths: Vec<String> = edits.iter().map(Edit::pathspec).collect();
        let tx = crate::IndexTransaction::begin(self)?;
        let result = self
            .apply_inner(edits)
            .and_then(|()| tx.commit_staged(Some(&paths), subject, by));
        match result {
            Ok((committed_id, changed, files, subject)) => Ok(Committed {
                short_id: self.short(&committed_id)?,
                commit: committed_id,
                changed,
                subject,
                files,
                problems: Vec::new(),
                outside_edits: outside,
            }),
            Err(e) => {
                tx.repo.restore(&paths)?;
                Err(e)
            }
        }
    }

    fn apply_inner(&self, edits: &[Edit]) -> Result<()> {
        let root = self.root().to_path_buf();
        for e in edits {
            match e {
                Edit::Write(f, text) => {
                    let p = root.join(f.rel_path());
                    fsutil::write_atomic(&p, text.as_bytes())
                        .map_err(|err| fsutil::io_error(&p, &err))?;
                }
                Edit::Remove(ConfigFile::Skill(n)) => {
                    let d = root.join(files::SKILLS_DIR).join(n);
                    fsutil::remove_dir_all(&d).map_err(|err| fsutil::io_error(&d, &err))?;
                }
                Edit::Remove(f) => {
                    let p = root.join(f.rel_path());
                    fsutil::remove_file(&p).map_err(|err| fsutil::io_error(&p, &err))?;
                    if let ConfigFile::Plan(_) = f {
                        fsutil::remove_dir_if_empty(&files::plans_dir(&root));
                    }
                }
            }
        }
        Ok(())
    }

    /// Restore the work tree independently of a Git writer holding index.lock.
    pub(crate) fn restore(&self, paths: &[String]) -> Result<()> {
        self.git().run(&["read-tree", "HEAD"])?;
        for p in paths {
            if self
                .git()
                .run_bytes(&["ls-tree", "-z", "HEAD", "--", p])?
                .is_empty()
            {
                let full = self.root().join(p);
                if full.is_dir() {
                    fsutil::remove_dir_all(&full)
                } else {
                    fsutil::remove_file(&full)
                }
                .map_err(|e| fsutil::io_error(&full, &e))?;
            } else {
                self.git().run(&["restore", "--worktree", "--", p])?;
            }
        }
        fsutil::privatise_tree(self.root()).map_err(|e| fsutil::io_error(self.root(), &e))
    }

    /// Validates and commits plan `name` (`plans/<name>.yaml`). Refused,
    /// with every problem, when the YAML is invalid against the library,
    /// the profiles and the skills, when its `name` differs from `name`, or
    /// when it would make a valid selector or projects file invalid.
    pub fn save_plan(&self, name: &str, yaml: &str, by: &ChangeBy) -> Result<Committed> {
        self.save_plan_checked(name, yaml, by, None)
    }

    /// Atomically compare the reviewed YAML before writing. Empty means create only.
    pub fn save_plan_checked(
        &self,
        name: &str,
        yaml: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        files::check_name("plan", name)?;
        check_size(yaml, crate::MAX_YAML_BYTES)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        let before = state.evaluate(&self.config());
        if let Some(hash) = expected {
            let actual = before
                .library
                .entry(name)
                .map(|e| accord_core::ids::sha256_hex(&e.yaml))
                .unwrap_or_default();
            if hash != actual {
                return Err(Error::conflict(format!(
                    "plan {name} changed or already exists; reload and review the latest version"
                )).with_details(serde_json::json!({
                    "current_sha256":actual,
                    "diff":accord_plan::unified_diff(before.library.entry(name).map_or("",|e|e.yaml.as_str()),yaml,"current","proposed")
                })));
            }
        }
        let f = ConfigFile::Plan(name.to_owned());
        let verb = if state.plans.contains_key(name) {
            "Update"
        } else {
            "Create"
        };
        let edits = [Edit::Write(f, yaml.to_owned())];
        self.check(&state, &before, &edits, &format!("plan {name:?}"))?;
        self.apply(&edits, &format!("{verb} plan {name}"), by, outside)
    }

    /// Removes user plan `name`; a built-in of the same name reappears.
    /// Refused when the selector or projects name the plan and it would
    /// vanish (no built-in), or when another valid file would break; the
    /// error's details list the `referrers`.
    pub fn delete_plan(&self, name: &str, by: &ChangeBy) -> Result<Committed> {
        self.delete_plan_checked(name, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn delete_plan_checked(
        &self,
        name: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        files::check_name("plan", name)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        check_revision(expected, state.plans.get(name).map(String::as_str))?;
        if !state.plans.contains_key(name) {
            return Err(if builtin::builtin_yaml(name).is_some() {
                Error::invalid(format!(
                    "plan {name:?} is built in and has no user file; built-in plans cannot be deleted"
                ))
            } else {
                Error::not_found(format!("no user plan {name:?}"))
            });
        }
        let before = state.evaluate(&self.config());
        if builtin::builtin_yaml(name).is_none() {
            let referrers = before.plan_referrers(name);
            if !referrers.is_empty() {
                return Err(Error::invalid(format!(
                    "plan {name:?} is referenced by {}; change those first",
                    referrers.join(", ")
                ))
                .with_details(serde_json::json!({ "referrers": referrers })));
            }
        }
        let edits = [Edit::Remove(ConfigFile::Plan(name.to_owned()))];
        self.check_delete(&state, &before, &edits, &format!("plan {name:?}"))?;
        let verb = if builtin::builtin_yaml(name).is_some() {
            "Delete plan override"
        } else {
            "Delete plan"
        };
        self.apply(&edits, &format!("{verb} {name}"), by, outside)
    }

    fn check_delete(
        &self,
        state: &State,
        before: &Evaluated,
        edits: &[Edit],
        what: &str,
    ) -> Result<()> {
        match self.check(state, before, edits, what) {
            Ok(_) => Ok(()),
            Err(e) => {
                let mut after = state.clone();
                for ed in edits {
                    if let Edit::Remove(f) = ed {
                        after.set(f, None);
                    }
                }
                let referrers: Vec<String> = after
                    .evaluate(&self.config())
                    .newly_broken(before, &[])
                    .into_iter()
                    .map(|b| b.file)
                    .collect();
                let mut err = Error::invalid(format!(
                    "deleting {what} would make {} invalid",
                    referrers.join(", ")
                ));
                let problems = e
                    .details
                    .as_ref()
                    .and_then(|d| d.get("problems").cloned())
                    .unwrap_or(serde_json::Value::Null);
                err = err.with_details(
                    serde_json::json!({ "referrers": referrers, "problems": problems }),
                );
                Err(err)
            }
        }
    }

    /// Validates and commits `selector.yaml`. Refused when invalid against
    /// the library and profiles, or when it would make a valid
    /// `projects.yaml` invalid.
    pub fn save_selector(&self, yaml: &str, by: &ChangeBy) -> Result<Committed> {
        self.save_selector_checked(yaml, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn save_selector_checked(
        &self,
        yaml: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        check_size(yaml, crate::MAX_YAML_BYTES)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        check_revision(expected, state.selector.as_deref())?;
        let before = state.evaluate(&self.config());
        let verb = if state.selector.is_some() {
            "Update"
        } else {
            "Create"
        };
        let edits = [Edit::Write(ConfigFile::Selector, yaml.to_owned())];
        self.check(&state, &before, &edits, "selector")?;
        self.apply(&edits, &format!("{verb} selector"), by, outside)
    }

    /// Validates and commits the whole `projects.yaml`.
    pub fn save_projects(&self, yaml: &str, by: &ChangeBy) -> Result<Committed> {
        self.save_projects_checked(yaml, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn save_projects_checked(
        &self,
        yaml: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        check_size(yaml, crate::MAX_YAML_BYTES)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        check_revision(expected, state.projects.as_deref())?;
        let before = state.evaluate(&self.config());
        let verb = if state.projects.is_some() {
            "Update"
        } else {
            "Create"
        };
        let edits = [Edit::Write(ConfigFile::Projects, yaml.to_owned())];
        self.check(&state, &before, &edits, "projects")?;
        self.apply(&edits, &format!("{verb} projects"), by, outside)
    }

    /// The current projects file, parsed; refused when it does not parse
    /// (an entry cannot be edited in a file that cannot be read).
    fn current_projects(state: &State) -> Result<ProjectsSpec> {
        match &state.projects {
            None => Ok(ProjectsSpec::default()),
            Some(text) => ProjectsSpec::from_yaml(text).map_err(|e| {
                let problems = e.problems().to_vec();
                crate::invalid_with_problems(
                    "projects.yaml does not parse; fix or replace the whole file first",
                    problems,
                )
            }),
        }
    }

    fn check_project_revision(
        spec: &ProjectsSpec,
        name: &str,
        expected: Option<&str>,
    ) -> Result<()> {
        if let Some(expected) = expected
            && spec
                .get(name)
                .map(ProjectSpec::revision)
                .unwrap_or_default()
                != expected
        {
            return Err(Error::conflict(
                "Project changed. Reload and review the latest version.",
            ));
        }
        Ok(())
    }

    fn write_projects(
        &self,
        state: &State,
        before: &Evaluated,
        spec: &ProjectsSpec,
        subject: &str,
        by: &ChangeBy,
        outside: Option<SyncReport>,
    ) -> Result<Committed> {
        let yaml = serde_saphyr::to_string(spec)
            .map_err(|e| Error::internal(format!("cannot serialise projects.yaml: {e}")))?;
        let edits = [Edit::Write(ConfigFile::Projects, yaml)];
        self.check(state, before, &edits, "projects")?;
        self.apply(&edits, subject, by, outside)
    }

    /// Adds project `project` to `projects.yaml`, or replaces the entry of
    /// the same name. The file is rewritten from its parsed form, so YAML
    /// comments in it are not kept.
    pub fn save_project(&self, project: &ProjectSpec, by: &ChangeBy) -> Result<Committed> {
        self.save_project_checked(project, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn save_project_checked(
        &self,
        project: &ProjectSpec,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        files::check_name("project", &project.name)?;
        if let Ok(v) = serde_json::to_value(project) {
            check_value_chars(&format!("project {:?}", project.name), "", &v)?;
        }
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        let before = state.evaluate(&self.config());
        let mut spec = Self::current_projects(&state)?;
        Self::check_project_revision(&spec, &project.name, expected)?;
        let verb = match spec.projects.iter_mut().find(|p| p.name == project.name) {
            Some(slot) => {
                *slot = project.clone();
                "Update"
            }
            None => {
                spec.projects.push(project.clone());
                "Add"
            }
        };
        let subject = format!("{verb} project {}", project.name);
        self.write_projects(&state, &before, &spec, &subject, by, outside)
    }

    /// Removes project `name` from `projects.yaml` (rewritten from its
    /// parsed form, see [`ConfigRepo::save_project`]).
    pub fn delete_project(&self, name: &str, by: &ChangeBy) -> Result<Committed> {
        self.delete_project_checked(name, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn delete_project_checked(
        &self,
        name: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        files::check_name("project", name)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        let before = state.evaluate(&self.config());
        let mut spec = Self::current_projects(&state)?;
        Self::check_project_revision(&spec, name, expected)?;
        let n = spec.projects.len();
        spec.projects.retain(|p| p.name != name);
        if spec.projects.len() == n {
            return Err(Error::not_found(format!("no project {name:?}")));
        }
        let subject = format!("Delete project {name}");
        self.write_projects(&state, &before, &spec, &subject, by, outside)
    }

    /// Validates (non-empty, at most [`crate::MAX_SKILL_BYTES`]) and commits
    /// `skills/<name>/SKILL.md`.
    pub fn save_skill(&self, name: &str, content: &str, by: &ChangeBy) -> Result<Committed> {
        self.save_skill_checked(name, content, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn save_skill_checked(
        &self,
        name: &str,
        content: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        files::check_name("skill", name)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        if state.installed().contains_key(name) {
            return Err(Error::invalid(
                "Installed skills are read-only. Edit them in their source app.",
            ));
        }
        check_revision(expected, state.skills.get(name).map(String::as_str))?;
        let before = state.evaluate(&self.config());
        let verb = if state.skills.contains_key(name) {
            "Update"
        } else {
            "Create"
        };
        let edits = [Edit::Write(
            ConfigFile::Skill(name.to_owned()),
            content.to_owned(),
        )];
        self.check(&state, &before, &edits, &format!("skill {name:?}"))?;
        self.apply(&edits, &format!("{verb} skill {name}"), by, outside)
    }

    /// Removes skill `name` (its whole directory). Refused, with the
    /// `referrers` in the details, while a valid plan references it.
    pub fn delete_skill(&self, name: &str, by: &ChangeBy) -> Result<Committed> {
        self.delete_skill_checked(name, by, None)
    }

    /// Checks the caller's revision while holding the repository lock.
    pub fn delete_skill_checked(
        &self,
        name: &str,
        by: &ChangeBy,
        expected: Option<&str>,
    ) -> Result<Committed> {
        files::check_name("skill", name)?;
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        if state.installed().contains_key(name) {
            return Err(Error::invalid(
                "Installed skills are read-only. Edit them in their source app.",
            ));
        }
        check_revision(expected, state.skills.get(name).map(String::as_str))?;
        if !state.skills.contains_key(name) {
            return Err(Error::not_found(format!("no skill {name:?}")));
        }
        let before = state.evaluate(&self.config());
        let referrers = before.skill_referrers(name);
        if !referrers.is_empty() {
            return Err(Error::invalid(format!(
                "skill {name:?} is used by {}; remove it from those plans first",
                referrers.join(", ")
            ))
            .with_details(serde_json::json!({ "referrers": referrers })));
        }
        let edits = [Edit::Remove(ConfigFile::Skill(name.to_owned()))];
        self.check_delete(&state, &before, &edits, &format!("skill {name:?}"))?;
        self.apply(&edits, &format!("Delete skill {name}"), by, outside)
    }

    /// `accord plan init`: writes the built-in plans to `plans/<name>.yaml`
    /// and the commented example `selector.yaml`, keeping existing files
    /// unless `force`, in one commit. Not refused when the result has
    /// problems (e.g. the service configuration lacks a profile the
    /// built-ins name); they are reported.
    pub fn init_builtins(&self, force: bool, by: &ChangeBy) -> Result<InitOutcome> {
        let _g = self.guard()?;
        let outside = self.sync_locked()?;
        let state = self.read_state()?;
        let mut targets: Vec<(ConfigFile, &str)> = builtin::BUILTIN_PLANS
            .iter()
            .map(|(n, y)| (ConfigFile::Plan((*n).to_owned()), *y))
            .collect();
        targets.push((ConfigFile::Selector, builtin::SELECTOR_EXAMPLE));
        let mut edits = Vec::new();
        let mut entries = Vec::new();
        for (f, text) in targets {
            let action = match (state.get(&f).is_some(), force) {
                (true, false) => InitAction::Kept,
                (true, true) => InitAction::Overwritten,
                (false, _) => InitAction::Written,
            };
            if action != InitAction::Kept {
                edits.push(Edit::Write(f.clone(), text.to_owned()));
            }
            entries.push(InitEntry {
                file: f.rel_path(),
                action,
            });
        }
        let subject = if force {
            "Write built-in plans and example selector (overwriting)"
        } else {
            "Write built-in plans and example selector"
        };
        let mut committed = self.apply(&edits, subject, by, outside)?;
        let after = self.read_state()?;
        committed.problems = after
            .evaluate(&self.config())
            .affected(&committed.files, &after);
        Ok(InitOutcome {
            files: entries,
            committed,
        })
    }
}

impl crate::IndexTransaction {
    pub(crate) fn commit_staged(
        &self,
        paths: Option<&[String]>,
        subject: &str,
        by: &ChangeBy,
    ) -> Result<(String, bool, Vec<String>, String)> {
        self.repo.stage(paths)?;
        let staged = self.repo.staged_files(paths)?;
        let (subject, message) = commit_message(subject, by);
        if staged.is_empty() {
            return Ok((self.repo.head_locked()?, false, Vec::new(), subject));
        }
        let id = self.commit(&message)?;
        Ok((id, true, staged, subject))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn index_locked_after_sync_restores_every_edited_path() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ConfigRepo::open(
            dir.path(),
            &accord_core::Config::default(),
            Arc::new(accord_core::TestClock::default()),
        )
        .unwrap();
        let plan = ConfigFile::Plan("existing".to_owned());
        let new = ConfigFile::Plan("new".to_owned());
        let by = ChangeBy::new(crate::Actor::Cli);
        let _guard = repo.guard().unwrap();
        repo.apply(
            &[Edit::Write(plan.clone(), "original".into())],
            "seed",
            &by,
            None,
        )
        .unwrap();
        let head = repo.head_locked().unwrap();
        assert!(repo.sync_locked().unwrap().is_none());

        let mut git = Command::new("git")
            .current_dir(repo.root())
            .args(["update-index", "--index-info"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let lock = repo.root().join(".git/index.lock");
        let start = Instant::now();
        while !lock.exists() {
            assert!(git.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        let index = repo.root().join(".git/index");
        let before = fs::read(&index).unwrap();
        let edits = [
            Edit::Write(plan.clone(), "rejected".into()),
            Edit::Write(new.clone(), "rejected".into()),
        ];
        let error = repo.apply(&edits, "rejected", &by, None).unwrap_err();
        assert!(error.to_string().contains("index.lock"), "{error}");
        assert_eq!(
            fs::read_to_string(repo.root().join(plan.rel_path())).unwrap(),
            "original"
        );
        assert!(!repo.root().join(new.rel_path()).exists());
        assert!(lock.exists());
        assert_eq!(fs::read(index).unwrap(), before);
        drop(git.stdin.take());
        assert!(git.wait().unwrap().success());
        assert!(repo.sync_locked().unwrap().is_none());
        assert_eq!(repo.head_locked().unwrap(), head);
    }
}
