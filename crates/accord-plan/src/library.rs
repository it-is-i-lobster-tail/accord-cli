//! The plan library: built-in plans plus the user's `plans/*.yaml`.
//!
//! Loading never fails because of one bad file: every plan is listed with
//! its problems, and only valid plans are offered for selection
//! ([`PlanLibrary::get`], [`PlanLibrary::lookup`]). An invalid user file
//! still replaces the built-in of the same name, so a broken edit of
//! `full.yaml` makes `full` unavailable rather than silently running the
//! built-in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::builtin;
use crate::error::{PlanError, Problem, Result};
use crate::files;
use crate::spec::PlanSpec;
use crate::validate::ValidationContext;

/// Where a plan comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum PlanOrigin {
    /// Compiled into the service.
    Builtin,
    /// A user file.
    User {
        /// The file.
        path: PathBuf,
        /// Whether it replaces a built-in of the same name.
        overrides_builtin: bool,
    },
}

/// One plan of the library, valid or not.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanEntry {
    /// The plan name (the file stem for user files).
    pub name: String,
    /// Where it comes from.
    pub origin: PlanOrigin,
    /// The YAML text as read.
    pub yaml: String,
    /// The parsed spec; `None` when the YAML does not parse.
    pub spec: Option<PlanSpec>,
    /// Every problem; empty means valid.
    pub problems: Vec<Problem>,
}

impl PlanEntry {
    /// Builds an entry from YAML text: parse, validate against `ctx`, and,
    /// when `expected_name` is given, check that the spec's `name` matches.
    pub fn from_yaml(
        name: &str,
        origin: PlanOrigin,
        yaml: String,
        ctx: &dyn ValidationContext,
    ) -> PlanEntry {
        let v = validate_plan_yaml(&yaml, Some(name), ctx);
        PlanEntry {
            name: name.to_owned(),
            origin,
            yaml,
            spec: v.value,
            problems: v.problems,
        }
    }

    /// Whether the plan is valid (and therefore selectable).
    pub fn is_valid(&self) -> bool {
        self.spec.is_some() && self.problems.is_empty()
    }

    /// Whether this is a built-in plan.
    pub fn is_builtin(&self) -> bool {
        self.origin == PlanOrigin::Builtin
    }
}

/// The outcome of validating a document's text without saving it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Validated<T> {
    /// The parsed value, when the text parses (even if it has problems).
    pub value: Option<T>,
    /// Every problem; empty means valid.
    pub problems: Vec<Problem>,
}

impl<T> Validated<T> {
    /// Whether the text parsed and has no problems.
    pub fn is_valid(&self) -> bool {
        self.value.is_some() && self.problems.is_empty()
    }
}

/// Validates plan YAML without saving it: parse problems (with line and
/// column), structural problems, profile/skill problems from `ctx`, and,
/// when `expected_name` is given, a mismatch between it and `name`.
pub fn validate_plan_yaml(
    text: &str,
    expected_name: Option<&str>,
    ctx: &dyn ValidationContext,
) -> Validated<PlanSpec> {
    match crate::yaml::decode::<PlanSpec>(text) {
        Err(p) => Validated {
            value: None,
            problems: vec![p],
        },
        Ok(spec) => {
            let mut problems = spec.validate(ctx);
            if let Some(expected) = expected_name {
                if !files::is_valid_name(expected) {
                    problems.push(Problem::new(
                        "",
                        format!("file name {expected:?} {}", files::NAME_RULE),
                    ));
                } else if spec.name != expected {
                    problems.push(Problem::new(
                        "name",
                        format!("name {:?} must equal the file name {expected:?}", spec.name),
                    ));
                }
            }
            Validated {
                value: Some(spec),
                problems,
            }
        }
    }
}

/// Built-in and user plans by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanLibrary {
    entries: BTreeMap<String, PlanEntry>,
}

impl PlanLibrary {
    /// The built-in plans only, validated against `ctx`.
    pub fn builtin(ctx: &dyn ValidationContext) -> PlanLibrary {
        let mut lib = PlanLibrary::default();
        for (name, yaml) in builtin::BUILTIN_PLANS {
            lib.insert(PlanEntry::from_yaml(
                name,
                PlanOrigin::Builtin,
                (*yaml).to_owned(),
                ctx,
            ));
        }
        lib
    }

