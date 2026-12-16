//! Where the engine gets plans from, and how a resolved plan maps onto
//! jobs, personas and agents.
//!
//! The engine reads the plan configuration through [`PlanSource`]: the
//! built-in [`StaticPlanSource`] (built-in plans, the default selector, no
//! projects) unless the service installs another one (the configuration
//! repository, `accord_config::ConfigRepo`). An objective's resolved plan is
//! stored on the objective when it is chosen and read only from there
//! afterwards, so later configuration edits never change a running
//! objective.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use accord_core::record::{Objective, ObjectivePlan};
use accord_core::{Config, Error, JobKind, Persona, Result};
use accord_plan::{
    ConfigContext, PhaseKind, PlanLibrary, ProjectsSpec, ResolvedAgent, ResolvedPhase,
    ResolvedPlan, SelectorSpec,
};

/// The plan configuration at one point in time.
#[derive(Debug, Clone)]
pub struct PlanSnapshot {
    /// The configuration repository commit (empty for the built-in
    /// configuration).
    pub commit: String,
    /// Built-in and user plans.
    pub library: PlanLibrary,
    /// The selector.
    pub selector: SelectorSpec,
    /// Projects, if any.
    pub projects: Option<ProjectsSpec>,
    /// The configuration directory (skills live under `skills/`); `None`
    /// for the built-in configuration.
    pub config_dir: Option<PathBuf>,
}

/// A plan file change the user agreed to ("add and save to the plan" on an
/// interface request).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavePlan {
    /// SHA-256 of the plan text before amendment.
    pub expected: String,
    /// The plan name (`plans/<name>.yaml`).
    pub name: String,
    /// The new YAML.
    pub yaml: String,
    /// Who agreed: the user's channel (`user`, `app`, `web_editor`, `cli`).
    pub actor: String,
    /// Verified credential. Absent in journals written before credential auditing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// Why: names the objective and the requesting agent.
    pub message: String,
}

/// Supplies plan configuration. Reads during report validation should be quick.
/// Plan writes run outside the SQLite writer and must tolerate replay.
pub trait PlanSource: Send + Sync {
    /// The current plan configuration.
    fn loaded(&self) -> Result<PlanSnapshot>;

    /// The YAML text of plan `name` at configuration commit `commit`
    /// (empty, or the current commit: now); `None` when there is none. The
    /// default reads the current library and knows no other commit.
    fn plan_text(&self, name: &str, commit: &str) -> Result<Option<String>> {
        let snap = self.loaded()?;
        if !commit.is_empty() && commit != snap.commit {
            return Ok(None);
        }
        Ok(snap.library.entry(name).map(|e| e.yaml.clone()))
    }

    /// Names only. Skill bodies are loaded after a manager selection.
    fn skill_choices(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Store the job's dynamic subset separately from the plan's required list.
    fn pin_selection(&self, _names: &[String], commit: &str) -> Result<String> {
        Ok(commit.to_owned())
    }

    /// Pin any installed skills when a plan is selected.
    fn pin_skills(&self, _plan: &accord_plan::ResolvedPlan, commit: &str) -> Result<String> {
        Ok(commit.to_owned())
    }

    /// The original skill for this objective, if this source has Git history.
    fn skill_at(&self, _name: &str, _commit: &str) -> Result<Option<String>> {
        Ok(None)
    }

    /// Commits a plan file; returns the new configuration commit. The
    /// engine never writes plan files itself. The default cannot save.
    fn save_plan(&self, req: &SavePlan) -> Result<String> {
        let _ = req;
        Err(Error::gate(
            "this service's plan source cannot save plans (no configuration repository)",
        ))
    }
}

/// A fixed plan configuration: by default the built-in plans (validated
/// against the service config), the default selector and no projects.
/// Replaceable at run time with [`StaticPlanSource::set`] (tests).
pub struct StaticPlanSource {
    snap: RwLock<PlanSnapshot>,
    /// Plans saved through [`PlanSource::save_plan`], with the commit each
    /// produced, in order.
    saved: RwLock<Vec<(String, SavePlan)>>,
}

impl StaticPlanSource {
    /// The built-in configuration for `cfg`.
    pub fn builtin(cfg: &Config) -> StaticPlanSource {
        StaticPlanSource::new(PlanSnapshot {
            commit: String::new(),
            library: PlanLibrary::builtin(&ConfigContext {
                config: cfg,
                config_dir: None,
            }),
            selector: SelectorSpec::default(),
            projects: None,
            config_dir: None,
        })
    }

