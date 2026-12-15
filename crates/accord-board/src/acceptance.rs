//! Per-criterion acceptance, blocking helpers, readiness and phase.

use std::fmt;

use accord_core::record::{
    CheckLevel, CheckResult, CriterionState, Escalation, FindingState, Phase, QuestionState,
    Readiness, Severity, TaskState,
};
use accord_plan::{Acceptance, PhaseKind};
use serde::{Deserialize, Serialize};

/// The tester's account and the supporting evidence at completion time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationResult {
    /// Candidate this result describes.
    pub candidate_id: String,
    /// Tester-supplied explanation.
    pub summary: String,
    /// Latest matching evidence for each checked criterion.
    pub evidence_ids: Vec<String>,
    /// Active criteria without matching passing evidence.
    pub outstanding_criteria: Vec<String>,
}

use crate::board::{Board, Candidate, Criterion, Evidence, Finding, Question, Task};
use crate::plan::phase_of_phase;
use crate::text::{capitalize, colon, q, short, truncate};

/// The acceptance status of one active criterion. Variants are declared (and
/// ordered by `Ord`) in priority order: the first that applies wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CriterionStatus {
    /// A linked task is blocked/escalated, or an open question blocks it.
    Blocked,
    /// The newest evidence (current criterion rev) on the newest
    /// non-superseded integrated candidate is `fail`, even while corrective work
    /// makes that candidate no longer current.
    Failed,
    /// No linked task, a linked task not approved, or no current integrated
    /// candidate.
    MissingWork,
    /// Evidence exists but none is current.
    StaleEvidence,
    /// Integrated, but no evidence at all.
    MissingEvidence,
    /// The newest current evidence is `pass`.
    Satisfied,
}

impl CriterionStatus {
    /// Every status, in priority order.
    pub const ALL: [CriterionStatus; 6] = [
        CriterionStatus::Blocked,
        CriterionStatus::Failed,
        CriterionStatus::MissingWork,
        CriterionStatus::StaleEvidence,
        CriterionStatus::MissingEvidence,
        CriterionStatus::Satisfied,
    ];

    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            CriterionStatus::Blocked => "blocked",
            CriterionStatus::Failed => "failed",
            CriterionStatus::MissingWork => "missing_work",
            CriterionStatus::StaleEvidence => "stale_evidence",
            CriterionStatus::MissingEvidence => "missing_evidence",
            CriterionStatus::Satisfied => "satisfied",
        }
    }
}

impl fmt::Display for CriterionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The acceptance verdict for one active criterion (Go `CriterionStatus`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CriterionAcceptance {
    /// The criterion.
    pub criterion_id: String,
    /// Its current rev.
    pub rev: i64,
    /// Its text.
    pub text: String,
    /// Whether readiness requires it.
    pub required: bool,
    /// How it is checked.
    pub check: CheckLevel,
    /// The verdict.
    pub status: CriterionStatus,
    /// A human sentence explaining the verdict.
    pub reason: String,
    /// The linked (non-cancelled) tasks.
    pub task_ids: Vec<String>,
    /// The evidence the verdict rests on (set for failed and satisfied).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    /// Whether an accepted exception names this criterion.
    pub excepted: bool,
    /// The accepted exception naming it, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception_id: Option<String>,
}

/// The kind of a readiness gap. Only criterion and finding gaps can be
/// covered by an exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    /// No current approved baseline.
    Design,
    /// No current approved plan.
    Plan,
    /// A non-cancelled task is not approved at its current commit.
    Task,
    /// No current integrated candidate.
    Candidate,
    /// The current verification lacks an accepted terminal report.
    Verification,
    /// An open question.
    Question,
    /// A required active criterion is not satisfied.
    Criterion,
    /// An open/routed blocking finding.
    Finding,
    /// No current research brief (plans without a design phase).
    Brief,
    /// A phase result waits for the user's approval (`human.approve`).
    Approval,
    /// Every phase is done; the user has not accepted the result
    /// (`acceptance: user`).
    Acceptance,
    /// A custom `document` phase has no accepted document.
    Output,
}

