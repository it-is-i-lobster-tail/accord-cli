//! The objective's resolved plan as the board reads it: which phases are
//! present, their round limits, and the user gates a plan adds
//! (`human.approve` per phase, `acceptance: user`).

use accord_core::record::{Escalation, Phase, QuestionState};
use accord_plan::{Acceptance, PhaseKind, ResolvedPhase, ResolvedPlan};

use crate::board::Board;

/// The option key of an approving answer to a `phase_approval` question.
pub const OPT_APPROVE: &str = "approve";
/// The option key of a rejecting answer to a `phase_approval` or
/// `acceptance` question.
pub const OPT_REJECT: &str = "reject";
/// The option key of an accepting answer to an `acceptance` question.
pub const OPT_ACCEPT: &str = "accept";

/// The objective phase a plan phase runs in (`custom` for custom kinds).
pub fn phase_of_phase(phase: &ResolvedPhase) -> Phase {
    phase.kind.builtin().map_or(Phase::Custom, phase_of)
}

/// The objective phase a built-in plan phase kind runs in.
pub const fn phase_of(kind: PhaseKind) -> Phase {
    match kind {
        PhaseKind::Research => Phase::Research,
        PhaseKind::Design => Phase::Design,
        PhaseKind::Breakdown => Phase::Planning,
        PhaseKind::Implement => Phase::Implementation,
        PhaseKind::Integrate => Phase::Integration,
        PhaseKind::Verify => Phase::Verification,
    }
}

impl Board {
    /// The resolved plan; `None` while the plan is being selected.
    pub fn plan(&self) -> Option<&ResolvedPlan> {
        self.plan.as_ref()
    }

    /// Whether the plan is still being selected.
    pub fn selecting(&self) -> bool {
        self.plan.is_none()
    }

    /// Whether the resolved plan has a phase of `kind` (`false` while
    /// selecting).
    pub fn has_phase(&self, kind: PhaseKind) -> bool {
        self.plan.as_ref().is_some_and(|p| p.has(kind))
    }

    /// The present phase of `kind`.
    pub fn plan_phase(&self, kind: PhaseKind) -> Option<&ResolvedPhase> {
        self.plan.as_ref().and_then(|p| p.phase(kind))
    }

    /// The plan's acceptance (`evidence` while selecting).
    pub fn acceptance_mode(&self) -> Acceptance {
        self.plan
            .as_ref()
            .map_or(Acceptance::Evidence, |p| p.acceptance)
    }

    /// How many author submissions the check of `kind` may reject: the
    /// plan's `max_rounds`, else the objective's configured limit.
    pub fn round_limit(&self, kind: PhaseKind) -> i64 {
        let plan = self
            .plan_phase(kind)
            .and_then(|p| p.check.as_ref())
            .and_then(|c| c.max_rounds);
        if let Some(n) = plan {
            return i64::from(n);
        }
        match kind {
            PhaseKind::Design => self.limits.max_design_rounds,
            PhaseKind::Breakdown => self.limits.max_plan_rounds,
            PhaseKind::Implement => self.limits.max_review_cycles,
            _ => self.limits.max_correction_rounds,
        }
    }

    /// How many author submissions the check of `phase` may reject: the
    /// plan's `max_rounds`, else the configured limit of the kind (custom
    /// document kinds use the design round limit, changes kinds the review
    /// cycle limit).
    pub fn phase_round_limit(&self, phase: &ResolvedPhase) -> i64 {
        if let Some(k) = phase.kind.builtin() {
            return self.round_limit(k);
        }
        if let Some(n) = phase.check.as_ref().and_then(|c| c.max_rounds) {
            return i64::from(n);
        }
        if phase.is_changes() {
            self.limits.max_review_cycles
        } else {
            self.limits.max_design_rounds
        }
    }

    /// How many review cycles a task may use: its custom phase's limit,
    /// else the implement phase's.
    pub fn task_round_limit(&self, t: &crate::board::Task) -> i64 {
        match self.task_phase(t) {
            Some(p) if p.kind.is_custom() => self.phase_round_limit(p),
            _ => self.round_limit(PhaseKind::Implement),
        }
    }

    /// The plan phase a task belongs to: its custom `changes` phase, else
    /// the implement phase.
    pub fn task_phase(&self, t: &crate::board::Task) -> Option<&ResolvedPhase> {
        let plan = self.plan.as_ref()?;
        if t.data.phase.is_empty() {
            plan.phase(PhaseKind::Implement)
        } else {
            plan.phase_by_id(&t.data.phase)
        }
    }