    /// The built-ins plus `<config_dir>/plans/*.yaml` (a missing directory
    /// is empty). A user file replaces the built-in of the same name. Files
    /// with another extension and subdirectories are ignored. Fails only
    /// when the directory cannot be listed; an unreadable or invalid file
    /// becomes an entry with problems.
    pub fn load(config_dir: &Path, ctx: &dyn ValidationContext) -> Result<PlanLibrary> {
        let mut lib = PlanLibrary::builtin(ctx);
        let dir = files::plans_dir(config_dir);
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(lib),
            Err(e) => return Err(PlanError::io(dir, e)),
        };
        let mut paths = Vec::new();
        for ent in rd {
            let ent = ent.map_err(|e| PlanError::io(&dir, e))?;
            let path = ent.path();
            if path.is_file()
                && path.extension().and_then(|e| e.to_str()) == Some(files::PLAN_EXTENSION)
            {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let origin = PlanOrigin::User {
                path: path.clone(),
                overrides_builtin: builtin::builtin_yaml(&name).is_some(),
            };
            let entry = match std::fs::read_to_string(&path) {
                Ok(yaml) => PlanEntry::from_yaml(&name, origin, yaml, ctx),
                Err(e) => PlanEntry {
                    name: name.clone(),
                    origin,
                    yaml: String::new(),
                    spec: None,
                    problems: vec![Problem::new("", format!("cannot read file: {e}"))],
                },
            };
            lib.insert(entry);
        }
        Ok(lib)
    }

    /// Adds or replaces an entry.
    pub fn insert(&mut self, entry: PlanEntry) {
        self.entries.insert(entry.name.clone(), entry);
    }

    /// Every entry, valid or not, by name.
    pub fn entries(&self) -> impl Iterator<Item = &PlanEntry> {
        self.entries.values()
    }

    /// The entry named `name`, valid or not.
    pub fn entry(&self, name: &str) -> Option<&PlanEntry> {
        self.entries.get(name)
    }

    /// The valid plan named `name`.
    pub fn get(&self, name: &str) -> Option<&PlanSpec> {
        self.entries
            .get(name)
            .filter(|e| e.is_valid())
            .and_then(|e| e.spec.as_ref())
    }

    /// The valid plan named `name`, or why it cannot be used:
    /// [`PlanError::UnknownPlan`] or [`PlanError::Invalid`] with the plan's
    /// problems.
    pub fn lookup(&self, name: &str) -> Result<&PlanSpec> {
        match self.entries.get(name) {
            None => Err(PlanError::UnknownPlan {
                name: name.to_owned(),
            }),
            Some(e) => match (&e.spec, e.problems.is_empty()) {
                (Some(spec), true) => Ok(spec),
                _ => Err(PlanError::invalid(
                    format!("plan {name:?}"),
                    e.problems.clone(),
                )),
            },
        }
    }

    /// The names of the valid plans.
    pub fn names(&self) -> Vec<&str> {
        self.entries
            .values()
            .filter(|e| e.is_valid())
            .map(|e| e.name.as_str())
            .collect()
    }
}

/// What [`write_builtins`] did with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InitAction {
    /// The file did not exist and was written.
    Written,
    /// The file existed and was replaced (`force`).
    Overwritten,
    /// The file existed and was left alone.
    Kept,
}

/// One file handled by [`write_builtins`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InitFile {
    /// The file.
    pub path: PathBuf,
    /// What happened.
    pub action: InitAction,
}

