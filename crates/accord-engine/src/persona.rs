//! The persona manager (port of `roles.go`, plus attempt tokens).
//!
//! * Role assignment: the role config (service config ⊕ objective
//!   overrides) names the profiles a persona may run on and how one is
//!   chosen — `fixed` (the first), `random` / `weighted` (a deterministic
//!   choice seeded by sha256 of objective/persona/subject, so a replay
//!   chooses the same), or `manual` (a `manual_model` question; the answer's
//!   option key is the profile).
//! * Provider independence: the challenger runs on a provider other than
//!   the architect's, the reviewer on one other than the task implementer's,
//!   unless `allow_same_provider`. When no profile satisfies it the
//!   objective is blocked with reason
//!   [`no_independent_provider`](crate::REASON_NO_INDEPENDENT_PROVIDER).
//! * Persistence: an active assignment for (persona, subject) is reused
//!   across rounds and retries; the tester gets a fresh assignment for every
//!   verify job.
//! * Attempt tokens: [`issue_attempt_token`] (called by the scheduler when
//!   it claims a job) stores sha256 of a fresh random token on the attempt;
//!   [`revoke_attempt_token`] clears it when the attempt ends, so a token is
//!   valid exactly while its attempt runs.

use accord_board::Board;
use accord_core::config::{Config, Selection, WeightedProfile};
use accord_core::record::{Escalation, Question, QuestionOption};
use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Error, EventType, Persona, Result, ids,
};
use accord_store::WriteTx;
use sha2::{Digest, Sha256};

use crate::REASON_NO_INDEPENDENT_PROVIDER;
use crate::wtx::{COORDINATOR, Wtx};

/// The outcome of asking for an assignment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AsgStatus {
    /// Available.
    Ready(Box<Assignment>),
    /// Impossible (`Wtx::blocked` is set).
    Blocked,
    /// A `manual_model` question was just raised.
    Asked,
    /// A `manual_model` question is already open.
    Waiting,
}

