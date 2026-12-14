//! The persona manager: role assignment, model selection and attempt
//! tokens.
//!
//! * Role assignment: the objective's resolved plan names, for each phase
//!   role, the agent and its profile choice at the resolved difficulty —
//!   one profile, a list (a deterministic pick seeded by sha256 of
//!   objective/persona/subject, so a replay chooses the same), or `ask` (a
//!   `manual_model` question; the answer's option key is the profile). The
//!   persona follows from the phase kind and the role (author or checker).
//! * Provider independence: a checker whose phase check sets
//!   `independent_provider` runs on a provider other than the author's,
//!   unless `allow_same_provider`. When no profile satisfies it the
//!   objective is blocked with reason
//!   [`no_independent_provider`](crate::REASON_NO_INDEPENDENT_PROVIDER).
//! * Persistence: an active assignment for (persona, subject, agent) is
//!   reused across rounds and retries; the tester gets a fresh assignment
//!   for every verify job.
//! * Attempt tokens: [`issue_attempt_token`] (called by the scheduler when
//!   it claims a job) stores sha256 of a fresh random token on the attempt;
//!   [`revoke_attempt_token`] clears it when the attempt ends, so a token is
//!   valid exactly while its attempt runs.

use accord_board::Board;
use accord_core::config::Config;
use accord_core::record::{Escalation, Question, QuestionOption};
use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Error, EventType, JobKind, Persona, Result,
    ids,
};
use accord_plan::{PhaseKind, ResolvedProfile};
use accord_store::WriteTx;
use sha2::{Digest, Sha256};

use crate::REASON_NO_INDEPENDENT_PROVIDER;
use crate::wtx::{COORDINATOR, Wtx};

/// The outcome of looking for (or making) an assignment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AsgStatus {
    /// Ready to run.
    Ready(Box<Assignment>),
    /// No eligible profile (the objective is blocked; reason in `Wtx::blocked`).
    Blocked,
    /// A `manual_model` question was raised now.
    Asked,
    /// A `manual_model` question is already open.
    Waiting,
}

/// Who runs a job: the persona (derived from the phase kind and role), the
/// plan's agent name and its profile choice at the resolved difficulty.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Role {
    pub(crate) per: Persona,
    pub(crate) agent: String,
    pub(crate) profile: ResolvedProfile,
    /// The phase id and whether the role checks the author (`None`: the
    /// selector).
    pub(crate) phase: Option<(String, bool)>,
}

/// The profiles a role may run on: the plan's candidates that exist in
/// the config (all profiles for `ask`), filtered by provider independence
/// from `exclude` (relaxed by `allow_same_provider`).
pub fn candidate_profiles(
    cfg: &Config,
    per: Persona,
    choice: &ResolvedProfile,
    exclude: &str,
) -> std::result::Result<Vec<String>, String> {
    let none = || format!("no_profile_configured_for_{per}");
    let names: Vec<String> = match choice {
        ResolvedProfile::Ask => cfg.profiles.keys().cloned().collect(),
        other => other.candidates().to_vec(),
    };
    let mut valid = Vec::new();
    let mut indep = Vec::new();
    for name in names {
        let Some(p) = cfg.profiles.get(&name) else {
            continue;
        };
        if exclude.is_empty() || p.provider != exclude {
            indep.push(name.clone());
        }
        valid.push(name);
    }
    if valid.is_empty() {
        return Err(none());
    }
    if indep.is_empty() {
        if cfg.allow_same_provider {
            return Ok(valid);
        }
        return Err(REASON_NO_INDEPENDENT_PROVIDER.to_owned());
    }
    Ok(indep)
}

