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

/// Supplies the plan configuration. Implementations are called inside a
/// write transaction, so they should be quick.
pub trait PlanSource: Send + Sync {
    /// The current plan configuration.
    fn loaded(&self) -> Result<PlanSnapshot>;
}

/// A fixed plan configuration: by default the built-in plans (validated
/// against the service config), the default selector and no projects.
/// Replaceable at run time with [`StaticPlanSource::set`] (tests).
pub struct StaticPlanSource {
    snap: RwLock<PlanSnapshot>,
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
        }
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
}

impl PlanSource for accord_config::ConfigRepo {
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
}

impl<T: PlanSource + ?Sized> PlanSource for Arc<T> {
    fn loaded(&self) -> Result<PlanSnapshot> {
        (**self).loaded()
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

/// The phase kind and role (checker or author) a job kind runs; `None` for
/// `select`.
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
        JobKind::Select => return None,
    })
}

/// The persona of a phase role.
pub fn persona_of(kind: PhaseKind, checker: bool) -> Option<Persona> {
    Persona::of_role(kind.as_str(), checker)
}

/// The phase role a persona plays (the inverse of [`persona_of`]; the
/// architect is the design author).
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

/// The agent of a phase role, if the phase (and, for a checker, its check)
/// is present.
pub fn agent_of(plan: &ResolvedPlan, kind: PhaseKind, checker: bool) -> Option<&ResolvedAgent> {
    let p = plan.phase(kind)?;
    if checker {
        p.check.as_ref().map(|c| &c.agent)
    } else {
        Some(&p.author)
    }
}

/// The agent a job kind runs.
pub fn job_agent(plan: &ResolvedPlan, kind: JobKind) -> Option<&ResolvedAgent> {
    let (k, checker) = job_role(kind)?;
    agent_of(plan, k, checker)
}

/// The phase a job kind belongs to.
pub fn job_phase(plan: &ResolvedPlan, kind: JobKind) -> Option<&ResolvedPhase> {
    plan.phase(job_role(kind)?.0)
}