impl GapKind {
    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            GapKind::Design => "design",
            GapKind::Plan => "plan",
            GapKind::Task => "task",
            GapKind::Candidate => "candidate",
            GapKind::Verification => "verification",
            GapKind::Question => "question",
            GapKind::Criterion => "criterion",
            GapKind::Finding => "finding",
            GapKind::Brief => "brief",
            GapKind::Approval => "approval",
            GapKind::Acceptance => "acceptance",
            GapKind::Output => "output",
        }
    }

    /// Whether an exception can cover gaps of this kind.
    pub const fn exceptable(self) -> bool {
        matches!(self, GapKind::Criterion | GapKind::Finding)
    }
}

impl fmt::Display for GapKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One reason the objective is not ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    /// The kind of gap.
    pub kind: GapKind,
    /// The record concerned, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    /// A human sentence.
    pub message: String,
    /// True for criterion and finding gaps only.
    pub exceptable: bool,
    /// The accepted exception covering this gap, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception_id: Option<String>,
}

impl Gap {
    fn new(kind: GapKind, record_id: Option<&str>, message: String) -> Gap {
        Gap {
            kind,
            record_id: record_id.map(str::to_owned),
            message,
            exceptable: kind.exceptable(),
            exception_id: None,
        }
    }
}

/// Orders evidence by created_at, then ID: whether `a` is newer than `b`.
pub(crate) fn newer_evidence(a: &Evidence, b: &Evidence) -> bool {
    if a.rec.created_at != b.rec.created_at {
        return a.rec.created_at > b.rec.created_at;
    }
    a.rec.id > b.rec.id
}

/// The newest evidence of a list.
pub(crate) fn newest<'a>(list: impl IntoIterator<Item = &'a Evidence>) -> Option<&'a Evidence> {
    list.into_iter().fold(None, |best, e| match best {
        Some(b) if !newer_evidence(e, b) => Some(b),
        _ => Some(e),
    })
}

impl Board {
    /// Evaluates every active criterion (removed criteria are ignored), in
    /// criterion creation order, against the table in ARCHITECTURE.md:
    ///
    /// | status | when |
    /// |---|---|
    /// | blocked | a linked task is blocked/escalated, or an open question blocks it |
    /// | failed | newest evidence (current criterion rev) on the newest non-superseded integrated candidate is fail, even while corrective work makes that candidate no longer current |
    /// | missing_work | no linked task, a linked task not approved, or no current integrated candidate |
    /// | stale_evidence | evidence exists but none is current |
    /// | missing_evidence | integrated, no evidence at all |
    /// | satisfied | newest current evidence is pass |
    ///
    /// Linked tasks are non-cancelled tasks listing the criterion (corrective
    /// tasks included). A question blocks a criterion when it is open and its
    /// `blocks` or `subject_id` names the criterion or a linked task;
    /// objective-wide questions (empty `blocks`) are reported as a readiness
    /// gap of their own and do not flip every criterion to blocked. "Newest"
    /// evidence = highest created_at, then highest ID. A fail on the newest
    /// current evidence is failed regardless of approvals or older passes
    /// (Invariant 8).
    pub fn acceptance(&self) -> Vec<CriterionAcceptance> {
        let cand = self.current_candidate();
        self.active_criteria()
            .into_iter()
            .map(|c| self.criterion_status(c, cand))
            .collect()
    }

    /// Evaluates one criterion (`None` if it is not an active criterion).
    pub fn criterion_acceptance(&self, id: &str) -> Option<CriterionAcceptance> {
        let c = self.criterion_by_id(id)?;
        if c.state != CriterionState::Active {
            return None;
        }
        Some(self.criterion_status(c, self.current_candidate()))
    }