/// `accord plan init`: writes the built-in plans to
/// `<config_dir>/plans/<name>.yaml` and the commented example selector to
/// `<config_dir>/selector.yaml`. Existing files are kept unless `force`.
pub fn write_builtins(config_dir: &Path, force: bool) -> Result<Vec<InitFile>> {
    let mut targets = Vec::new();
    for (name, yaml) in builtin::BUILTIN_PLANS {
        targets.push((files::plan_path(config_dir, name)?, *yaml));
    }
    targets.push((files::selector_path(config_dir), builtin::SELECTOR_EXAMPLE));
    let mut out = Vec::new();
    for (path, text) in targets {
        let exists = path.exists();
        let action = match (exists, force) {
            (true, false) => InitAction::Kept,
            (true, true) => InitAction::Overwritten,
            (false, _) => InitAction::Written,
        };
        if action != InitAction::Kept {
            files::write_atomic(&path, text)?;
        }
        out.push(InitFile { path, action });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::tests::ctx;

    fn write(dir: &Path, name: &str, text: &str) {
        let p = files::plans_dir(dir).join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn builtins_are_valid() {
        let lib = PlanLibrary::builtin(&ctx());
        assert_eq!(lib.names(), vec!["full", "planning", "quick", "standard"]);
        for e in lib.entries() {
            assert!(e.is_valid(), "{}: {:?}", e.name, e.problems);
            assert!(e.is_builtin());
        }
    }

    #[test]
    fn missing_directory_is_builtins_only() {
        let d = tempfile::tempdir().unwrap();
        let lib = PlanLibrary::load(d.path(), &ctx()).unwrap();
        assert_eq!(lib, PlanLibrary::builtin(&ctx()));
    }

    #[test]
    fn user_file_overrides_builtin_and_adds_plans() {
        let d = tempfile::tempdir().unwrap();
        let quick = builtin::builtin_yaml("quick")
            .unwrap()
            .replace("acceptance: user", "acceptance: none");
        write(d.path(), "quick.yaml", &quick);
        write(
            d.path(),
            "tiny.yaml",
            &quick.replace("name: quick", "name: tiny"),
        );
        write(d.path(), "notes.txt", "ignored");
        let lib = PlanLibrary::load(d.path(), &ctx()).unwrap();
        assert_eq!(
            lib.names(),
            vec!["full", "planning", "quick", "standard", "tiny"]
        );
        let q = lib.entry("quick").unwrap();
        assert!(matches!(
            q.origin,
            PlanOrigin::User {
                overrides_builtin: true,
                ..
            }
        ));
        assert_eq!(
            lib.get("quick").unwrap().acceptance,
            crate::enums::Acceptance::None
        );
        assert!(matches!(
            lib.entry("tiny").unwrap().origin,
            PlanOrigin::User {
                overrides_builtin: false,
                ..
            }
        ));
    }

    #[test]
    fn invalid_files_are_listed_not_fatal() {
        let d = tempfile::tempdir().unwrap();
        let quick = builtin::builtin_yaml("quick").unwrap();
        write(
            d.path(),
            "broken.yaml",
            "version: 1\nname: broken\nbogus: [\n",
        );
        write(d.path(), "other.yaml", quick);
        write(
            d.path(),
            "Bad.yaml",
            &quick.replace("name: quick", "name: Bad"),
        );
        write(d.path(), "full.yaml", "version: 1\n");
        let lib = PlanLibrary::load(d.path(), &ctx()).unwrap();
        // The rest still loads.
        assert!(lib.get("standard").is_some());
        let b = lib.entry("broken").unwrap();
        assert!(!b.is_valid());
        assert!(b.spec.is_none());
        assert!(b.problems[0].line.is_some());
        let o = lib.entry("other").unwrap();
        assert!(o.spec.is_some());
        assert!(
            o.problems.iter().any(|p| p.path == "name"),
            "{:?}",
            o.problems
        );
        assert!(!lib.entry("Bad").unwrap().is_valid());
        // An invalid override hides the built-in.
        assert!(lib.get("full").is_none());
        assert!(matches!(lib.lookup("full"), Err(PlanError::Invalid { .. })));
        assert!(matches!(
            lib.lookup("nope"),
            Err(PlanError::UnknownPlan { .. })
        ));
        assert!(!lib.names().contains(&"full"));
    }

    #[test]
    fn init_writes_and_keeps() {
        let d = tempfile::tempdir().unwrap();
        let first = write_builtins(d.path(), false).unwrap();
        assert_eq!(first.len(), 5);
        assert!(first.iter().all(|f| f.action == InitAction::Written));
        assert!(d.path().join("plans/full.yaml").is_file());
        assert!(d.path().join("selector.yaml").is_file());
        std::fs::write(d.path().join("plans/full.yaml"), "edited").unwrap();
        let second = write_builtins(d.path(), false).unwrap();
        assert!(second.iter().all(|f| f.action == InitAction::Kept));
        assert_eq!(
            std::fs::read_to_string(d.path().join("plans/full.yaml")).unwrap(),
            "edited"
        );
        let third = write_builtins(d.path(), true).unwrap();
        assert!(third.iter().all(|f| f.action == InitAction::Overwritten));
        // The written files load back as the built-ins.
        let lib = PlanLibrary::load(d.path(), &ctx()).unwrap();
        for name in ["full", "standard", "quick", "planning"] {
            assert_eq!(
                lib.get(name),
                PlanLibrary::builtin(&ctx()).get(name),
                "{name}"
            );
        }
        let sel = crate::SelectorSpec::load(d.path()).unwrap();
        assert_eq!(
            sel,
            crate::SelectorSpec::from_yaml(builtin::SELECTOR_EXAMPLE).unwrap()
        );
    }

    #[test]
    fn validate_text_without_saving() {
        let v = validate_plan_yaml(builtin::builtin_yaml("full").unwrap(), Some("full"), &ctx());
        assert!(v.is_valid(), "{:?}", v.problems);
        let v = validate_plan_yaml(
            builtin::builtin_yaml("full").unwrap(),
            Some("other"),
            &ctx(),
        );
        assert!(!v.is_valid());
        assert_eq!(v.problems[0].path, "name");
        let v = validate_plan_yaml("version: 1\nnam: x\n", None, &ctx());
        assert!(v.value.is_none());
        assert_eq!(v.problems[0].path, "nam");
    }
}
