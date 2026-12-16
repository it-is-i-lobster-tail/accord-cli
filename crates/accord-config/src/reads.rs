//! Reads: each one syncs first, then reads the work tree.

use accord_core::{Error, Result};
use accord_plan::{
    PhaseKindRef, PlanEntry, PlanOrigin, PreviewEntry, Problem, ProjectSpec, ProjectsSpec,
    SelectorSpec, builtin, files,
};
use serde::Serialize;
use serde_json::Value;

use crate::layout::ConfigFile;
use crate::state::{Evaluated, State};
use crate::{ConfigRepo, MAX_YAML_BYTES};

/// Where a plan comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanSource {
    /// Compiled in; no user file.
    Builtin,
    /// A user file with a name of its own.
    User,
    /// A user file replacing the built-in of the same name.
    Override,
}

/// One phase, for listings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhaseSummary {
    /// Phase id.
    pub id: String,
    /// Phase kind.
    pub kind: PhaseKindRef,
    /// Whether the selector or user may skip it.
    pub optional: bool,
}

/// One plan of [`ConfigRepo::list_plans`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanSummary {
    /// Plan name.
    pub name: String,
    /// Built-in, user or override.
    pub source: PlanSource,
    /// `plans/<name>.yaml` for user files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The plan's description (empty when it does not parse).
    pub description: String,
    /// The plan's `use_when`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_when: Option<String>,
    /// Its phases, in order.
    pub phases: Vec<PhaseSummary>,
    /// Whether it is valid (and therefore selectable).
    pub valid: bool,
    /// Every problem.
    pub problems: Vec<Problem>,
}

/// A plan of [`ConfigRepo::get_plan`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanDocument {
    /// The listing fields.
    #[serde(flatten)]
    pub summary: PlanSummary,
    /// The YAML text.
    pub yaml: String,
    /// The parsed plan as JSON, when it parses.
    pub parsed: Option<Value>,
}

/// The outcome of validating text without saving it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Validation {
    /// Parses and has no problems.
    pub valid: bool,
    /// The parsed document as JSON, when it parses.
    pub parsed: Option<Value>,
    /// Every problem.
    pub problems: Vec<Problem>,
}

/// `selector.yaml` or `projects.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Document {
    /// The repository-relative path.
    pub file: String,
    /// Whether the file exists; when not, `yaml` and `parsed` are the
    /// default that applies.
    pub exists: bool,
    /// The YAML text (or the default, serialised).
    pub yaml: String,
    /// The parsed document as JSON, when it parses.
    pub parsed: Option<Value>,
    /// Parses and has no problems.
    pub valid: bool,
    /// Every problem.
    pub problems: Vec<Problem>,
}

/// One skill of [`ConfigRepo::list_skills`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillSummary {
    /// Skill name.
    pub name: String,
    /// `skills/<name>/SKILL.md`.
    pub file: String,
    /// The `description:` of the YAML front matter, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The valid user plans that use it.
    pub referenced_by: Vec<String>,
}

/// A skill of [`ConfigRepo::get_skill`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillDocument {
    /// The listing fields.
    #[serde(flatten)]
    pub summary: SkillSummary,
    /// The `SKILL.md` text.
    pub content: String,
}

/// A model profile of the service configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileInfo {
    /// Profile name (what plans name).
    pub name: String,
    /// Provider key.
    pub provider: String,
    /// Model, empty for the provider's default.
    pub model: String,
    /// Effort, empty for the default.
    pub effort: String,
}

/// The JSON Schemas of the three file types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Schemas {
    /// Plan files.
    pub plan: &'static str,
    /// `selector.yaml`.
    pub selector: &'static str,
    /// `projects.yaml`.
    pub projects: &'static str,
}

/// The outcome of [`ConfigRepo::preview_yaml`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PreviewText {
    /// Problems of the text; when non-empty, `entries` is empty.
    pub problems: Vec<Problem>,
    /// The resolved plan per difficulty.
    pub entries: Vec<PreviewEntry>,
}

fn to_json<T: Serialize>(v: &T) -> Option<Value> {
    serde_json::to_value(v).ok()
}