    fn criterion_status(&self, c: &Criterion, cand: Option<&Candidate>) -> CriterionAcceptance {
        let id = c.rec.id.as_str();
        let linked = self.linked_tasks(id);
        let exception = self.exception_covering(id);
        let mut cs = CriterionAcceptance {
            criterion_id: id.to_owned(),
            rev: c.rec.rev,
            text: c.data.text.clone(),
            required: c.data.required,
            check: c.data.check,
            status: CriterionStatus::MissingWork,
            reason: String::new(),
            task_ids: linked.iter().map(|t| t.rec.id.clone()).collect(),
            evidence_id: None,
            excepted: exception.is_some(),
            exception_id: exception.map(|e| e.rec.id.clone()),
        };
        let set = |mut cs: CriterionAcceptance, status, reason: String| {
            cs.status = status;
            cs.reason = reason;
            cs
        };

        // blocked
        let mut why: Vec<String> = Vec::new();
        for t in &linked {
            match t.state {
                TaskState::Blocked => why.push(format!(
                    "task {} ({}) is blocked{}",
                    t.rec.id,
                    q(&t.data.title),
                    colon(&t.data.blocker)
                )),
                TaskState::Escalated => why.push(format!(
                    "task {} ({}) is escalated to you after {} review cycles",
                    t.rec.id,
                    q(&t.data.title),
                    t.data.review_cycles
                )),
                _ => {}
            }
        }
        for qn in self.open_questions() {
            // An agent's request (a ticket) holds back only its own job.
            if qn.data.ticket.is_none() && question_blocks_criterion(qn, id, &linked) {
                why.push(format!(
                    "open question {} ({}) blocks it",
                    qn.rec.id,
                    q(&qn.data.title)
                ));
            }
        }
        if !why.is_empty() {
            let reason = format!("{}.", capitalize(&why.join("; ")));
            return set(cs, CriterionStatus::Blocked, reason);
        }

        // failed: the newest evidence for the current criterion rev on the
        // newest non-superseded integrated candidate is a fail. Candidates are
        // superseded only by a newer candidate.record, so no newer integrated
        // candidate (with or without passing evidence) can exist; while
        // corrective work is pending that candidate is no longer current, but
        // the failure stays visible.
        if let Some(lc) = self.latest_integrated_candidate() {
            let ev = self.evidence_for(id);
            let newest_on_lc = newest(ev.into_iter().filter(|e| self.evidence_current_for(e, lc)));
            if let Some(e) = newest_on_lc.filter(|e| e.data.result == CheckResult::Fail) {
                cs.evidence_id = Some(e.rec.id.clone());
                let mut reason = format!(
                    "The check failed on candidate {}/{} per evidence {}{}.",
                    lc.rec.id,
                    short(&lc.data.commit),
                    e.rec.id,
                    colon(&truncate(&e.data.details, 160))
                );
                let fixes: Vec<&str> = linked
                    .iter()
                    .filter(|t| !t.data.corrects_finding.is_empty() && !self.task_approved(t))
                    .map(|t| t.rec.id.as_str())
                    .collect();
                if !fixes.is_empty() {
                    reason.push_str(&format!(
                        " Corrective task {} is in progress.",
                        fixes.join(", ")
                    ));
                }
                return set(cs, CriterionStatus::Failed, reason);
            }
        }

        // missing_work
        if linked.is_empty() {
            return set(
                cs,
                CriterionStatus::MissingWork,
                "No task serves this criterion.".to_owned(),
            );
        }
        let not_approved: Vec<String> = linked
            .iter()
            .filter(|t| !self.task_approved(t))
            .map(|t| format!("{} ({})", t.rec.id, t.state))
            .collect();
        if !not_approved.is_empty() {
            let reason = format!(
                "Not yet approved at its current commit: task {}.",
                not_approved.join(", task ")
            );
            return set(cs, CriterionStatus::MissingWork, reason);
        }
        let Some(cand) = cand else {
            return set(
                cs,
                CriterionStatus::MissingWork,
                "Linked tasks are approved but no current candidate integrates them.".to_owned(),
            );
        };

        // evidence
        let all = self.evidence_for(id);
        let current = newest(
            all.iter()
                .copied()
                .filter(|e| self.evidence_current_for(e, cand)),
        );
        if let Some(e) = current {
            cs.evidence_id = Some(e.rec.id.clone());
            let place = format!(
                "candidate {} (commit {})",
                cand.rec.id,
                short(&cand.data.commit)
            );
            if e.data.result == CheckResult::Pass {
                let reason = format!("Passed on {place} per evidence {}.", e.rec.id);
                return set(cs, CriterionStatus::Satisfied, reason);
            }
            // Unreachable in practice (the current candidate is the newest
            // integrated one, handled above); kept so a non-pass never reads
            // satisfied.
            let reason = format!(
                "Newest current evidence {} on {place} is {}{}.",
                e.rec.id,
                q(e.data.result.as_str()),
                colon(&truncate(&e.data.details, 160))
            );
            return set(cs, CriterionStatus::Failed, reason);
        }
        if !all.is_empty() {
            let reason = format!(
                "{} evidence record(s) exist but none is for criterion rev {} on current candidate {}.",
                all.len(),
                c.rec.rev,
                cand.rec.id
            );
            return set(cs, CriterionStatus::StaleEvidence, reason);
        }
        let reason = format!(
            "Work is integrated in candidate {} but no evidence has been recorded.",
            cand.rec.id
        );
        set(cs, CriterionStatus::MissingEvidence, reason)
    }