    /// How many correction rounds verification may send back: the verify
    /// phase's `max_correction_rounds`, else the configured limit.
    pub fn correction_limit(&self) -> i64 {
        self.plan_phase(PhaseKind::Verify)
            .and_then(|p| p.max_correction_rounds)
            .map_or(self.limits.max_correction_rounds, i64::from)
    }

    // ------------------------------------------------------------ user gates

    /// Each submission writes a new task revision, including when only
    /// the summary or declared data changes. The approved revision remains
    /// stable through retries of the same report.
    pub fn task_approval_subject(phase: &ResolvedPhase, task: &crate::Task) -> String {
        format!(
            "{}:{}@{}:{}",
            phase.id, task.rec.id, task.rec.rev, task.data.candidate_commit
        )
    }

    /// The results of `phase` the user approves when `human` requires it
    /// ([`Board::human_needed`]), as
    /// question subjects `<phase id>:<record id>@<revision identity>`. Empty
    /// while the phase has no accepted result.
    pub fn approval_subjects(&self, phase: &ResolvedPhase) -> Vec<String> {
        let id = &phase.id;
        let Some(kind) = phase.kind.builtin() else {
            if phase.is_changes() {
                return self
                    .phase_tasks(id)
                    .into_iter()
                    .filter(|t| self.task_approved(t))
                    .map(|t| Self::task_approval_subject(phase, t))
                    .collect();
            }
            return self
                .output_for_phase(id)
                .filter(|o| self.output_approved(o))
                .map(|o| vec![format!("{id}:{}@{}", o.rec.id, o.data.submitted_rev)])
                .unwrap_or_default();
        };
        match kind {
            PhaseKind::Research => self
                .brief()
                .filter(|_| self.has_current_brief())
                .map(|b| vec![format!("{id}:{}@{}", b.rec.id, b.rec.rev)])
                .unwrap_or_default(),
            PhaseKind::Design => self
                .approved_baseline()
                .map(|b| vec![format!("{id}:{}@{}", b.rec.id, b.rec.rev)])
                .unwrap_or_default(),
            PhaseKind::Breakdown => self
                .approved_plan()
                .map(|p| vec![format!("{id}:{}@{}", p.rec.id, p.rec.rev)])
                .unwrap_or_default(),
            PhaseKind::Implement => self
                .work_tasks()
                .into_iter()
                .filter(|t| self.task_approved(t))
                .map(|t| Self::task_approval_subject(phase, t))
                .collect(),
            PhaseKind::Integrate => self
                .current_candidate()
                .map(|c| vec![format!("{id}:{}@{}", c.rec.id, c.data.commit)])
                .unwrap_or_default(),
            PhaseKind::Verify => {
                if !self.verification_done() {
                    return Vec::new();
                }
                self.current_candidate()
                    .and_then(|c| {
                        self.verification_receipt(c).map(|request| {
                            vec![format!(
                                "{id}:{}@{}:{}",
                                c.rec.id,
                                c.data.commit,
                                accord_core::ids::hash16(request)
                            )]
                        })
                    })
                    .unwrap_or_default()
            }
        }
    }

    /// Whether a phase approval still identifies an accepted result.
    pub fn approval_subject_current(&self, subject: &str) -> bool {
        let Some((id, target)) = subject.split_once(':') else {
            return false;
        };
        let Some(phase) = self.plan().and_then(|p| p.phase_by_id(id)) else {
            return false;
        };
        if phase.is_changes() || phase.kind.builtin() == Some(PhaseKind::Implement) {
            return target
                .split_once('@')
                .and_then(|(task_id, _)| self.task_by_id(task_id))
                .is_some_and(|t| {
                    self.task_phase(t).is_some_and(|p| p.id == id)
                        && self.task_approved(t)
                        && Self::task_approval_subject(phase, t) == subject
                });
        }
        self.approval_subjects(phase).iter().any(|s| s == subject)
    }

    /// The `human.approve` subjects still waiting for the user's approval.
    pub fn pending_approvals(&self) -> Vec<(String, String)> {
        let Some(plan) = &self.plan else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in plan.phases.iter().filter(|p| self.human_needed(p)) {
            for s in self.approval_subjects(p) {
                if !self.user_answered(Escalation::PhaseApproval, &s, OPT_APPROVE) {
                    out.push((p.id.clone(), s));
                }
            }
        }
        out
    }