/// The deterministic pick among `profiles`, seeded by objective, persona
/// and subject (one profile: that one).
pub fn choose_profile(
    profiles: &[String],
    objective_id: &str,
    per: Persona,
    subject: &str,
) -> String {
    let first = || profiles.first().cloned().unwrap_or_default();
    if profiles.len() <= 1 {
        return first();
    }
    let sum = Sha256::digest(format!("{objective_id}/{per}/{subject}").as_bytes());
    let mut seed = [0u8; 8];
    seed.copy_from_slice(&sum[..8]);
    let r = u64::from_be_bytes(seed);
    let n = u64::try_from(profiles.len()).unwrap_or(1);
    let i = usize::try_from(r % n).unwrap_or(0);
    profiles.get(i).cloned().unwrap_or_else(first)
}

/// The subject of a `manual_model` question: `<persona>/<subject>`, plus
/// `/<agent>` when the agent's name differs from the persona's.
pub(crate) fn manual_subject(per: Persona, subject: &str, agent: &str) -> String {
    if agent.is_empty() || agent == per.as_str() {
        format!("{per}/{subject}")
    } else {
        format!("{per}/{subject}/{agent}")
    }
}

/// Parses a `manual_model` subject into persona, subject and agent.
pub(crate) fn parse_manual_subject(s: &str) -> Option<(Persona, String, String)> {
    let mut it = s.splitn(3, '/');
    let per: Persona = it.next()?.parse().ok()?;
    let subject = it.next()?.to_owned();
    let agent = it
        .next()
        .map_or_else(|| per.as_str().to_owned(), str::to_owned);
    Some((per, subject, agent))
}

/// Issues a fresh bearer token to a running attempt (only its hash is
/// stored).
pub fn issue_attempt_token(tx: &mut WriteTx<'_>, attempt_id: &str) -> Result<String> {
    let mut at = tx.get_attempt(attempt_id)?;
    if at.state != AttemptState::Running {
        return Err(Error::conflict(format!(
            "attempt {attempt_id} is {}; tokens are issued to running attempts only",
            at.state
        )));
    }
    let token = ids::new_token();
    at.token_hash = ids::token_hash(&token);
    tx.update_attempt(&at)?;
    Ok(token)
}

/// Revokes an attempt's token (the caller writes the attempt).
pub fn revoke_attempt_token(at: &mut Attempt) {
    at.token_hash.clear();
}

impl Wtx<'_, '_> {
    /// The role that runs jobs of `kind` under the objective's plan (for
    /// custom phases' jobs, the phase `phase` names); `None` when the plan
    /// has no such role (or is still being selected).
    pub(crate) fn role_for(&self, b: &Board, kind: JobKind, phase: Option<&str>) -> Option<Role> {
        if kind == JobKind::Select {
            let sel = b.objective_data().selection.as_ref()?;
            let profile = sel
                .selector_profile
                .as_ref()
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or(ResolvedProfile::Fixed("claude".into()));
            return Some(Role {
                per: Persona::Selector,
                agent: "selector".into(),
                profile,
                phase: None,
            });
        }
        let plan = b.plan()?;
        if kind == JobKind::Manage {
            let m = &plan.manager;
            let agent = m.agent.as_ref().filter(|_| m.enabled)?;
            return Some(Role {
                per: Persona::Manager,
                agent: agent.name.clone(),
                profile: agent.profile.clone(),
                phase: None,
            });
        }
        let ph = crate::plan::job_phase(plan, kind, phase)?;
        let checker = crate::plan::is_checker(kind);
        let agent = crate::plan::phase_agent(ph, checker)?;
        Some(Role {
            per: crate::plan::job_persona(kind, ph)?,
            agent: agent.name.clone(),
            profile: agent.profile.clone(),
            phase: Some((ph.id.clone(), checker)),
        })
    }

    /// The role of `per` running as `agent` under the objective's plan
    /// (any agent of the persona when `agent` is the persona's name).
    pub(crate) fn role_by_persona(&self, b: &Board, per: Persona, agent: &str) -> Option<Role> {
        if per == Persona::Selector {
            return self.role_for(b, JobKind::Select, None);
        }
        let plan = b.plan()?;
        let mut fallback = None;
        for p in &plan.phases {
            for checker in [false, true] {
                if crate::plan::phase_persona(p, checker) != Some(per) {
                    continue;
                }
                let Some(a) = crate::plan::phase_agent(p, checker) else {
                    continue;
                };
                let role = Role {
                    per,
                    agent: a.name.clone(),
                    profile: a.profile.clone(),
                    phase: Some((p.id.clone(), checker)),
                };
                if a.name == agent {
                    return Some(role);
                }
                fallback.get_or_insert(role);
            }
        }
        fallback.filter(|_| agent == per.as_str())
    }