    /// The newest candidate that meets the plan’s integration requirements,
    /// current or not.
    pub(crate) fn latest_integrated_candidate(&self) -> Option<&Candidate> {
        self.candidates
            .iter()
            .rev()
            .find(|c| self.candidate_integrated(c))
    }

    // ------------------------------------------------------------ blocking helpers

    /// Questions in state `open`.
    pub fn open_questions(&self) -> Vec<&Question> {
        self.questions
            .iter()
            .filter(|q| q.state == QuestionState::Open)
            .collect()
    }

    /// Whether an open question has empty `blocks` (the whole objective
    /// waits; advance creates no new jobs).
    ///
    /// Agent requests (questions with a ticket) never block scheduling:
    /// they hold back only their asking job's result.
    pub fn objective_wide_question_open(&self) -> bool {
        self.open_questions()
            .iter()
            .any(|q| q.data.blocks.is_empty() && q.data.ticket.is_none())
    }

    /// Whether an open question names the task (in `blocks` or as
    /// `subject_id`) or names (in `blocks`) one of the criteria the task
    /// serves. Objective-wide questions are NOT counted; check
    /// [`Board::objective_wide_question_open`].
    pub fn task_blocked_by_question(&self, task_id: &str) -> bool {
        !self.questions_blocking_task(task_id).is_empty()
    }

    /// The open questions [`Board::task_blocked_by_question`] sees.
    pub fn questions_blocking_task(&self, task_id: &str) -> Vec<&Question> {
        let criteria: &[String] = self
            .task_by_id(task_id)
            .map(|t| t.data.criteria.as_slice())
            .unwrap_or_default();
        self.open_questions()
            .into_iter()
            .filter(|q| q.data.ticket.is_none())
            .filter(|q| {
                q.data.blocks.iter().any(|b| b == task_id)
                    || q.data.subject_id == task_id
                    || criteria.iter().any(|c| q.data.blocks.contains(c))
            })
            .collect()
    }