    /// Whether the user answered a question of `esc` about `subject` with
    /// option `key`.
    pub fn user_answered(&self, esc: Escalation, subject: &str, key: &str) -> bool {
        self.questions.iter().any(|q| {
            q.state == QuestionState::Answered
                && q.data.escalation == Some(esc)
                && q.data.subject_id == subject
                && q.data.answer.as_ref().is_some_and(|a| a.option_key == key)
        })
    }

    /// Bind acceptance to both the result and the requirements shown to
    /// the user. Changes to unrelated objective metadata keep the decision.
    pub fn acceptance_subject(&self) -> Option<String> {
        let mut subject = self.result_subject()?;
        for criterion in self
            .active_criteria()
            .into_iter()
            .filter(|c| c.data.required)
        {
            subject.push_str(&format!("+{}@{}", criterion.rec.id, criterion.rec.rev));
        }
        Some(subject)
    }

    /// Candidate and documents for code plans, otherwise the final phase's result.
    fn result_subject(&self) -> Option<String> {
        let plan = self.plan.as_ref()?;
        if plan.produces_code() {
            let candidate = self.current_candidate()?;
            let mut subject = format!("acceptance:{}@{}", candidate.rec.id, candidate.data.commit);
            for phase in plan.phases.iter().filter(|p| p.is_document()) {
                let output = self.output_for_phase(&phase.id)?;
                if !self.output_approved(output) {
                    return None;
                }
                subject.push_str(&format!("+{}@{}", output.rec.id, output.data.submitted_rev));
            }
            return Some(subject);
        }
        let last = plan.phases.last()?;
        let subjects = self.approval_subjects(last);
        let s = subjects.last()?;
        let (_, rest) = s.split_once(':')?;
        Some(format!("acceptance:{rest}"))
    }

    /// Whether the user accepted the current result (`acceptance: user`).
    pub fn user_accepted(&self) -> bool {
        self.acceptance_subject()
            .is_some_and(|s| self.user_answered(Escalation::Acceptance, &s, OPT_ACCEPT))
    }

    /// Whether `phase` produced its accepted result (ignoring the user's
    /// approval of it).
    pub fn phase_result_done(&self, phase: &ResolvedPhase) -> bool {
        let Some(kind) = phase.kind.builtin() else {
            if phase.is_changes() {
                let tasks = self.phase_tasks(&phase.id);
                return !tasks.is_empty() && tasks.iter().all(|t| self.task_approved(t));
            }
            return self
                .output_for_phase(&phase.id)
                .is_some_and(|o| self.output_approved(o));
        };
        match kind {
            PhaseKind::Research => self.has_current_brief(),
            PhaseKind::Design => self.approved_baseline().is_some(),
            PhaseKind::Breakdown => self.approved_plan().is_some(),
            PhaseKind::Implement => {
                let live = self.work_tasks();
                self.approved_plan().is_some()
                    && !live.is_empty()
                    && live.iter().all(|t| self.task_approved(t))
            }
            PhaseKind::Integrate => self.current_candidate().is_some(),
            PhaseKind::Verify => self.verification_done(),
        }
    }

    /// Whether `phase` is done: result accepted and, when `human` requires
    /// it ([`Board::human_needed`]), approved by the user.
    pub fn phase_done(&self, phase: &ResolvedPhase) -> bool {
        if !self.phase_result_done(phase) {
            return false;
        }
        !self.human_needed(phase)
            || self
                .approval_subjects(phase)
                .iter()
                .all(|s| self.user_answered(Escalation::PhaseApproval, s, OPT_APPROVE))
    }

    /// The first present phase that is not done, if any.
    pub fn open_phase(&self) -> Option<&ResolvedPhase> {
        self.plan
            .as_ref()?
            .phases
            .iter()
            .find(|p| !self.phase_done(p))
    }
}

/// The plan objectives created before plans run, and what an objective
/// runs with no selector configuration and no explicit choice: the built-in
/// library's default selection (`full`, medium), resolved without checking
/// profiles or skills against a configuration.
pub fn builtin_default_plan() -> accord_core::Result<ResolvedPlan> {
    let lenient = accord_plan::FnContext {
        profile: |_: &str| Some(String::new()),
        skill: |_: &str| true,
    };
    let library = accord_plan::PlanLibrary::builtin(&lenient);
    let selector = accord_plan::SelectorSpec::default();
    match accord_plan::decide(
        &library,
        &selector,
        None,
        None,
        &accord_plan::ExplicitSelection::default(),
        None,
    )? {
        accord_plan::PlanDecision::Resolved { plan } => Ok(plan),
        _ => Err(accord_core::Error::internal(
            "the built-in default selection needs input",
        )),
    }
}