    /// The provider the role must not use (the author's, when the phase's
    /// check requires an independent provider), or empty.
    pub(crate) fn exclusion(&self, b: &Board, role: &Role, subject: &str) -> String {
        let Some((phase_id, true)) = &role.phase else {
            return String::new();
        };
        let Some(phase) = b.plan().and_then(|p| p.phase_by_id(phase_id)) else {
            return String::new();
        };
        let independent = phase.check.as_ref().is_some_and(|c| c.independent_provider);
        if !independent {
            return String::new();
        }
        if phase.is_document() {
            return self
                .active_assignment(b, Persona::Author, subject, None)
                .map(|a| a.provider)
                .unwrap_or_default();
        }
        if phase.is_changes() {
            return self
                .active_assignment(b, Persona::Implementer, subject, None)
                .map(|a| a.provider)
                .unwrap_or_default();
        }
        match phase.kind.builtin() {
            Some(PhaseKind::Design) => {
                if let Some(a) = self.active_assignment(b, Persona::Architect, &self.obj_id, None) {
                    return a.provider;
                }
                if let Some(lb) = b.latest_baseline() {
                    for a in b.approvals_for(&lb.rec.id) {
                        if a.data.persona == Persona::Architect && !a.data.provider.is_empty() {
                            return a.data.provider.clone();
                        }
                    }
                }
                String::new()
            }
            Some(PhaseKind::Breakdown) => self
                .active_assignment(b, Persona::Planner, &self.obj_id, None)
                .map(|a| a.provider)
                .unwrap_or_default(),
            Some(PhaseKind::Implement) => self
                .active_assignment(b, Persona::Implementer, subject, None)
                .map(|a| a.provider)
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// The newest active assignment for (`per`, `subject`) running as
    /// `agent` (any agent when `None`; assignments made before plans match
    /// every agent).
    pub(crate) fn active_assignment(
        &self,
        _b: &Board,
        per: Persona,
        subject: &str,
        agent: Option<&str>,
    ) -> Option<Assignment> {
        self.tx
            .list_assignments(&self.obj_id)
            .ok()?
            .into_iter()
            .filter(|a| {
                a.persona == per
                    && a.subject_id == subject
                    && a.state == AssignmentState::Active
                    && agent.is_none_or(|n| a.agent.is_empty() || a.agent == n)
            })
            .max_by(|x, y| {
                x.created_at
                    .cmp(&y.created_at)
                    .then_with(|| x.id.cmp(&y.id))
            })
    }

    /// The role's assignment for `subject`, made if needed.
    pub(crate) fn ensure_assignment(
        &mut self,
        b: &Board,
        role: &Role,
        subject: &str,
        exclude: &str,
    ) -> Result<AsgStatus> {
        if let Some(a) = self.active_assignment(b, role.per, subject, Some(&role.agent)) {
            return Ok(AsgStatus::Ready(Box::new(a)));
        }
        self.new_assignment(b, role, subject, exclude)
    }

    /// A fresh assignment for the role (testers always start fresh): earlier
    /// active ones for the subject are released.
    pub(crate) fn fresh_assignment(
        &mut self,
        b: &Board,
        role: &Role,
        subject: &str,
    ) -> Result<AsgStatus> {
        for mut a in self.tx.list_assignments(&self.obj_id)? {
            if a.persona == role.per
                && a.subject_id == subject
                && a.state == AssignmentState::Active
            {
                a.state = AssignmentState::Released;
                self.tx.update_assignment(&a)?;
            }
        }
        let exclude = self.exclusion(b, role, subject);
        self.new_assignment(b, role, subject, &exclude)
    }

    fn new_assignment(
        &mut self,
        b: &Board,
        role: &Role,
        subject: &str,
        exclude: &str,
    ) -> Result<AsgStatus> {
        let cfg = self.config()?;
        let per = role.per;
        let profiles = match candidate_profiles(&cfg, per, &role.profile, exclude) {
            Ok(p) => p,
            Err(reason) => {
                self.blocked = reason;
                return Ok(AsgStatus::Blocked);
            }
        };
        if role.profile == ResolvedProfile::Ask {
            let opts: Vec<QuestionOption> = profiles
                .iter()
                .map(|name| {
                    let p = cfg.profiles.get(name).cloned().unwrap_or_default();
                    let mut label = format!("{name} ({}", p.provider);
                    if !p.model.is_empty() {
                        label.push(' ');
                        label.push_str(&p.model);
                    }
                    label.push(')');
                    QuestionOption {
                        key: name.clone(),
                        label,
                        consequences: format!(
                            "The {} for {subject} runs on profile {name}.",
                            role.agent
                        ),
                    }
                })
                .collect();
            let recommendation = opts.first().map(|o| o.key.clone()).unwrap_or_default();
            let asked = self.escalate(
                b,
                Question {
                    title: format!("Choose a model for the {}", role.agent),
                    context: format!(
                        "The plan asks you to choose the {} ({per}) profile; work on {subject} waits for your choice.",
                        role.agent
                    ),
                    options: opts,
                    recommendation,
                    escalation: Some(Escalation::ManualModel),
                    subject_id: manual_subject(per, subject, &role.agent),
                    ..Default::default()
                },
            )?;
            return Ok(if asked {
                AsgStatus::Asked
            } else {
                AsgStatus::Waiting
            });
        }
        let profile = choose_profile(&profiles, &self.obj_id, per, subject);
        Ok(AsgStatus::Ready(Box::new(
            self.create_assignment(role, subject, &profile, exclude)?,
        )))
    }

    /// Creates an assignment of `role` for `subject` on `profile`, which
    /// must not use the `exclude`d provider (unless `allow_same_provider`).
    pub(crate) fn create_assignment(
        &mut self,
        role: &Role,
        subject: &str,
        profile: &str,
        exclude: &str,
    ) -> Result<Assignment> {
        let cfg = self.config()?;
        let per = role.per;
        let Some(p) = cfg.profiles.get(profile).cloned() else {
            return Err(Error::invalid(format!("unknown profile {profile:?}")));
        };
        if !cfg.allow_same_provider && !exclude.is_empty() && exclude == p.provider {
            return Err(Error::invalid(format!(
                "profile {profile} uses provider {exclude}; the {per} must use a different provider"
            )));
        }
        let n = self
            .tx
            .list_assignments(&self.obj_id)?
            .iter()
            .filter(|a| a.persona == per && a.subject_id == subject)
            .count();
        let id = ids::assignment_id(&self.obj_id, per, subject, u64::try_from(n).unwrap_or(0));
        let a = Assignment {
            id: id.clone(),
            objective_id: self.obj_id.clone(),
            persona: per,
            subject_id: subject.to_owned(),
            agent: role.agent.clone(),
            profile: profile.to_owned(),
            provider: p.provider.clone(),
            model: p.model.clone(),
            effort: p.effort.clone(),
            session_id: String::new(),
            state: AssignmentState::Active,
            attempts: 0,
            cost_usd: 0.0,
            created_at: self.now(),
        };
        self.tx.create_assignment(&a)?;
        let payload = crate::payload! {
            "assignment_id": id,
            "persona": per,
            "agent": role.agent,
            "subject_id": subject,
            "profile": profile,
            "provider": p.provider,
            "model": p.model,
        };
        self.event(
            EventType::AssignmentCreated,
            "",
            0,
            COORDINATOR,
            Some(payload),
        )?;
        Ok(a)
    }
}