    /// Findings of severity blocking in state open or routed (i.e. not
    /// resolved, accepted or dismissed).
    pub fn blocking_findings(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|f| {
                f.data.severity == Severity::Blocking
                    && matches!(f.state, FindingState::Open | FindingState::Routed)
            })
            .collect()
    }

    // ------------------------------------------------------------ readiness

    /// Computes the completion verdict and enumerates every gap:
    ///
    /// * ready ⇔ no gaps;
    /// * ready_with_accepted_exceptions ⇔ every gap is a criterion or finding
    ///   gap named by an accepted exception;
    /// * not_ready otherwise.
    ///
    /// Gaps follow the resolved plan: only present phases produce structural
    /// gaps (brief, design, plan, task, candidate); criterion gaps need a
    /// `verify` phase; `human.approve` adds approval gaps and
    /// `acceptance: user` an acceptance gap. Structural gaps can never be
    /// excepted. Non-required criteria never produce gaps; removed criteria
    /// are ignored. A failing required criterion is always a gap: no approval
    /// can remove it, only an explicit user exception can cover it (and then
    /// the verdict is ready_with_accepted_exceptions, never ready).
    pub fn readiness(&self) -> (Readiness, Vec<Gap>) {
        let mut gaps = self.base_gaps();
        for (phase, subject) in self.pending_approvals() {
            gaps.push(Gap::new(
                GapKind::Approval,
                None,
                format!("The result of phase {phase} ({subject}) waits for your approval."),
            ));
        }
        if self.acceptance_mode() == Acceptance::User && !self.user_accepted() {
            gaps.push(Gap::new(
                GapKind::Acceptance,
                None,
                "The plan's acceptance is yours: the result waits for you to accept it.".to_owned(),
            ));
        }
        (verdict(&gaps), gaps)
    }

    /// Stable across partial evidence and unrelated board changes.
    pub fn verification_key(&self, candidate: &Candidate) -> Option<String> {
        let phase = self.plan_phase(PhaseKind::Verify)?;
        let criteria: std::collections::BTreeMap<_, _> = self
            .active_criteria()
            .into_iter()
            .map(|c| (&c.rec.id, c.rec.rev))
            .collect();
        let inputs = serde_json::to_vec(&(
            &candidate.rec.id,
            &candidate.data.commit,
            phase,
            criteria,
            self.verification_env_key(),
        ))
        .ok()?;
        Some(accord_core::ids::sha256_hex(inputs))
    }

    /// Read raw service data. Looking up the phase result here would recurse into readiness.
    pub fn verification_receipt(&self, candidate: &Candidate) -> Option<&str> {
        self.verification_service(candidate)?["request"]
            .as_str()
            .filter(|s| !s.is_empty())
    }

    /// The result for these exact verification inputs, when the tester supplied one.
    pub fn verification_result(&self, candidate: &Candidate) -> Option<VerificationResult> {
        serde_json::from_value(self.verification_service(candidate)?.get("result")?.clone()).ok()
    }

    /// Capture the evidence available when the tester completes verification.
    pub fn verification_snapshot(
        &self,
        candidate: &Candidate,
        summary: String,
    ) -> VerificationResult {
        let mut evidence_ids = Vec::new();
        let mut outstanding_criteria = Vec::new();
        for criterion in self.active_criteria() {
            let evidence = newest(
                self.evidence_for(&criterion.rec.id)
                    .into_iter()
                    .filter(|e| self.evidence_current_for(e, candidate)),
            );
            if let Some(e) = evidence {
                evidence_ids.push(e.rec.id.clone());
            }
            if !evidence.is_some_and(|e| e.data.result == CheckResult::Pass) {
                outstanding_criteria.push(criterion.rec.id.clone());
            }
        }
        VerificationResult {
            candidate_id: candidate.rec.id.clone(),
            summary,
            evidence_ids,
            outstanding_criteria,
        }
    }

    fn verification_service(&self, candidate: &Candidate) -> Option<&serde_json::Value> {
        let phase = self.plan_phase(PhaseKind::Verify)?;
        let saved = self
            .published_for(&phase.id)?
            .data
            .service
            .get(&candidate.rec.id)?;
        if saved["inputs"].as_str()? != self.verification_key(candidate)? {
            return None;
        }
        Some(saved)
    }

    /// Whether verification is done: the plan has a `verify` phase and
    /// nothing but user gates stands between the objective and completion.
    pub fn verification_done(&self) -> bool {
        // Custom documents do not hold verification up: those before verify
        // are done when it runs, those after it wait for it.
        let gaps: Vec<Gap> = self
            .base_gaps()
            .into_iter()
            .filter(|g| g.kind != GapKind::Output)
            .collect();
        self.has_phase(PhaseKind::Verify) && verdict(&gaps) != Readiness::NotReady
    }

    /// Every gap except the user gates (approvals, acceptance).
    fn base_gaps(&self) -> Vec<Gap> {
        let mut gaps: Vec<Gap> = Vec::new();
        let Some(plan) = self.plan() else {
            gaps.push(Gap::new(
                GapKind::Plan,
                None,
                "The objective's plan is still being selected.".to_owned(),
            ));
            return gaps;
        };
        let has = |k: PhaseKind| plan.has(k);
        if has(PhaseKind::Research) && !has(PhaseKind::Design) && !self.has_current_brief() {
            gaps.push(Gap::new(
                GapKind::Brief,
                None,
                "No current research brief.".to_owned(),
            ));
        }
        if has(PhaseKind::Design) && self.approved_baseline().is_none() {
            let msg = match self.latest_baseline() {
                None => "No approved current design baseline.".to_owned(),
                Some(lb) => match (lb.state, self.baseline_currency(lb)) {
                    (accord_core::record::BaselineState::Approved, Err(why)) => format!(
                        "Approved baseline {} is no longer current: {why}.",
                        lb.rec.id
                    ),
                    _ => format!(
                        "No approved current design baseline (latest {} round {} is {}).",
                        lb.rec.id, lb.data.round, lb.state
                    ),
                },
            };
            gaps.push(Gap::new(GapKind::Design, None, msg));
        }
        for p in plan.custom_phases().filter(|p| p.is_document()) {
            if self.phase_result_done(p) {
                continue;
            }
            let msg = match self.output_for_phase(&p.id) {
                None => format!("Phase {} has no document yet.", p.id),
                Some(o) => format!(
                    "The document of phase {} ({} round {}) is {}, not accepted.",
                    p.id, o.rec.id, o.data.round, o.state
                ),
            };
            gaps.push(Gap::new(
                GapKind::Output,
                self.output_for_phase(&p.id).map(|o| o.rec.id.as_str()),
                msg,
            ));
        }
        let code = plan.produces_code();
        if (has(PhaseKind::Implement) || has(PhaseKind::Breakdown))
            && self.approved_plan().is_none()
        {
            let msg = match self.latest_plan() {
                None => "No approved current plan.".to_owned(),
                Some(lp) => format!(
                    "No approved current plan (latest {} round {} is {}).",
                    lp.rec.id, lp.data.round, lp.state
                ),
            };
            gaps.push(Gap::new(GapKind::Plan, None, msg));
        }
        if code {
            for t in self.live_tasks() {
                if !self.task_approved(t) {
                    gaps.push(Gap::new(
                        GapKind::Task,
                        Some(&t.rec.id),
                        format!(
                            "Task {} ({}) is {}, not approved at its current commit.",
                            t.rec.id,
                            q(&t.data.title),
                            t.state
                        ),
                    ));
                }
            }
            if self.current_candidate().is_none() {
                gaps.push(Gap::new(
                    GapKind::Candidate,
                    None,
                    "No current candidate integrates every approved task.".to_owned(),
                ));
            }
        }
        for qn in self.open_questions() {
            if is_gate_question(qn) || blocks_nothing(qn) {
                continue;
            }
            gaps.push(Gap::new(
                GapKind::Question,
                Some(&qn.rec.id),
                format!("Open question {}: {}", qn.rec.id, qn.data.title),
            ));
        }
        if has(PhaseKind::Verify) {
            if let Some(candidate) = self.current_candidate()
                && self.verification_receipt(candidate).is_none()
            {
                gaps.push(Gap::new(
                    GapKind::Verification,
                    Some(&candidate.rec.id),
                    "Waiting for an accepted final verification report.".to_owned(),
                ));
            }
            for cs in self.acceptance() {
                if !cs.required || cs.status == CriterionStatus::Satisfied {
                    continue;
                }
                let mut g = Gap::new(
                    GapKind::Criterion,
                    Some(&cs.criterion_id),
                    format!(
                        "Required criterion {} is {}: {}",
                        cs.criterion_id, cs.status, cs.reason
                    ),
                );
                g.exception_id = cs.exception_id;
                gaps.push(g);
            }
        }
        for f in self.blocking_findings() {
            let mut g = Gap::new(
                GapKind::Finding,
                Some(&f.rec.id),
                format!(
                    "Blocking {} finding {} ({}) is {}.",
                    f.data.route,
                    f.rec.id,
                    q(&f.data.title),
                    f.state
                ),
            );
            g.exception_id = self.exception_covering(&f.rec.id).map(|e| e.rec.id.clone());
            gaps.push(g);
        }
        gaps
    }

    /// Derives the phase from the records and the resolved plan: the first
    /// present phase that is not done (result accepted and, with
    /// `human.approve`, approved by the user):
    ///
    /// | phase | not done while |
    /// |---|---|
    /// | research | no current brief |
    /// | design | no approved baseline |
    /// | planning | no approved plan |
    /// | implementation | no approved plan, or some live task is not approved |
    /// | integration | no current integrated candidate |
    /// | verification | not ready (ignoring user gates) |
    ///
    /// `selecting` while the plan is being chosen; `acceptance` when every
    /// phase is done and only the user's acceptance is missing; `done` when
    /// ready; otherwise the last phase.
    pub fn phase(&self) -> Phase {
        let Some(plan) = self.plan() else {
            return Phase::Selecting;
        };
        if let Some(p) = self.open_phase() {
            return phase_of_phase(p);
        }
        let (ready, gaps) = self.readiness();
        if ready != Readiness::NotReady {
            return Phase::Done;
        }
        let rest: Vec<Gap> = gaps
            .iter()
            .filter(|g| g.kind != GapKind::Acceptance)
            .cloned()
            .collect();
        if gaps.iter().any(|g| g.kind == GapKind::Acceptance)
            && verdict(&rest) != Readiness::NotReady
        {
            return Phase::Acceptance;
        }
        plan.phases.last().map_or(Phase::Done, phase_of_phase)
    }
}

