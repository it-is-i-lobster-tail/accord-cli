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
use accord_core::config::{Config, ProviderKind};
use accord_core::record::{Escalation, Question, QuestionOption};
use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Error, EventType, JobKind, Persona, Result,
    ids,
};
use accord_plan::{PhaseKind, ResolvedProfile};
use accord_store::{ReadTx, WriteTx};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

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

const FAMILY_PREFIX: &str = "engine.provider_kind.";

pub(crate) fn assignment_families(
    tx: &ReadTx<'_>,
    cfg: &Config,
    objective: &str,
    assignments: &[Assignment],
) -> Result<HashMap<String, ProviderKind>> {
    let stored = tx.assignment_meta(objective, FAMILY_PREFIX)?;
    let mut families = HashMap::new();
    let mut fingerprints = None;
    for a in assignments {
        let kind = if let Some(kind) = stored.get(&a.id) {
            kind.parse().ok()
        } else {
            // Pre-fix records have only a launch fingerprint. It attests the
            // adapter exactly when the complete original configuration matches.
            if fingerprints.is_none() {
                fingerprints = Some(tx.assignment_meta(objective, "engine.launch.")?);
            }
            fingerprints
                .as_ref()
                .and_then(|values| values.get(&a.id))
                .filter(|expected| launch_fingerprint(cfg, &a.profile).as_ref() == Ok(expected))
                .and_then(|_| cfg.providers.get(&a.provider))
                .map(|p| p.kind)
        };
        if let Some(kind) = kind {
            families.insert(a.id.clone(), kind);
        }
    }
    Ok(families)
}

/// A required independent checker must avoid this historical author.
#[derive(Default)]
pub(crate) enum Exclusion {
    #[default]
    None,
    Unknown,
    Author {
        name: String,
        kind: Option<ProviderKind>,
    },
}

impl Exclusion {
    pub(crate) fn from_assignment(b: &Board, a: &Assignment) -> Self {
        Self::Author {
            name: a.provider.clone(),
            kind: b.assignment_family(&a.id),
        }
    }

    /// Reviewable states are written by the submission itself. Use the
    /// assignment stamped on that revision, including released assignments.
    pub(crate) fn for_submission(b: &Board, rec: &accord_core::Record, persona: Persona) -> Self {
        let actor = rec.updated_by.parse::<accord_core::Actor>().ok();
        actor
            .filter(|a| a.persona == persona)
            .and_then(|a| b.assignment(&a.assignment_id))
            .filter(|a| a.persona == persona)
            .map_or(Self::Unknown, |a| Self::from_assignment(b, a))
    }

    pub(crate) fn allows(&self, name: &str, kind: Option<ProviderKind>) -> bool {
        match self {
            Self::None => true,
            Self::Unknown => false,
            Self::Author {
                name: author,
                kind: family,
            } => matches!((family, kind), (Some(a), Some(b))
                if *a != b || (b == ProviderKind::Script && author != name)),
        }
    }

    fn allows_configured(&self, cfg: &Config, name: &str) -> bool {
        self.allows(name, cfg.providers.get(name).map(|p| p.kind))
    }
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
    let author = if exclude.is_empty() {
        Exclusion::None
    } else {
        Exclusion::Author {
            name: exclude.to_owned(),
            kind: cfg.providers.get(exclude).map(|p| p.kind),
        }
    };
    eligible_profiles(cfg, per, choice, &author)
}