/// The role's profiles that exist and satisfy provider independence
/// (`exclude` is the provider to differ from), or the blocking reason.
pub fn candidate_profiles(
    cfg: &Config,
    per: Persona,
    exclude: &str,
) -> std::result::Result<Vec<WeightedProfile>, String> {
    let none = || format!("no_profile_configured_for_{per}");
    let Some(role) = cfg.roles.get(&per).filter(|r| !r.profiles.is_empty()) else {
        return Err(none());
    };
    let mut valid = Vec::new();
    let mut indep = Vec::new();
    for wp in &role.profiles {
        let Some(p) = cfg.profiles.get(&wp.profile) else {
            continue;
        };
        valid.push(wp.clone());
        if exclude.is_empty() || p.provider != exclude {
            indep.push(wp.clone());
        }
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

/// Applies the selection rule with a seed derived from the objective,
/// persona and subject, so a replay makes the same choice. `profiles` must
/// not be empty.
pub fn choose_profile(
    sel: Selection,
    profiles: &[WeightedProfile],
    objective_id: &str,
    per: Persona,
    subject: &str,
) -> String {
    let first = || {
        profiles
            .first()
            .map(|p| p.profile.clone())
            .unwrap_or_default()
    };
    if profiles.len() <= 1 || sel == Selection::Fixed {
        return first();
    }
    let sum = Sha256::digest(format!("{objective_id}/{per}/{subject}").as_bytes());
    let mut seed = [0u8; 8];
    seed.copy_from_slice(&sum[..8]);
    let r = u64::from_be_bytes(seed);
    if sel == Selection::Weighted {
        let total: f64 = profiles.iter().map(WeightedProfile::effective_weight).sum();
        // 53 random bits → [0, 1).
        let unit = (r >> 11) as f64 / (1u64 << 53) as f64;
        let mut x = unit * total;
        for p in profiles {
            x -= p.effective_weight();
            if x < 0.0 {
                return p.profile.clone();
            }
        }
        return profiles
            .last()
            .map(|p| p.profile.clone())
            .unwrap_or_default();
    }
    let n = u64::try_from(profiles.len()).unwrap_or(1);
    let i = usize::try_from(r % n).unwrap_or(0);
    profiles.get(i).map_or_else(first, |p| p.profile.clone())
}

/// Issues a fresh bearer token for running attempt `attempt_id`: stores
/// sha256 of a new random token on the attempt (replacing any earlier one)
/// and returns the token. The scheduler calls this when it claims a job.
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
    /// The provider `per` must differ from for `subject`: the challenger
    /// differs from the architect, the reviewer from the task implementer.
    pub(crate) fn exclusion(&self, b: &Board, per: Persona, subject: &str) -> String {
        match per {
            Persona::Challenger => {
                if let Ok(a) =
                    self.tx
                        .find_assignment(&self.obj_id, Persona::Architect, &self.obj_id)
                {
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
            Persona::Reviewer => self
                .tx
                .find_assignment(&self.obj_id, Persona::Implementer, subject)
                .map(|a| a.provider)
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// The active assignment for (`per`, `subject`), created if needed.
    pub(crate) fn ensure_assignment(
        &mut self,
        b: &Board,
        per: Persona,
        subject: &str,
        exclude: &str,
    ) -> Result<AsgStatus> {
        if let Ok(a) = self.tx.find_assignment(&self.obj_id, per, subject) {
            return Ok(AsgStatus::Ready(Box::new(a)));
        }
        self.new_assignment(b, per, subject, exclude)
    }

    /// Releases any active assignment for (`per`, `subject`) and creates a
    /// new one (tester: a fresh session for every verify job).
    pub(crate) fn fresh_assignment(
        &mut self,
        b: &Board,
        per: Persona,
        subject: &str,
    ) -> Result<AsgStatus> {
        for mut a in self.tx.list_assignments(&self.obj_id)? {
            if a.persona == per && a.subject_id == subject && a.state == AssignmentState::Active {
                a.state = AssignmentState::Released;
                self.tx.update_assignment(&a)?;
            }
        }
        let exclude = self.exclusion(b, per, subject);
        self.new_assignment(b, per, subject, &exclude)
    }

    fn new_assignment(
        &mut self,
        b: &Board,
        per: Persona,
        subject: &str,
        exclude: &str,
    ) -> Result<AsgStatus> {
        let cfg = self.config()?;
        let profiles = match candidate_profiles(&cfg, per, exclude) {
            Ok(p) => p,
            Err(reason) => {
                self.blocked = reason;
                return Ok(AsgStatus::Blocked);
            }
        };
        let sel = cfg
            .roles
            .get(&per)
            .map_or(Selection::Fixed, |r| r.selection);
        if sel == Selection::Manual {
            let opts: Vec<QuestionOption> = profiles
                .iter()
                .map(|wp| {
                    let p = cfg.profiles.get(&wp.profile).cloned().unwrap_or_default();
                    let mut label = format!("{} ({}", wp.profile, p.provider);
                    if !p.model.is_empty() {
                        label.push(' ');
                        label.push_str(&p.model);
                    }
                    label.push(')');
                    QuestionOption {
                        key: wp.profile.clone(),
                        label,
                        consequences: format!(
                            "The {per} for {subject} runs on profile {}.",
                            wp.profile
                        ),
                    }
                })
                .collect();
            let recommendation = opts.first().map(|o| o.key.clone()).unwrap_or_default();
            let asked = self.escalate(
                b,
                Question {
                    title: format!("Choose a model for the {per}"),
                    context: format!(
                        "The {per} role is configured for manual selection; work on {subject} waits for your choice."
                    ),
                    options: opts,
                    recommendation,
                    escalation: Some(Escalation::ManualModel),
                    subject_id: format!("{per}/{subject}"),
                    ..Default::default()
                },
            )?;
            return Ok(if asked {
                AsgStatus::Asked
            } else {
                AsgStatus::Waiting
            });
        }
        let profile = choose_profile(sel, &profiles, &self.obj_id, per, subject);
        Ok(AsgStatus::Ready(Box::new(
            self.create_assignment(per, subject, &profile)?,
        )))
    }

    /// Stores a new active assignment on `profile`.
    pub(crate) fn create_assignment(
        &mut self,
        per: Persona,
        subject: &str,
        profile: &str,
    ) -> Result<Assignment> {
        let cfg = self.config()?;
        let Some(p) = cfg.profiles.get(profile).cloned() else {
            return Err(Error::invalid(format!("unknown profile {profile:?}")));
        };
        if !cfg.allow_same_provider {
            let b = self.board()?;
            let ex = self.exclusion(&b, per, subject);
            if !ex.is_empty() && ex == p.provider {
                return Err(Error::invalid(format!(
                    "profile {profile} uses provider {ex}; the {per} must use a different provider"
                )));
            }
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
            profile: profile.to_owned(),
            provider: p.provider.clone(),
            model: p.model.clone(),
            effort: p.effort.clone(),
            session_id: String::new(),
            token_hash: String::new(),
            state: AssignmentState::Active,
            attempts: 0,
            cost_usd: 0.0,
            created_at: self.now(),
        };
        self.tx.create_assignment(&a)?;
        let payload = crate::payload! {
            "assignment_id": id,
            "persona": per,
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