    /// A source serving `snap`.
    pub fn new(snap: PlanSnapshot) -> StaticPlanSource {
        StaticPlanSource {
            snap: RwLock::new(snap),
            saved: RwLock::new(Vec::new()),
        }
    }

    /// The plans saved so far, with the commit each produced (tests).
    pub fn saved(&self) -> Vec<(String, SavePlan)> {
        self.saved
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the configuration served.
    pub fn set(&self, snap: PlanSnapshot) {
        *self.snap.write().unwrap_or_else(PoisonError::into_inner) = snap;
    }

    /// Changes the configuration served in place.
    pub fn update(&self, f: impl FnOnce(&mut PlanSnapshot)) {
        f(&mut self.snap.write().unwrap_or_else(PoisonError::into_inner));
    }
}

impl PlanSource for StaticPlanSource {
    fn loaded(&self) -> Result<PlanSnapshot> {
        Ok(self
            .snap
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    /// The current library's text, or the text a recorded save produced at
    /// `commit`.
    fn plan_text(&self, name: &str, commit: &str) -> Result<Option<String>> {
        let snap = self.loaded()?;
        if commit.is_empty() || commit == snap.commit {
            return Ok(snap.library.entry(name).map(|e| e.yaml.clone()));
        }
        Ok(self
            .saved()
            .into_iter()
            .rev()
            .find(|(c, s)| c == commit && s.name == name)
            .map(|(_, s)| s.yaml))
    }

    /// Records the save and serves the plan from now on (validated
    /// leniently: any profile and skill name is accepted), under a new
    /// commit `static-<n>`.
    fn save_plan(&self, req: &SavePlan) -> Result<String> {
        let lenient = accord_plan::FnContext {
            profile: |_: &str| Some(String::new()),
            skill: |_: &str| true,
        };
        let builtin = self
            .loaded()?
            .library
            .entry(&req.name)
            .is_some_and(accord_plan::PlanEntry::is_builtin);
        let entry = accord_plan::PlanEntry::from_yaml(
            &req.name,
            accord_plan::PlanOrigin::User {
                path: PathBuf::from(format!("plans/{}.yaml", req.name)),
                overrides_builtin: builtin,
            },
            req.yaml.clone(),
            &lenient,
        );
        if !entry.problems.is_empty() {
            let msgs: Vec<String> = entry.problems.iter().map(|p| p.to_string()).collect();
            return Err(Error::invalid(format!(
                "plan {} is invalid: {}",
                req.name,
                msgs.join("; ")
            )));
        }
        let mut saved = self.saved.write().unwrap_or_else(PoisonError::into_inner);
        if let Some((commit, _)) = saved.iter().find(|(_, prior)| prior == req) {
            return Ok(commit.clone());
        }
        let commit = format!("static-{}", saved.len() + 1);
        let mut snap = self.snap.write().unwrap_or_else(PoisonError::into_inner);
        if snap
            .library
            .entry(&req.name)
            .map(|e| accord_core::ids::sha256_hex(&e.yaml))
            .unwrap_or_default()
            != req.expected
        {
            return Err(Error::conflict("plan changed; review the latest version"));
        }
        snap.library.insert(entry);
        snap.commit.clone_from(&commit);
        saved.push((commit.clone(), req.clone()));
        Ok(commit)
    }
}

impl PlanSource for accord_config::ConfigRepo {
    fn skill_choices(&self) -> Result<Vec<String>> {
        self.skill_names()
    }

    fn pin_selection(&self, names: &[String], commit: &str) -> Result<String> {
        self.pin_skills(commit, &names.iter().map(String::as_str).collect())
    }

    fn pin_skills(&self, plan: &accord_plan::ResolvedPlan, commit: &str) -> Result<String> {
        let agents = plan
            .phases
            .iter()
            .flat_map(|p| std::iter::once(&p.author).chain(p.check.as_ref().map(|c| &c.agent)))
            .chain(plan.manager.agent.as_ref());
        let names = agents
            .flat_map(|a| a.skills.iter().map(String::as_str))
            .collect();
        self.pin_skills(commit, &names)
    }

    fn loaded(&self) -> Result<PlanSnapshot> {
        let l = accord_config::ConfigRepo::loaded(self)?;
        Ok(PlanSnapshot {
            commit: l.commit,
            library: l.library,
            selector: l.selector,
            projects: Some(l.projects),
            config_dir: Some(self.root().to_path_buf()),
        })
    }

    /// The plan file at `commit` (a built-in plan's text when the file did
    /// not exist there); the current library entry for an empty commit.
    fn plan_text(&self, name: &str, commit: &str) -> Result<Option<String>> {
        if commit.is_empty() {
            return Ok(accord_config::ConfigRepo::get_plan(self, name)
                .ok()
                .map(|d| d.yaml));
        }
        match self.show(commit, &format!("plans/{name}.yaml")) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.code == accord_core::Code::NotFound => {
                Ok(accord_config::ConfigRepo::builtin_plan(name).map(str::to_owned))
            }
            Err(e) => Err(e),
        }
    }

    fn skill_at(&self, name: &str, commit: &str) -> Result<Option<String>> {
        self.show(commit, &format!("skills/{name}/SKILL.md"))
            .map(Some)
    }

    /// Commits `plans/<name>.yaml` as the user's channel, with the message
    /// in the commit body.
    fn save_plan(&self, req: &SavePlan) -> Result<String> {
        let actor = accord_config::Actor::parse(&req.actor).unwrap_or(accord_config::Actor::User);
        let mut by = accord_config::ChangeBy::new(actor).with_message(req.message.clone());
        by.credential.clone_from(&req.credential);
        let path = format!("plans/{}.yaml", req.name);
        // A crash may have happened after git commit but before the receipt.
        // Reconcile by proposal identity AND exact bytes, not by name alone.
        if let Some(c) = self.history(Some(&path), 1)?.first()
            && c.credential == req.credential
            && c.message.split_once("\n\n").map(|(_, body)| body)
                == by.sanitized_message().as_deref()
            && self.show(&c.id, &path)? == req.yaml
        {
            return Ok(c.id.clone());
        }
        let c = accord_config::ConfigRepo::save_plan_checked(
            self,
            &req.name,
            &req.yaml,
            &by,
            Some(&req.expected),
        )?;
        Ok(c.commit)
    }
}

impl<T: PlanSource + ?Sized> PlanSource for Arc<T> {
    fn skill_choices(&self) -> Result<Vec<String>> {
        (**self).skill_choices()
    }
    fn pin_selection(&self, names: &[String], commit: &str) -> Result<String> {
        (**self).pin_selection(names, commit)
    }
    fn pin_skills(&self, plan: &accord_plan::ResolvedPlan, commit: &str) -> Result<String> {
        (**self).pin_skills(plan, commit)
    }
    fn skill_at(&self, name: &str, commit: &str) -> Result<Option<String>> {
        (**self).skill_at(name, commit)
    }
    fn loaded(&self) -> Result<PlanSnapshot> {
        (**self).loaded()
    }
    fn plan_text(&self, name: &str, commit: &str) -> Result<Option<String>> {
        (**self).plan_text(name, commit)
    }
    fn save_plan(&self, req: &SavePlan) -> Result<String> {
        (**self).save_plan(req)
    }
}

/// The plan an objective runs: its stored plan; `None` while a selection is
/// pending; the built-in default for objectives created before plans.
pub fn objective_plan(od: &Objective, legacy: &ResolvedPlan) -> Result<Option<ResolvedPlan>> {
    if let Some(p) = &od.plan {
        return decode(p).map(Some);
    }
    if od.selection.is_some() {
        return Ok(None);
    }
    Ok(Some(legacy.clone()))
}

/// Decodes a stored plan.
pub fn decode(p: &ObjectivePlan) -> Result<ResolvedPlan> {
    serde_json::from_value(p.resolved.clone())
        .map_err(|e| Error::internal(format!("objective plan: {e}")))
}

/// The phase kind and role (checker or author) a job kind runs for a
/// built-in phase; `None` for `select` and the custom job kinds (their
/// phase is named by the job's input, see [`job_phase_id`]).
pub const fn job_role(kind: JobKind) -> Option<(PhaseKind, bool)> {
    Some(match kind {
        JobKind::Research => (PhaseKind::Research, false),
        JobKind::Design => (PhaseKind::Design, false),
        JobKind::Challenge => (PhaseKind::Design, true),
        JobKind::Plan => (PhaseKind::Breakdown, false),
        JobKind::PlanCheck => (PhaseKind::Breakdown, true),
        JobKind::Implement => (PhaseKind::Implement, false),
        JobKind::Review => (PhaseKind::Implement, true),
        JobKind::Integrate => (PhaseKind::Integrate, false),
        JobKind::Verify => (PhaseKind::Verify, false),
        JobKind::Select
        | JobKind::Custom
        | JobKind::CustomCheck
        | JobKind::Supply
        | JobKind::Consult
        | JobKind::Manage => {
            return None;
        }
    })
}

/// Whether jobs of `kind` check an author's result.
pub const fn is_checker(kind: JobKind) -> bool {
    matches!(
        kind,
        JobKind::Challenge | JobKind::PlanCheck | JobKind::Review | JobKind::CustomCheck
    )
}

/// The input key naming the custom phase a job belongs to: always set for
/// `custom` / `custom_check` jobs, and for the implement and review jobs of
/// tasks of custom `changes` phases.
pub const PHASE_INPUT: &str = "phase";

/// The custom phase id a job's input names, if any.
pub fn job_phase_id(input: Option<&serde_json::Value>) -> Option<&str> {
    input
        .and_then(|v| v.get(PHASE_INPUT))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The persona of a phase role: the built-in kind's, else (custom kinds)
/// author / checker for documents and implementer / reviewer for changes.
pub fn phase_persona(phase: &ResolvedPhase, checker: bool) -> Option<Persona> {
    if let Some(k) = phase.kind.builtin() {
        return persona_of(k, checker);
    }
    Some(match (phase.is_changes(), checker) {
        (true, false) => Persona::Implementer,
        (true, true) => Persona::Reviewer,
        (false, false) => Persona::Author,
        (false, true) => Persona::Checker,
    })
}

/// The agent of a phase role, if present (a checker needs a check).
pub fn phase_agent(phase: &ResolvedPhase, checker: bool) -> Option<&ResolvedAgent> {
    if checker {
        phase.check.as_ref().map(|c| &c.agent)
    } else {
        Some(&phase.author)
    }
}

/// The persona of a phase role (built-in kinds).
pub fn persona_of(kind: PhaseKind, checker: bool) -> Option<Persona> {
    Persona::of_role(kind.as_str(), checker)
}

/// The built-in phase role a persona plays (the inverse of
/// [`persona_of`]; the architect is the design author).
pub const fn role_of(per: Persona) -> Option<(PhaseKind, bool)> {
    Some(match per {
        Persona::Researcher => (PhaseKind::Research, false),
        Persona::Architect => (PhaseKind::Design, false),
        Persona::Challenger => (PhaseKind::Design, true),
        Persona::Planner => (PhaseKind::Breakdown, false),
        Persona::Implementer => (PhaseKind::Implement, false),
        Persona::Reviewer => (PhaseKind::Implement, true),
        Persona::Integrator => (PhaseKind::Integrate, false),
        Persona::Tester => (PhaseKind::Verify, false),
        _ => return None,
    })
}

/// The agent of a built-in phase role, if the phase (and, for a checker,
/// its check) is present.
pub fn agent_of(plan: &ResolvedPlan, kind: PhaseKind, checker: bool) -> Option<&ResolvedAgent> {
    phase_agent(plan.phase(kind)?, checker)
}

/// The phase a job of `kind` belongs to: the custom phase `phase` names
/// (custom jobs, and the jobs of a custom `changes` phase's tasks), else
/// the built-in phase of the kind.
pub fn job_phase<'p>(
    plan: &'p ResolvedPlan,
    kind: JobKind,
    phase: Option<&str>,
) -> Option<&'p ResolvedPhase> {
    match phase {
        Some(id) => {
            let p = plan.phase_by_id(id)?;
            let fits = match kind {
                JobKind::Custom | JobKind::CustomCheck => p.is_document(),
                JobKind::Implement | JobKind::Review => p.is_changes(),
                // A supply job names the (any) phase whose author supplies;
                // a consult job the phase whose author is consulted.
                JobKind::Supply | JobKind::Consult => true,
                _ => false,
            };
            fits.then_some(p)
        }
        None => plan.phase(job_role(kind)?.0),
    }
}

/// The persona that runs a job of `kind` in `phase`: the kind's, except
/// for `supply` and `consult`, which run as the phase author's persona.
pub fn job_persona(kind: JobKind, phase: &ResolvedPhase) -> Option<Persona> {
    if matches!(kind, JobKind::Supply | JobKind::Consult) {
        phase_persona(phase, false)
    } else {
        Some(kind.persona())
    }
}

/// The agent a job of `kind` runs (see [`job_phase`] for `phase`).
pub fn job_agent<'p>(
    plan: &'p ResolvedPlan,
    kind: JobKind,
    phase: Option<&str>,
) -> Option<&'p ResolvedAgent> {
    phase_agent(job_phase(plan, kind, phase)?, is_checker(kind))
}