fn eligible_profiles(
    cfg: &Config,
    per: Persona,
    choice: &ResolvedProfile,
    exclude: &Exclusion,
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
        if exclude.allows_configured(cfg, &p.provider) {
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
    /// An explicit owner resume consumes a restore marker exactly once. Permit
    /// the new machine's launch settings after verifying the assignment's
    /// original identity in the same transaction. Routine resumes keep their
    /// existing fingerprints.
    pub(crate) fn resume_restored_assignments(&mut self) -> Result<()> {
        let marker = format!("engine.restored.{}", self.obj_id);
        if self.tx.get_meta(&marker)?.is_none() {
            return Ok(());
        }
        if self.actor.persona != Persona::User {
            return Err(Error::forbidden(
                "only the owner may resume a restored objective",
            ));
        }
        let cfg = self.config()?;
        let assignments = self.tx.list_assignments(&self.obj_id)?;
        let families = assignment_families(self.rtx(), &cfg, &self.obj_id, &assignments)?;
        for mut a in assignments {
            // A previously released assignment may be reactivated by a retry.
            // No resumed worker may open a session from the original machine.
            if !a.session_id.is_empty() {
                a.session_id.clear();
                self.tx.update_assignment(&a)?;
            }
            if a.state != AssignmentState::Active {
                continue;
            }
            let mismatch = || {
                Error::gate(format!(
                    "cannot resume restored assignment {}: configure its original profile {:?}, provider family, model and effort",
                    a.id, a.profile
                ))
            };
            let kind = families.get(&a.id).ok_or_else(mismatch)?;
            if cfg.providers.get(&a.provider).map(|p| &p.kind) != Some(kind)
                || cfg.profiles.get(&a.profile).is_none_or(|p| {
                    p.provider != a.provider || p.model != a.model || p.effort != a.effort
                })
            {
                return Err(mismatch());
            }
            // Retain a verified pre-family fingerprint's provenance before
            // replacing it with the local launch configuration.
            self.tx
                .set_meta(&format!("{FAMILY_PREFIX}{}", a.id), kind.as_str())?;
            self.tx.set_meta(
                &format!("engine.launch.{}", a.id),
                &launch_fingerprint(&cfg, &a.profile)?,
            )?;
        }
        self.tx.remove_meta(&marker)?;
        Ok(())
    }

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
    pub(crate) fn exclusion(&self, b: &Board, role: &Role, subject: &str) -> Exclusion {
        let Some((phase_id, true)) = &role.phase else {
            return Exclusion::default();
        };
        let Some(phase) = b.plan().and_then(|p| p.phase_by_id(phase_id)) else {
            return Exclusion::default();
        };
        if !phase.check.as_ref().is_some_and(|c| c.independent_provider) {
            return Exclusion::default();
        }
        let (persona, rec) = if phase.is_document() {
            (
                Persona::Author,
                b.output_for_phase(phase_id).map(|o| &o.rec),
            )
        } else if phase.is_changes() || phase.kind.builtin() == Some(PhaseKind::Implement) {
            // Manual reviewer selection can precede the first submission.
            let task = b.task_by_id(subject);
            if task.is_some_and(|t| t.state != accord_core::record::TaskState::InReview) {
                return self
                    .active_assignment(b, Persona::Implementer, subject, None)
                    .map_or(Exclusion::Unknown, |a| Exclusion::from_assignment(b, &a));
            }
            (Persona::Implementer, task.map(|t| &t.rec))
        } else {
            match phase.kind.builtin() {
                Some(PhaseKind::Design) => {
                    (Persona::Architect, b.latest_baseline().map(|bl| &bl.rec))
                }
                Some(PhaseKind::Breakdown) => (Persona::Planner, b.latest_plan().map(|p| &p.rec)),
                _ => return Exclusion::default(),
            }
        };
        rec.map_or(Exclusion::Unknown, |rec| {
            Exclusion::for_submission(b, rec, persona)
        })
    }

    pub(crate) fn task_author_exclusion(
        &self,
        b: &Board,
        author: &Assignment,
    ) -> Result<Exclusion> {
        // The implementer can be created in this very transaction immediately
        // before its reviewer. Its metadata is already present in the store.
        let kind = match b.assignment_family(&author.id) {
            Some(kind) => Some(kind),
            None => self
                .tx
                .get_meta(&format!("{FAMILY_PREFIX}{}", author.id))?
                .and_then(|v| v.parse().ok()),
        };
        Ok(Exclusion::Author {
            name: author.provider.clone(),
            kind,
        })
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
        exclude: &Exclusion,
    ) -> Result<AsgStatus> {
        if let Some(mut a) = self.active_assignment(b, role.per, subject, Some(&role.agent)) {
            let cfg = self.config()?;
            if crate::workflow::planning::assignment_fits(&a, role)
                && (cfg.allow_same_provider
                    || exclude.allows(&a.provider, b.assignment_family(&a.id)))
            {
                return Ok(AsgStatus::Ready(Box::new(a)));
            }
            a.state = AssignmentState::Released;
            self.tx.update_assignment(&a)?;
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
        exclude: &Exclusion,
    ) -> Result<AsgStatus> {
        let cfg = self.config()?;
        let per = role.per;
        let profiles = match eligible_profiles(&cfg, per, &role.profile, exclude) {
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
        exclude: &Exclusion,
    ) -> Result<Assignment> {
        let cfg = self.config()?;
        let per = role.per;
        let Some(p) = cfg.profiles.get(profile).cloned() else {
            return Err(Error::invalid(format!("unknown profile {profile:?}")));
        };
        if !cfg.allow_same_provider && !exclude.allows_configured(&cfg, &p.provider) {
            return Err(Error::invalid(format!(
                "the {per} on profile {profile} must use a provider independent of the submission author"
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
        let kind = cfg
            .providers
            .get(&a.provider)
            .ok_or_else(|| Error::invalid(format!("unknown provider {:?}", a.provider)))?
            .kind;
        self.tx.create_assignment(&a)?;
        self.tx
            .set_meta(&format!("{FAMILY_PREFIX}{id}"), kind.as_str())?;
        let fingerprint = launch_fingerprint(&cfg, profile)?;
        self.tx
            .set_meta(&format!("engine.launch.{id}"), &fingerprint)?;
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

/// Hash the exact adapter, profile, arguments and configured environment.
/// Keep secrets out of assignment history and invalidate changed launch inputs.
pub fn launch_fingerprint(cfg: &accord_core::Config, name: &str) -> Result<String> {
    let profile = cfg
        .profiles
        .get(name)
        .ok_or_else(|| Error::invalid("unknown profile"))?;
    let bytes = serde_json::to_vec(&(profile, cfg.providers.get(&profile.provider)))
        .map_err(|e| Error::internal(format!("encode provider profile: {e}")))?;
    Ok(ids::sha256_hex(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_checker_profiles_by_adapter_family() {
        let mut cfg = Config::default();
        let mut alias = cfg.providers["claude"].clone();
        alias.binary = "/custom/claude".into();
        cfg.providers.insert("alternate".into(), alias);
        cfg.profiles.get_mut("claude").unwrap().provider = "alternate".into();
        let profiles = ResolvedProfile::OneOf(vec!["claude".into(), "codex".into()]);
        let eligible = candidate_profiles(&cfg, Persona::Reviewer, &profiles, "claude").unwrap();
        assert_eq!(eligible, ["codex"]);
        let alias_only = ResolvedProfile::Fixed("claude".into());
        assert!(candidate_profiles(&cfg, Persona::Reviewer, &alias_only, "claude").is_err());
        cfg.allow_same_provider = true;
        assert_eq!(
            candidate_profiles(&cfg, Persona::Reviewer, &alias_only, "claude").unwrap(),
            ["claude"]
        );
    }

    #[test]
    fn scripted_doubles_keep_their_explicit_identities() {
        let mut cfg = Config::default();
        let mut script = cfg.providers["codex"].clone();
        script.kind = ProviderKind::Script;
        for key in ["fixture-a", "fixture-b"] {
            cfg.providers.insert(key.into(), script.clone());
        }
        let excluded = Exclusion::Author {
            name: "fixture-a".into(),
            kind: Some(ProviderKind::Script),
        };
        assert!(excluded.allows_configured(&cfg, "fixture-b"));
        assert!(!excluded.allows_configured(&cfg, "fixture-a"));
        assert!(!excluded.allows_configured(&cfg, "missing"));
    }
}