fn summary(e: &PlanEntry) -> PlanSummary {
    let (source, file) = match &e.origin {
        PlanOrigin::Builtin => (PlanSource::Builtin, None),
        PlanOrigin::User {
            overrides_builtin, ..
        } => (
            if *overrides_builtin {
                PlanSource::Override
            } else {
                PlanSource::User
            },
            Some(State::plan_rel(&e.name)),
        ),
    };
    PlanSummary {
        name: e.name.clone(),
        source,
        file,
        description: e
            .spec
            .as_ref()
            .map(|s| s.description.clone())
            .unwrap_or_default(),
        use_when: e.spec.as_ref().and_then(|s| s.use_when.clone()),
        phases: e
            .spec
            .as_ref()
            .map(|s| {
                s.phases
                    .iter()
                    .map(|p| PhaseSummary {
                        id: p.id.clone(),
                        kind: p.kind.clone(),
                        optional: p.optional,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        valid: e.is_valid(),
        problems: e.problems.clone(),
    }
}

/// The `description:` line of a `---` front matter block.
fn skill_description(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for l in lines {
        if l.trim() == "---" {
            break;
        }
        if let Some(v) = l.strip_prefix("description:") {
            let v = v.trim().trim_matches(|c| c == '"' || c == '\'').trim();
            return (!v.is_empty()).then(|| v.to_owned());
        }
    }
    None
}

fn too_large(text: &str) -> Option<Problem> {
    (text.len() > MAX_YAML_BYTES).then(|| {
        Problem::new(
            "",
            format!("{} bytes; at most {MAX_YAML_BYTES} are allowed", text.len()),
        )
    })
}

impl ConfigRepo {
    /// Syncs and evaluates the current state.
    fn current(&self) -> Result<(State, Evaluated)> {
        let _g = self.guard()?;
        self.sync_locked()?;
        let state = self.read_state()?;
        let ev = state.evaluate(&self.config());
        Ok((state, ev))
    }

    /// Every plan, valid or not: built-in, user, or override.
    pub fn list_plans(&self) -> Result<Vec<PlanSummary>> {
        let (_, ev) = self.current()?;
        Ok(ev.library.entries().map(summary).collect())
    }

    /// One plan's YAML, parsed form and problems.
    pub fn get_plan(&self, name: &str) -> Result<PlanDocument> {
        files::check_name("plan", name)?;
        let (_, ev) = self.current()?;
        let e = ev
            .library
            .entry(name)
            .ok_or_else(|| Error::not_found(format!("unknown plan {name:?}")))?;
        Ok(PlanDocument {
            summary: summary(e),
            yaml: e.yaml.clone(),
            parsed: e.spec.as_ref().and_then(to_json),
        })
    }

    /// Validates plan YAML without saving it, against the current library,
    /// profiles and skills; with `name`, also that the plan's `name`
    /// matches.
    pub fn validate_plan(&self, yaml: &str, name: Option<&str>) -> Result<Validation> {
        if let Some(p) = too_large(yaml) {
            return Ok(Validation {
                valid: false,
                parsed: None,
                problems: vec![p],
            });
        }
        let (state, _) = self.current()?;
        let stem = match name {
            Some(n) if files::is_valid_name(n) => n.to_owned(),
            Some(n) => {
                return Ok(Validation {
                    valid: false,
                    parsed: None,
                    problems: vec![Problem::new(
                        "",
                        format!("plan name {n:?} {}", files::NAME_RULE),
                    )],
                });
            }
            None => accord_plan::validate_plan_yaml(yaml, None, &NoCtx)
                .value
                .map(|s| s.name)
                .filter(|n| files::is_valid_name(n))
                .unwrap_or_else(|| "probe".to_owned()),
        };
        // Validate as if the file were saved, so skill/profile lookups and
        // the effect on the library match `save_plan` exactly.
        let mut after = state.clone();
        after.set(&ConfigFile::Plan(stem.clone()), Some(yaml.to_owned()));
        let ev = after.evaluate(&self.config());
        let entry = ev.library.entry(&stem);
        let mut problems = entry.map(|e| e.problems.clone()).unwrap_or_default();
        if name.is_none() {
            // No file name to match: drop the name-mismatch problem.
            problems
                .retain(|p| !(p.path == "name" && p.message.contains("must equal the file name")));
        }
        let parsed = entry.and_then(|e| e.spec.as_ref()).and_then(to_json);
        Ok(Validation {
            valid: parsed.is_some() && problems.is_empty(),
            parsed,
            problems,
        })
    }

    /// Validates selector YAML without saving it.
    pub fn validate_selector(&self, yaml: &str) -> Result<Validation> {
        self.validate_doc(ConfigFile::Selector, yaml)
    }

    /// Validates `projects.yaml` text without saving it.
    pub fn validate_projects(&self, yaml: &str) -> Result<Validation> {
        self.validate_doc(ConfigFile::Projects, yaml)
    }

    fn validate_doc(&self, f: ConfigFile, yaml: &str) -> Result<Validation> {
        if let Some(p) = too_large(yaml) {
            return Ok(Validation {
                valid: false,
                parsed: None,
                problems: vec![p],
            });
        }
        let (mut state, _) = self.current()?;
        state.set(&f, Some(yaml.to_owned()));
        let ev = state.evaluate(&self.config());
        let problems = ev.problems_of(&f.rel_path());
        let parsed = match f {
            ConfigFile::Selector => ev.selector_parsed.as_ref().and_then(to_json),
            _ => ev.projects_parsed.as_ref().and_then(to_json),
        };
        Ok(Validation {
            valid: parsed.is_some() && problems.is_empty(),
            parsed,
            problems,
        })
    }

    /// The resolved plan at every difficulty. `plan` defaults to the
    /// project's `plan`, then the (project-merged) selector's
    /// `default_plan`; `project` (a name in `projects.yaml`) applies that
    /// project's selector overrides.
    pub fn preview(
        &self,
        plan: Option<&str>,
        skip_phases: Option<&[String]>,
        project: Option<&str>,
    ) -> Result<Vec<PreviewEntry>> {
        let (_, ev) = self.current()?;
        let proj = match project {
            None => None,
            Some(n) => Some(
                ev.projects
                    .get(n)
                    .ok_or_else(|| Error::not_found(format!("no project {n:?}")))?,
            ),
        };
        let selector = proj.map_or_else(|| ev.selector.clone(), |p| p.selector(&ev.selector));
        let name = plan
            .map(str::to_owned)
            .or_else(|| proj.and_then(|p| p.plan.clone()))
            .unwrap_or_else(|| selector.default_plan.clone());
        let mut entries = accord_plan::preview(&ev.library, &selector, &name, skip_phases)
            .map_err(Error::from)?;
        if let Some(p) = proj {
            for e in &mut entries {
                if let Some(r) = &mut e.resolved {
                    r.project = Some(p.name.clone());
                }
            }
        }
        Ok(entries)
    }

    /// Previews unsaved plan YAML (as the editor types) at every difficulty
    /// with the current selector, as if it were saved under its `name`.
    pub fn preview_yaml(&self, yaml: &str, skip_phases: Option<&[String]>) -> Result<PreviewText> {
        if let Some(p) = too_large(yaml) {
            return Ok(PreviewText {
                problems: vec![p],
                entries: Vec::new(),
            });
        }
        let (state, ev) = self.current()?;
        let v = accord_plan::validate_plan_yaml(yaml, None, &NoCtx);
        let Some(spec) = v.value else {
            return Ok(PreviewText {
                problems: v.problems,
                entries: Vec::new(),
            });
        };
        if !files::is_valid_name(&spec.name) {
            return Ok(PreviewText {
                problems: v.problems,
                entries: Vec::new(),
            });
        }
        let mut after = state.clone();
        after.set(&ConfigFile::Plan(spec.name.clone()), Some(yaml.to_owned()));
        let ev_after = after.evaluate(&self.config());
        let problems = ev_after.problems_of(&State::plan_rel(&spec.name));
        if !problems.is_empty() {
            return Ok(PreviewText {
                problems,
                entries: Vec::new(),
            });
        }
        drop(ev);
        let entries = accord_plan::preview(
            &ev_after.library,
            &ev_after.selector,
            &spec.name,
            skip_phases,
        )
        .map_err(Error::from)?;
        Ok(PreviewText {
            problems: Vec::new(),
            entries,
        })
    }

    fn document<T: Serialize>(
        &self,
        f: ConfigFile,
        text: Option<&String>,
        parsed: Option<&T>,
        default: &T,
        problems: Vec<Problem>,
    ) -> Result<Document> {
        let (exists, yaml, parsed) = match text {
            Some(t) => (true, t.clone(), parsed.and_then(to_json)),
            None => (
                false,
                serde_saphyr::to_string(default)
                    .map_err(|e| Error::internal(format!("cannot serialise default: {e}")))?,
                to_json(default),
            ),
        };
        Ok(Document {
            file: f.rel_path(),
            exists,
            valid: parsed.is_some() && problems.is_empty(),
            yaml,
            parsed,
            problems,
        })
    }

    /// `selector.yaml` (or the default when absent), parsed, with problems.
    pub fn get_selector(&self) -> Result<Document> {
        let (state, ev) = self.current()?;
        self.document(
            ConfigFile::Selector,
            state.selector.as_ref(),
            ev.selector_parsed.as_ref(),
            &SelectorSpec::default(),
            ev.problems_of(files::SELECTOR_FILE),
        )
    }

    /// `projects.yaml` (or the empty default when absent), parsed, with
    /// problems.
    pub fn get_projects(&self) -> Result<Document> {
        let (state, ev) = self.current()?;
        self.document(
            ConfigFile::Projects,
            state.projects.as_ref(),
            ev.projects_parsed.as_ref(),
            &ProjectsSpec::default(),
            ev.problems_of(files::PROJECTS_FILE),
        )
    }

    /// The projects of `projects.yaml` (none when it is absent or does not
    /// parse).
    pub fn list_projects(&self) -> Result<Vec<ProjectSpec>> {
        let (_, ev) = self.current()?;
        Ok(ev.projects.projects)
    }

    /// Project `name` of `projects.yaml`.
    pub fn get_project(&self, name: &str) -> Result<ProjectSpec> {
        let (_, ev) = self.current()?;
        ev.projects
            .get(name)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("no project {name:?}")))
    }

    fn skill_summary(ev: &Evaluated, name: &str, text: &str) -> SkillSummary {
        SkillSummary {
            name: name.to_owned(),
            file: ConfigFile::Skill(name.to_owned()).rel_path(),
            description: skill_description(text),
            referenced_by: ev.skill_referrers(name),
        }
    }

    /// Skill names available to a manager, without copying installed instructions.
    pub fn skill_names(&self) -> Result<Vec<String>> {
        let state = self.read_state()?;
        Ok(state
            .skills
            .keys()
            .chain(state.installed().keys())
            .cloned()
            .collect())
    }

    /// Installed editor choices. Listing does not read Markdown or create snapshots.
    pub fn installed_skills(&self) -> Result<Vec<crate::InstalledSkill>> {
        let (state, ev) = self.current()?;
        Ok(state
            .installed()
            .iter()
            .map(|(name, skill)| {
                let used = ev.skill_referrers(name);
                crate::InstalledSkill {
                    source: skill.source,
                    name: name.clone(),
                    bytes: skill.bytes,
                    used_by: used,
                }
            })
            .collect())
    }

    /// Preview an installed skill in the owner editor.
    pub fn installed_skill(&self, name: &str) -> Result<Option<String>> {
        let state = self.read_state()?;
        state.installed().get(name).map(|s| s.text()).transpose()
    }

    /// Every skill (`skills/<name>/SKILL.md`).
    pub fn list_skills(&self) -> Result<Vec<SkillSummary>> {
        let (state, ev) = self.current()?;
        Ok(state
            .skills
            .iter()
            .map(|(n, t)| Self::skill_summary(&ev, n, t))
            .collect())
    }

    /// Skill `name`.
    pub fn get_skill(&self, name: &str) -> Result<SkillDocument> {
        files::check_name("skill", name)?;
        let (state, ev) = self.current()?;
        let text = state
            .skills
            .get(name)
            .ok_or_else(|| Error::not_found(format!("no skill {name:?}")))?;
        Ok(SkillDocument {
            summary: Self::skill_summary(&ev, name, text),
            content: text.clone(),
        })
    }

    /// The model profiles plans may name (from the service configuration).
    pub fn list_profiles(&self) -> Vec<ProfileInfo> {
        self.config()
            .profiles
            .iter()
            .map(|(n, p)| ProfileInfo {
                name: n.clone(),
                provider: p.provider.clone(),
                model: p.model.clone(),
                effort: p.effort.clone(),
            })
            .collect()
    }

    /// The authoring guide with the built-in plans as examples.
    pub fn guide() -> String {
        accord_plan::guide_with_examples()
    }

    /// The JSON Schemas of plan, selector and projects files.
    pub fn schemas() -> Schemas {
        Schemas {
            plan: accord_plan::PLAN_SCHEMA,
            selector: accord_plan::SELECTOR_SCHEMA,
            projects: accord_plan::PROJECTS_SCHEMA,
        }
    }

    /// The YAML of built-in plan `name`, if there is one.
    pub fn builtin_plan(name: &str) -> Option<&'static str> {
        builtin::builtin_yaml(name)
    }
}

/// A context that knows nothing (parse-only uses).
struct NoCtx;

impl accord_plan::ValidationContext for NoCtx {
    fn profile_exists(&self, _: &str) -> Option<String> {
        None
    }
    fn skill_exists(&self, _: &str) -> bool {
        false
    }
}