/// The verdict for a list of gaps.
fn verdict(gaps: &[Gap]) -> Readiness {
    if gaps.is_empty() {
        Readiness::Ready
    } else if gaps
        .iter()
        .all(|g| g.exceptable && g.exception_id.is_some())
    {
        Readiness::ReadyWithExceptions
    } else {
        Readiness::NotReady
    }
}

/// Questions that are user gates (plan selection, phase approval,
/// acceptance): they appear as their own gaps.
pub(crate) fn is_gate_question(q: &Question) -> bool {
    matches!(
        q.data.escalation,
        Some(Escalation::PlanSelection | Escalation::PhaseApproval | Escalation::Acceptance)
    )
}

/// Whether `q` is an agent's request whose answer blocks nothing: it is in
/// the inbox but holds no readiness, completion step or objective state.
pub fn blocks_nothing(q: &Question) -> bool {
    q.data
        .ticket
        .as_ref()
        .is_some_and(|t| t.blocks == accord_core::record::TicketBlocks::Nothing)
}

fn question_blocks_criterion(q: &Question, crit_id: &str, linked: &[&Task]) -> bool {
    let names = |id: &str| q.data.blocks.iter().any(|b| b == id) || q.data.subject_id == id;
    names(crit_id) || linked.iter().any(|t| names(&t.rec.id))
}
