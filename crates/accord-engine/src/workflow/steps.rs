//! Plan-driven workflow steps the service takes itself: approvals where a
//! plan has no check, the work plan where it has no breakdown, mechanical
//! integration where it has no integrate phase, what happens when a check
//! finds no accord (`on_no_accord`), and the user gates a plan adds
//! (`human.approve`, `acceptance: user`).

use accord_board::{Board, OPT_ACCEPT, OPT_APPROVE, OPT_REJECT};
use accord_core::record::{
    Approval, ApprovalState, BaselineState, BriefState, CandidateState, Escalation, Finding,
    FindingState, Kind, ObjectiveState, OutputState, Plan, PlanState, Question, QuestionOption,
    QuestionState, Ref, Route, Severity, Task, TaskCommit, TaskState, Verdict,
};
use accord_core::{IntegrationOutcome, IntegrationRequest, Persona, Record, Result};
use accord_plan::{NoAccordStep, OnNoAccord, PhaseKind, ResolvedPhase};

use super::{OPT_CONTINUE, OPT_STOP, answer_text};
use crate::wtx::{COORDINATOR, Wtx};

/// The rationale of approvals the service records where the plan has no
/// check.
pub const NO_CHECK: &str = "no check in plan";

/// Title prefix of the finding a mechanical merge conflict opens.
pub const MERGE_CONFLICT: &str = "Merge conflict";

/// Resolution prefix of findings accepted when correction rounds ran out
/// under `on_no_accord: accept`.
pub const ACCEPTED_NO_ACCORD: &str = "accepted without accord";

/// The option key of accepting the author's latest result.
pub const OPT_ACCEPT_LATEST: &str = "accept";

/// What a workflow step decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Records changed: re-derive.
    Changed,
    /// Reconcile the wanted jobs (later phases wait).
    Wait,
    /// Nothing to do and nothing to reconcile.
    Stop,
    /// This phase needs nothing; go on.
    Next,
}

/// A check that ran out of rounds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NoAccord {
    Design {
        done: i64,
        limit: i64,
    },
    Breakdown {
        done: i64,
        limit: i64,
    },
    Review {
        task_id: String,
        cycles: i64,
        limit: i64,
    },
    Correction {
        finding_id: String,
        rounds: usize,
        limit: i64,
    },
    /// The check of a custom `document` phase.
    Output {
        phase: String,
        done: i64,
        limit: i64,
    },
}

impl NoAccord {
    fn escalation(&self) -> Escalation {
        match self {
            NoAccord::Design { .. } => Escalation::DesignRounds,
            NoAccord::Breakdown { .. } => Escalation::PlanRounds,
            NoAccord::Review { .. } => Escalation::ReviewCycles,
            NoAccord::Correction { .. } => Escalation::CorrectionRounds,
            NoAccord::Output { .. } => Escalation::OutputRounds,
        }
    }

    fn what(&self) -> &'static str {
        match self {
            NoAccord::Design { .. } => "design rounds",
            NoAccord::Breakdown { .. } => "plan rounds",
            NoAccord::Review { .. } => "review cycles",
            NoAccord::Correction { .. } => "correction rounds",
            NoAccord::Output { .. } => "document rounds",
        }
    }

    /// The dispute key of this no-accord: `(what, subject)` as recorded
    /// on a dispute consultation.
    pub(crate) fn dispute_key(&self, obj: &str) -> (String, String) {
        let subject = match self {
            NoAccord::Review { task_id, .. } => task_id.clone(),
            NoAccord::Output { phase, .. } => crate::permission::output_subject(obj, phase),
            _ => obj.to_owned(),
        };
        (self.escalation().as_str().to_owned(), subject)
    }

    fn limit(&self) -> i64 {
        match self {
            NoAccord::Design { limit, .. }
            | NoAccord::Breakdown { limit, .. }
            | NoAccord::Review { limit, .. }
            | NoAccord::Correction { limit, .. }
            | NoAccord::Output { limit, .. } => *limit,
        }
    }
}

/// The options of a no-accord question: more rounds, accept the latest
/// result, stop. Free text (no option) is guidance for the author and
/// grants another round.
pub(crate) fn no_accord_options(what: &str, n: i64) -> Vec<QuestionOption> {
    vec![
        QuestionOption {
            key: OPT_CONTINUE.into(),
            label: format!("Grant another {n} {what}"),
            consequences: format!("Work continues; the limit is raised by {n} {what}."),
        },
        QuestionOption {
            key: OPT_ACCEPT_LATEST.into(),
            label: "Accept the author's latest result".into(),
            consequences:
                "The latest result counts as accepted; open objections are kept as non-blocking findings."
                    .into(),
        },
        QuestionOption {
            key: OPT_STOP.into(),
            label: "Stop and cancel the objective".into(),
            consequences:
                "The objective is cancelled; queued work is cancelled and nothing further runs."
                    .into(),
        },
    ]
}

fn approval_options(what: &str) -> Vec<QuestionOption> {
    vec![
        QuestionOption {
            key: OPT_APPROVE.into(),
            label: format!("Approve {what}"),
            consequences: "Work moves on to the next phase.".into(),
        },
        QuestionOption {
            key: OPT_REJECT.into(),
            label: "Reject it".into(),
            consequences:
                "The phase is reopened; your answer text is handed to its author as guidance."
                    .into(),
        },
    ]
}

impl Wtx<'_, '_> {
    // ------------------------------------------------------------ approvals

    /// Records an approval of `target` (at its current rev) by `per`
    /// without an assignment: the coordinator where the plan has no check
    /// or accepts a result, the user through an answer.
    pub(crate) fn approve_as(
        &mut self,
        target: &Record,
        commit: &str,
        per: Persona,
        rationale: &str,
    ) -> Result<()> {
        let appr = Approval {
            target: target.to_ref(),
            target_kind: target.kind,
            candidate_commit: commit.to_owned(),
            verdict: Verdict::Approve,
            rationale: rationale.to_owned(),
            conditions: Vec::new(),
            persona: per,
            provider: String::new(),
            assignment_id: String::new(),
        };
        let id = self.derived_id(Kind::Approval.id_prefix());
        let actor = if per == Persona::User {
            "user"
        } else {
            COORDINATOR
        };
        self.create(
            &id,
            Kind::Approval,
            "",
            ApprovalState::Recorded.as_str(),
            &appr,
            actor,
        )?;
        Ok(())
    }

    /// Approves a work plan: the plan is approved and its planned tasks
    /// become pending.
    pub(crate) fn approve_plan(
        &mut self,
        b: &Board,
        plan: &Record,
        per: Persona,
        rationale: &str,
    ) -> Result<()> {
        self.approve_as(plan, "", per, rationale)?;
        self.set_state(&plan.id, PlanState::Approved.as_str(), COORDINATOR)?;
        // A planning-only objective delivers planned tasks, never runnable work.
        if !b.has_phase(PhaseKind::Implement) {
            return Ok(());
        }
        if let Some(p) = b.plan_by_id(&plan.id) {
            for r in &p.data.tasks {
                if b.task_by_id(&r.id)
                    .is_some_and(|t| t.state == TaskState::Planned)
                {
                    self.set_state(&r.id, TaskState::Pending.as_str(), COORDINATOR)?;
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ no breakdown

    /// Without breakdown the service initially plans one task for all
    /// criteria. Subsequent plans retain approved work and add a dependent
    /// task for missing criteria. Returns whether it wrote a plan.
    pub(crate) fn auto_plan(&mut self, b: &Board) -> Result<bool> {
        let crits: Vec<String> = b
            .active_criteria()
            .iter()
            .map(|c| c.rec.id.clone())
            .collect();
        if let Some(ap) = b.approved_plan() {
            let covered = crits
                .iter()
                .all(|c| b.work_tasks().iter().any(|t| t.data.criteria.contains(c)));
            if covered {
                return Ok(false);
            }
            self.set_state(&ap.rec.id, PlanState::Superseded.as_str(), COORDINATOR)?;
        }
        let od = b.objective_data();
        let round = b.latest_plan().map_or(1, |p| p.data.round + 1);
        // A new design invalidates the work done against the old one.
        let redesigned = b.binds_baseline()
            && b.latest_plan().is_some_and(|lp| {
                b.approved_baseline()
                    .is_some_and(|bl| bl.rec.id != lp.data.baseline.id)
            });
        // Carry forward approved work unless the design has changed.
        let mut kept: Vec<Ref> = Vec::new();
        for t in b.work_tasks() {
            if !t.data.corrects_finding.is_empty() {
                if redesigned {
                    self.set_state(&t.rec.id, TaskState::Cancelled.as_str(), COORDINATOR)?;
                }
                continue;
            }
            if redesigned {
                self.set_state(&t.rec.id, TaskState::Cancelled.as_str(), COORDINATOR)?;
                continue;
            }
            if t.state == TaskState::Approved {
                kept.push(t.rec.to_ref());
            } else {
                self.set_state(&t.rec.id, TaskState::Cancelled.as_str(), COORDINATOR)?;
            }
        }
        let missing: Vec<String> = crits
            .iter()
            .filter(|c| {
                !kept.iter().any(|r| {
                    b.task_by_id(&r.id)
                        .is_some_and(|t| t.data.criteria.contains(c))
                })
            })
            .cloned()
            .collect();
        if !missing.is_empty() || kept.is_empty() {
            let task = Task {
                title: od.title.clone(),
                description: if kept.is_empty() {
                    format!(
                        "{}\n\n(The plan has no breakdown phase: this one task covers every criterion.)",
                        od.description
                    )
                } else {
                    format!(
                        "{}\n\nExtend the approved implementation to cover the additional criteria listed for this task.",
                        od.description
                    )
                },
                deps: kept.iter().map(|r| r.id.clone()).collect(),
                criteria: if kept.is_empty() {
                    crits.clone()
                } else {
                    missing
                },
                tests: "Add or update tests that check every criterion this task covers.".into(),
                ..Default::default()
            };
            let mut key = "work".to_owned();
            let mut n = 2;
            while self
                .tx
                .get_record_by_key(&self.obj_id, Kind::Task, &key)
                .is_ok()
            {
                key = format!("work-{n}");
                n += 1;
            }
            let id = self.derived_id(Kind::Task.id_prefix());
            let tr = self.create(
                &id,
                Kind::Task,
                &key,
                TaskState::Planned.as_str(),
                &task,
                COORDINATOR,
            )?;
            kept.push(tr.to_ref());
        }
        let plan = Plan {
            round,
            baseline: b
                .approved_baseline()
                .map(|bl| bl.rec.to_ref())
                .unwrap_or_default(),
            tasks: kept,
        };
        let id = self.derived_id(Kind::Plan.id_prefix());
        let pr = self.create(
            &id,
            Kind::Plan,
            "",
            PlanState::Proposed.as_str(),
            &plan,
            COORDINATOR,
        )?;
        let b2 = self.board()?;
        self.approve_plan(&b2, &pr, Persona::Coordinator, "no breakdown in plan")?;
        Ok(true)
    }

    // ------------------------------------------------------------ no integrate

    /// Without an integrate phase the service merges the approved task
    /// commits itself and records the candidate. A conflict becomes a
    /// blocking finding on the conflicting task, which goes back to its
    /// implementer on top of the commits merged before it.
    pub(crate) fn mechanical_integration(&mut self, b: &Board) -> Result<Step> {
        if b.current_candidate().is_some() {
            return Ok(Step::Next);
        }
        let live = b.live_tasks();
        if live.is_empty() || super::jobs::candidate_matches_live(b) {
            return Ok(Step::Next);
        }
        let Some(_) = self.eng.inspector() else {
            self.blocked =
                "the plan has no integrate phase and the service has no workspace to merge in"
                    .to_owned();
            return Ok(Step::Stop);
        };
        if let Err(e) = self.authorize_repository() {
            if matches!(
                e.code,
                accord_core::Code::Forbidden | accord_core::Code::Invalid
            ) {
                self.pause_for_repository(&e.message)?;
                return Ok(Step::Changed);
            }
            return Err(e);
        }
        let ordered = crate::workflow::order_by_deps(&live);
        let od = b.objective_data().clone();
        let req = IntegrationRequest {
            objective_id: self.obj_id.clone(),
            repo_path: od.repo_path.clone(),
            base_branch: od.base_branch.clone(),
            tasks: ordered
                .iter()
                .map(|t| (t.rec.id.clone(), t.data.candidate_commit.clone()))
                .collect(),
        };
        let env = accord_core::config::verification_env_name(od.overrides.as_ref()).to_owned();
        let outcome = match self
            .git
            .integrate(req, ordered.iter().map(|t| t.rec.rev).collect())?
        {
            Ok(o) => o,
            Err(e) => {
                self.blocked = format!("mechanical integration failed: {}", e.message);
                return Ok(Step::Stop);
            }
        };
        for c in b.candidates() {
            if c.state != CandidateState::Superseded {
                self.set_state(&c.rec.id, CandidateState::Superseded.as_str(), COORDINATOR)?;
            }
        }
        let commits = |upto: Option<&str>| -> Vec<TaskCommit> {
            ordered
                .iter()
                .take_while(|t| upto.is_none_or(|id| t.rec.id != id))
                .map(|t| TaskCommit {
                    task_id: t.rec.id.clone(),
                    rev: t.rec.rev,
                    commit: t.data.candidate_commit.clone(),
                })
                .collect()
        };
        let id = self.derived_id(Kind::Candidate.id_prefix());
        match outcome {
            IntegrationOutcome::Merged { commit, branch } => {
                let cand = accord_core::record::Candidate {
                    commit,
                    branch,
                    tasks: commits(None),
                    build_command: String::new(),
                    environment: env,
                    build_result: accord_core::record::BuildResult::Skipped,
                    build_log: None,
                    notes: "merged by the service; build skipped (the plan has no integrate phase)"
                        .into(),
                };
                self.create(
                    &id,
                    Kind::Candidate,
                    "",
                    CandidateState::Merged.as_str(),
                    &cand,
                    COORDINATOR,
                )?;
            }
            IntegrationOutcome::Conflict {
                task_id,
                commit,
                branch,
                detail,
            } => {
                let cand = accord_core::record::Candidate {
                    commit: commit.clone(),
                    branch,
                    tasks: commits(Some(&task_id)),
                    build_command: String::new(),
                    environment: env,
                    build_result: accord_core::record::BuildResult::Skipped,
                    build_log: None,
                    notes: format!("merging task {task_id} conflicted"),
                };
                let cr = self.create(
                    &id,
                    Kind::Candidate,
                    "",
                    CandidateState::MergeFailed.as_str(),
                    &cand,
                    COORDINATOR,
                )?;
                let title = b
                    .task_by_id(&task_id)
                    .map(|t| t.data.title.clone())
                    .unwrap_or_default();
                let f = Finding {
                    title: format!("{MERGE_CONFLICT}: task {task_id} ({title:?})"),
                    detail: format!(
                        "Merging the task's commit on top of the other approved tasks ({commit}) conflicted. Rebase the task's work onto that commit and resolve the conflict.\n\n{detail}"
                    ),
                    route: Route::Code,
                    severity: Severity::Blocking,
                    criteria: Vec::new(),
                    task_id: task_id.clone(),
                    phase: String::new(),
                    candidate_id: cr.id.clone(),
                    source: COORDINATOR.to_owned(),
                    corrective_task_id: task_id.clone(),
                    question_id: String::new(),
                    resolution: String::new(),
                };
                let fid = self.derived_id(Kind::Finding.id_prefix());
                self.create(
                    &fid,
                    Kind::Finding,
                    "",
                    FindingState::Routed.as_str(),
                    &f,
                    COORDINATOR,
                )?;
                if let Some(t) = b.task_by_id(&task_id) {
                    let mut d = t.data.clone();
                    d.base_commit = commit;
                    d.candidate_commit.clear();
                    d.corrects_finding.clone_from(&fid);
                    self.update(&task_id, TaskState::Implementing.as_str(), &d, COORDINATOR)?;
                }
            }
        }
        Ok(Step::Changed)
    }

    // ------------------------------------------------------------ no accord

    /// A check ran out of rounds: the phase's `on_no_accord` decides.
    pub(crate) fn no_accord(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        what: NoAccord,
    ) -> Result<Step> {
        let correction = matches!(what, NoAccord::Correction { .. });
        let (key, subject) = what.dispute_key(&self.obj_id);
        if b.open_dispute(&key, &subject).is_some() {
            // A consulted agent is ruling: reconcile its job and wait.
            return Ok(Step::Wait);
        }
        // The effective chain: consult steps naming a phase absent from
        // this objective (or a manager that cannot rule) are passed over.
        let chain = b
            .plan()
            .and_then(|p| p.effective_no_accord(&phase.id, correction))
            .unwrap_or_default()
            .normalized();
        let k = b
            .disputes(&key, &subject)
            .into_iter()
            .filter(|c| c.state != accord_core::record::ConsultationState::Withdrawn)
            .count();
        let step = chain
            .steps()
            .get(k)
            .cloned()
            .unwrap_or(NoAccordStep::AskHuman);
        let on = match step {
            NoAccordStep::Consult(target) => {
                let pos = crate::consult::positions(b, &what);
                self.open_dispute(&phase.id, &key, &subject, k, &target, pos)?;
                return Ok(Step::Changed);
            }
            s => s.terminal().unwrap_or(OnNoAccord::AskHuman),
        };
        match on {
            OnNoAccord::AskHuman => {
                let q = self.no_accord_question(b, &what);
                Ok(if self.escalate(b, q)? {
                    Step::Changed
                } else {
                    Step::Stop
                })
            }
            OnNoAccord::Fail => {
                self.fail_objective(&format!(
                    "{} exhausted in phase {} (on_no_accord: fail)",
                    what.what(),
                    phase.id
                ))?;
                Ok(Step::Changed)
            }
            OnNoAccord::Accept => {
                self.accept_latest(b, &what, Persona::Coordinator, "")?;
                Ok(Step::Changed)
            }
        }
    }

    fn no_accord_question(&self, b: &Board, what: &NoAccord) -> Question {
        let mut q = self.no_accord_question_text(what);
        q.escalation = Some(what.escalation());
        if q.accepts_text_only() {
            q.context
                .push_str(" Answer with text alone to hand the author guidance for another round.");
        }
        if let NoAccord::Correction { finding_id, .. } = what {
            super::correction::describe_exception(b, &mut q, finding_id);
        }
        q
    }

    fn no_accord_question_text(&self, what: &NoAccord) -> Question {
        let n = what.limit();
        let options = no_accord_options(what.what(), n);
        match what {
            NoAccord::Design { done, .. } => Question {
                title: "Design rounds exhausted".into(),
                context: format!(
                    "The architect and challenger have not converged after {done} design rounds. Both positions are in the design and decisions views."
                ),
                options,
                recommendation: "Read the latest challenge; continue if the disagreement looks resolvable, otherwise stop.".into(),
                escalation: Some(Escalation::DesignRounds),
                subject_id: self.obj_id.clone(),
                ..Default::default()
            },
            NoAccord::Breakdown { done, .. } => Question {
                title: "Plan rounds exhausted".into(),
                context: format!(
                    "The planner and architect have not agreed on a plan after {done} rounds."
                ),
                options,
                recommendation: "Read the architect's latest challenge; continue if it looks resolvable.".into(),
                escalation: Some(Escalation::PlanRounds),
                subject_id: self.obj_id.clone(),
                ..Default::default()
            },
            NoAccord::Review { task_id, cycles, .. } => Question {
                title: format!("Task {task_id} reached its review-cycle limit"),
                context: format!(
                    "Task {task_id} has been challenged in review {cycles} times. The latest dissent is in the decisions view."
                ),
                options,
                recommendation: "Read the reviewer's latest challenge; continue if the remaining disagreement looks resolvable.".into(),
                escalation: Some(Escalation::ReviewCycles),
                subject_id: task_id.clone(),
                ..Default::default()
            },
            NoAccord::Output { phase, done, .. } => Question {
                title: format!("Phase {phase}: document rounds exhausted"),
                context: format!(
                    "The author and checker of phase {phase} have not converged after {done} rounds. The latest document and the checker's challenge are in the design and decisions views."
                ),
                options,
                recommendation: "Read the checker's latest challenge; continue if the disagreement looks resolvable, otherwise accept the latest document or stop.".into(),
                escalation: Some(Escalation::OutputRounds),
                subject_id: crate::permission::output_subject(&self.obj_id, phase),
                ..Default::default()
            },
            NoAccord::Correction {
                finding_id, rounds, ..
            } => Question {
                title: "Correction rounds exhausted".into(),
                context: format!(
                    "Verification has sent work back for correction {rounds} times; finding {finding_id} needs another round."
                ),
                options,
                recommendation: "Look at the failing criteria in the acceptance view; continue if the failures look fixable, or accept an exception.".into(),
                escalation: Some(Escalation::CorrectionRounds),
                subject_id: self.obj_id.clone(),
                ..Default::default()
            },
        }
    }

    /// Fails the objective (sticky until a job is retried).
    pub(crate) fn fail_objective(&mut self, reason: &str) -> Result<()> {
        let reason = reason.to_owned();
        let why = format!("objective failed: {reason}");
        self.set_objective(Some(ObjectiveState::Failed), COORDINATOR, |o| {
            o.status_reason = reason;
        })?;
        self.cancel_queued_jobs(&why)
    }

    /// Accepts the author's latest result after a check found no accord:
    /// the coordinator (`on_no_accord: accept`) or the user (an answer)
    /// approves it, and the open objections become non-blocking findings.
    /// For corrections only the user can accept: failing criteria are
    /// covered by an exception; automatically the findings are set aside
    /// but failing criteria still block (agreement never overrides a
    /// failing check).
    pub(crate) fn accept_latest(
        &mut self,
        b: &Board,
        what: &NoAccord,
        per: Persona,
        note: &str,
    ) -> Result<()> {
        let who = if per == Persona::User {
            "the user"
        } else {
            "the coordinator (on_no_accord: accept)"
        };
        let why = format!("accepted by {who} after the {} ran out{note}", what.what());
        match what {
            NoAccord::Design { .. } => {
                let Some(lb) = b.latest_baseline() else {
                    return Ok(());
                };
                if !matches!(
                    lb.state,
                    BaselineState::Proposed | BaselineState::Challenged
                ) {
                    return Ok(());
                }
                self.objections(b, &lb.rec.id, Route::Interface, "")?;
                self.approve_as(&lb.rec, "", per, &why)?;
                self.set_state(&lb.rec.id, BaselineState::Approved.as_str(), COORDINATOR)?;
            }
            NoAccord::Breakdown { .. } => {
                let Some(lp) = b.latest_plan() else {
                    return Ok(());
                };
                if !matches!(lp.state, PlanState::Proposed | PlanState::Challenged) {
                    return Ok(());
                }
                self.objections(b, &lp.rec.id, Route::Interface, "")?;
                let rec = lp.rec.clone();
                self.approve_plan(b, &rec, per, &why)?;
            }
            NoAccord::Review { task_id, .. } => {
                let Some(t) = b.task_by_id(task_id) else {
                    return Ok(());
                };
                if t.data.candidate_commit.is_empty() {
                    return Ok(());
                }
                self.objections(b, task_id, Route::Code, task_id)?;
                let commit = t.data.candidate_commit.clone();
                let rec = t.rec.clone();
                self.approve_as(&rec, &commit, per, &why)?;
                self.set_state(task_id, TaskState::Approved.as_str(), COORDINATOR)?;
            }
            NoAccord::Output { phase, .. } => {
                let Some(o) = b.output_for_phase(phase) else {
                    return Ok(());
                };
                if !matches!(o.state, OutputState::Proposed | OutputState::Challenged) {
                    return Ok(());
                }
                self.objections_in(b, &o.rec.id, Route::Interface, "", phase)?;
                let rec = o.rec.clone();
                let mut d = o.data.clone();
                d.accepted_round = d.round;
                self.approve_as(&rec, "", per, &why)?;
                self.update(&rec.id, OutputState::Approved.as_str(), &d, COORDINATOR)?;
            }
            NoAccord::Correction { finding_id, .. } => {
                // Human answers use the pinned scope in accept_correction.
                if let Some(f) = b.finding_by_id(finding_id) {
                    // Still blocking in kind (so no duplicate is derived),
                    // but set aside; failing criteria keep blocking.
                    let mut d = f.data.clone();
                    d.resolution = format!(
                        "{ACCEPTED_NO_ACCORD}: {why}; a failing check still blocks completion"
                    );
                    self.update(finding_id, FindingState::Accepted.as_str(), &d, COORDINATOR)?;
                }
            }
        }
        Ok(())
    }

    /// Records the checker's latest objections to `target` as non-blocking
    /// findings.
    fn objections(&mut self, b: &Board, target: &str, route: Route, task_id: &str) -> Result<()> {
        self.objections_in(b, target, route, task_id, "")
    }

    /// [`Self::objections`], about custom phase `phase` (if not empty).
    fn objections_in(
        &mut self,
        b: &Board,
        target: &str,
        route: Route,
        task_id: &str,
        phase: &str,
    ) -> Result<()> {
        let latest = b
            .approvals_for(target)
            .into_iter()
            .filter(|a| a.data.verdict == Verdict::Challenge)
            .max_by(|x, y| {
                x.rec
                    .created_at
                    .cmp(&y.rec.created_at)
                    .then_with(|| x.rec.id.cmp(&y.rec.id))
            });
        let Some(a) = latest else {
            return Ok(());
        };
        let mut detail = a.data.rationale.clone();
        for c in &a.data.conditions {
            detail.push_str("\n- ");
            detail.push_str(c);
        }
        let f = Finding {
            title: format!("Open objection to {target} (accepted without accord)"),
            detail,
            route,
            severity: Severity::NonBlocking,
            criteria: Vec::new(),
            task_id: task_id.to_owned(),
            phase: phase.to_owned(),
            candidate_id: String::new(),
            source: COORDINATOR.to_owned(),
            corrective_task_id: String::new(),
            question_id: String::new(),
            resolution: String::new(),
        };
        let id = self.derived_id(Kind::Finding.id_prefix());
        self.create(
            &id,
            Kind::Finding,
            "",
            FindingState::Open.as_str(),
            &f,
            COORDINATOR,
        )?;
        Ok(())
    }

    // ------------------------------------------------------------ user gates

    /// When the phase's `human` rule requires it for its accepted result
    /// ([`Board::human_needed`]: `always`, or a `when` condition over the
    /// difficulty, the declared outputs, the rounds and consultations),
    /// raises the approval questions.
    pub(crate) fn gate(&mut self, b: &Board, phase: &ResolvedPhase) -> Result<Step> {
        if !b.human_needed(phase) {
            return Ok(Step::Next);
        }
        let mut asked = false;
        for s in b.approval_subjects(phase) {
            if b.user_answered(Escalation::PhaseApproval, &s, OPT_APPROVE) {
                continue;
            }
            asked |= self.ask_phase_approval(b, phase, &s, Vec::new())?;
        }
        Ok(if asked { Step::Changed } else { Step::Stop })
    }

    /// Raises one `phase_approval` question (once per subject).
    pub(crate) fn ask_phase_approval(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        subject: &str,
        blocks: Vec<String>,
    ) -> Result<bool> {
        if b.user_answered(Escalation::PhaseApproval, subject, OPT_APPROVE)
            || b.user_answered(Escalation::PhaseApproval, subject, OPT_REJECT)
        {
            return Ok(false);
        }
        let what = subject.split_once(':').map_or(subject, |(_, r)| r);
        let q = Question {
            title: format!("Approve the result of phase {}", phase.id),
            context: format!(
                "The plan asks you to approve the {} phase's accepted result before work moves on: {what}. Reject with text to reopen the phase with your text as guidance.",
                phase.kind
            ),
            options: approval_options(what),
            recommendation: "Review the result in the board views, then approve or reject.".into(),
            blocks,
            escalation: Some(Escalation::PhaseApproval),
            subject_id: subject.to_owned(),
            ..Default::default()
        };
        self.escalate(b, q)
    }

    /// With `acceptance: user`, asks the user to accept the result once
    /// every phase is done.
    pub(crate) fn acceptance_step(&mut self, b: &Board) -> Result<bool> {
        if b.acceptance_mode() != accord_plan::Acceptance::User || b.user_accepted() {
            return Ok(false);
        }
        let (_, gaps) = b.readiness();
        if gaps.iter().any(|g| {
            g.kind != accord_board::GapKind::Acceptance
                && !(g.exceptable && g.exception_id.is_some())
        }) {
            return Ok(false);
        }
        let Some(subject) = b.acceptance_subject() else {
            return Ok(false);
        };
        if b.user_answered(Escalation::Acceptance, &subject, OPT_REJECT) {
            return Ok(false);
        }
        let what = subject.split_once(':').map_or(subject.as_str(), |(_, r)| r);
        let q = Question {
            title: "Accept the result".into(),
            context: format!(
                "Every phase of the plan is done; the plan's acceptance is yours. The result is {what}. Reject with text to reopen the last authoring phase with your text as guidance."
            ),
            options: vec![
                QuestionOption {
                    key: OPT_ACCEPT.into(),
                    label: "Accept the result".into(),
                    consequences: "The objective completes.".into(),
                },
                QuestionOption {
                    key: OPT_REJECT.into(),
                    label: "Reject it".into(),
                    consequences:
                        "The last authoring phase is reopened with your answer text as guidance."
                            .into(),
                },
            ],
            recommendation: "Try the result, then accept or reject.".into(),
            escalation: Some(Escalation::Acceptance),
            subject_id: subject.clone(),
            ..Default::default()
        };
        self.escalate(b, q)
    }

    /// Applies a `phase_approval` answer: a rejection reopens the phase.
    pub(crate) fn on_phase_approval(&mut self, q: &Question, qid: &str) -> Result<()> {
        let key = q
            .answer
            .as_ref()
            .map(|a| a.option_key.as_str())
            .unwrap_or_default();
        if key != OPT_REJECT {
            return Ok(());
        }
        let b = self.board()?;
        if !b.approval_subject_current(&q.subject_id) {
            return Ok(());
        }
        let Some((phase_id, rest)) = q.subject_id.split_once(':') else {
            return Ok(());
        };
        let Some(phase) = b.plan().and_then(|p| p.phase_by_id(phase_id)).cloned() else {
            return Ok(());
        };
        let record = rest.split_once('@').map_or(rest, |(r, _)| r).to_owned();
        self.reopen(
            &b,
            &phase,
            &record,
            &format!("rejected by the user at question {qid}: {}", answer_text(q)),
        )
    }

    /// Applies an `acceptance` answer: a rejection reopens the last
    /// authoring phase.
    pub(crate) fn on_acceptance(&mut self, q: &Question, qid: &str) -> Result<()> {
        let key = q
            .answer
            .as_ref()
            .map(|a| a.option_key.as_str())
            .unwrap_or_default();
        if key != OPT_REJECT {
            return Ok(());
        }
        let b = self.board()?;
        if b.acceptance_subject().as_ref() != Some(&q.subject_id) {
            return Ok(());
        }
        let Some(plan) = b.plan().cloned() else {
            return Ok(());
        };
        let Some(phase) = plan
            .phases
            .iter()
            .rev()
            .find(|p| {
                p.kind.is_custom() || p.kind.builtin().is_some_and(|k| k <= PhaseKind::Implement)
            })
            .cloned()
        else {
            return Ok(());
        };
        let record = match phase.kind.builtin() {
            Some(PhaseKind::Research) => b.brief().map(|x| x.rec.id.clone()),
            Some(PhaseKind::Design) => b.approved_baseline().map(|x| x.rec.id.clone()),
            Some(PhaseKind::Breakdown) => b.approved_plan().map(|x| x.rec.id.clone()),
            None if phase.is_document() => b.output_for_phase(&phase.id).map(|x| x.rec.id.clone()),
            _ => b.current_candidate().map(|x| x.rec.id.clone()),
        }
        .unwrap_or_default();
        self.reopen(
            &b,
            &phase,
            &record,
            &format!("rejected by the user at question {qid}: {}", answer_text(q)),
        )
    }

    /// Reopens `phase` after the user rejected its result `record`; the
    /// answer reaches the author as guidance (job inputs carry answers).
    fn reopen(&mut self, b: &Board, phase: &ResolvedPhase, record: &str, why: &str) -> Result<()> {
        let Some(kind) = phase.kind.builtin() else {
            return self.reopen_custom(b, phase, record, why);
        };
        match kind {
            PhaseKind::Research => {
                if let Some(br) = b.brief()
                    && br.state == BriefState::Current
                {
                    self.set_state(&br.rec.id, BriefState::Invalidated.as_str(), COORDINATOR)?;
                }
            }
            PhaseKind::Design => self.supersede_design(b)?,
            PhaseKind::Breakdown => {
                for p in b.plans() {
                    if p.state != PlanState::Superseded {
                        self.set_state(&p.rec.id, PlanState::Superseded.as_str(), COORDINATOR)?;
                    }
                }
            }
            PhaseKind::Implement => {
                if let Some(t) = b.task_by_id(record) {
                    if t.state == TaskState::Approved {
                        self.set_state(record, TaskState::Implementing.as_str(), COORDINATOR)?;
                    }
                } else {
                    // The whole result (acceptance): corrective work on the
                    // current candidate.
                    let f = Finding {
                        title: "The user rejected the result".into(),
                        detail: why.to_owned(),
                        route: Route::Code,
                        severity: Severity::Blocking,
                        criteria: Vec::new(),
                        task_id: String::new(),
                        phase: String::new(),
                        candidate_id: record.to_owned(),
                        source: COORDINATOR.to_owned(),
                        corrective_task_id: String::new(),
                        question_id: String::new(),
                        resolution: String::new(),
                    };
                    let id = self.derived_id(Kind::Finding.id_prefix());
                    self.create(
                        &id,
                        Kind::Finding,
                        "",
                        FindingState::Open.as_str(),
                        &f,
                        COORDINATOR,
                    )?;
                }
            }
            PhaseKind::Integrate => {
                if let Some(c) = b.candidate_by_id(record)
                    && c.state != CandidateState::Superseded
                {
                    self.set_state(record, CandidateState::Superseded.as_str(), COORDINATOR)?;
                }
            }
            PhaseKind::Verify => {
                let f = Finding {
                    title: "The user rejected the verified result".into(),
                    detail: why.to_owned(),
                    route: Route::Code,
                    severity: Severity::Blocking,
                    criteria: Vec::new(),
                    task_id: String::new(),
                    phase: String::new(),
                    candidate_id: record.to_owned(),
                    source: COORDINATOR.to_owned(),
                    corrective_task_id: String::new(),
                    question_id: String::new(),
                    resolution: String::new(),
                };
                let id = self.derived_id(Kind::Finding.id_prefix());
                self.create(
                    &id,
                    Kind::Finding,
                    "",
                    FindingState::Open.as_str(),
                    &f,
                    COORDINATOR,
                )?;
            }
        }
        Ok(())
    }

    /// Reopens custom phase `phase` after the user rejected its result
    /// `record`: a document goes back to its author (a new revision
    /// follows); an approved task of a `changes` phase goes back to
    /// implementation; the whole result (acceptance) becomes a blocking
    /// finding about the phase, which opens a corrective task in it.
    fn reopen_custom(
        &mut self,
        b: &Board,
        phase: &ResolvedPhase,
        record: &str,
        why: &str,
    ) -> Result<()> {
        if phase.is_document() {
            if let Some(o) = b.output_for_phase(&phase.id)
                && o.state != OutputState::Reopened
            {
                self.set_state(&o.rec.id, OutputState::Reopened.as_str(), COORDINATOR)?;
            }
            return Ok(());
        }
        if let Some(t) = b.task_by_id(record) {
            if t.state == TaskState::Approved {
                self.set_state(record, TaskState::Implementing.as_str(), COORDINATOR)?;
            }
            return Ok(());
        }
        let f = Finding {
            title: format!("The user rejected the result of phase {}", phase.id),
            detail: why.to_owned(),
            route: Route::Code,
            severity: Severity::Blocking,
            criteria: Vec::new(),
            task_id: String::new(),
            phase: phase.id.clone(),
            candidate_id: record.to_owned(),
            source: COORDINATOR.to_owned(),
            corrective_task_id: String::new(),
            question_id: String::new(),
            resolution: String::new(),
        };
        let id = self.derived_id(Kind::Finding.id_prefix());
        self.create(
            &id,
            Kind::Finding,
            "",
            FindingState::Open.as_str(),
            &f,
            COORDINATOR,
        )?;
        Ok(())
    }

    /// A question that no longer names the same decision must not block
    /// the workflow. Settling will ask again if the decision is still due.
    pub(crate) fn withdraw_stale_questions(&mut self, b: &Board) -> Result<bool> {
        let mut changed = false;
        for q in b.open_questions() {
            let stale = match q.data.escalation {
                Some(Escalation::CorrectionRounds) => !super::correction::current(b, &q.data),
                Some(Escalation::PhaseApproval) => q
                    .data
                    .subject_id
                    .split_once(':')
                    .and_then(|(id, _)| b.plan()?.phase_by_id(id))
                    .is_some_and(|phase| {
                        (phase.is_changes() || phase.kind.builtin() == Some(PhaseKind::Implement))
                            && !b.approval_subject_current(&q.data.subject_id)
                    }),
                Some(Escalation::Acceptance) => {
                    b.acceptance_mode() != accord_plan::Acceptance::User
                        || b.acceptance_subject().as_ref() != Some(&q.data.subject_id)
                }
                _ => false,
            };
            if stale {
                self.set_state(&q.rec.id, QuestionState::Withdrawn.as_str(), COORDINATOR)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Applies a no-accord answer other than stop: `accept` accepts the
    /// latest result; `continue` and guidance grant rounds (counted by
    /// `grants`).
    pub(crate) fn on_no_accord_answer(&mut self, qid: &str, q: &Question) -> Result<()> {
        let Some(a) = &q.answer else {
            return Ok(());
        };
        let b = self.board()?;
        let note = if a.text.is_empty() {
            String::new()
        } else {
            format!(": {}", a.text)
        };
        let what = match q.escalation {
            Some(Escalation::DesignRounds) => NoAccord::Design { done: 0, limit: 0 },
            Some(Escalation::PlanRounds) => NoAccord::Breakdown { done: 0, limit: 0 },
            Some(Escalation::ReviewCycles) => NoAccord::Review {
                task_id: q.subject_id.clone(),
                cycles: 0,
                limit: 0,
            },
            Some(Escalation::CorrectionRounds) => {
                if a.option_key != OPT_ACCEPT_LATEST {
                    return Ok(());
                }
                // Check again inside the answer transaction (including
                // legacy unpinned questions and multi-change reports).
                if let Some(scope) = &q.correction
                    && super::correction::current(&b, q)
                {
                    return self.accept_correction(&b, scope, &note);
                }
                let mut stale = q.clone();
                stale.answer = None;
                self.update(qid, QuestionState::Withdrawn.as_str(), &stale, COORDINATOR)?;
                return Ok(());
            }
            Some(Escalation::OutputRounds) => NoAccord::Output {
                phase: q
                    .subject_id
                    .split_once(':')
                    .map_or("", |(_, p)| p)
                    .to_owned(),
                done: 0,
                limit: 0,
            },
            _ => return Ok(()),
        };
        if a.option_key == OPT_ACCEPT_LATEST {
            return self.accept_latest(&b, &what, Persona::User, &note);
        }
        if let NoAccord::Review { task_id, .. } = &what
            && let Ok(t) = self.tx.get_record(task_id)
            && t.state == TaskState::Escalated.as_str()
        {
            self.set_state(&t.id, TaskState::Implementing.as_str(), COORDINATOR)?;
        }
        Ok(())
    }

    /// Whether the objective is stuck because correction rounds ran out
    /// under `on_no_accord: accept` while required criteria still fail.
    pub(crate) fn stuck_after_accept(&self, b: &Board) -> bool {
        b.findings().iter().any(|f| {
            f.state == FindingState::Accepted && f.data.resolution.starts_with(ACCEPTED_NO_ACCORD)
        }) && b
            .acceptance()
            .iter()
            .any(|c| c.required && c.status == accord_board::CriterionStatus::Failed && !c.excepted)
    }

    /// Withdraws open questions of `esc`.
    pub(crate) fn withdraw_questions(&mut self, esc: Escalation) -> Result<()> {
        for r in self.tx.list_records(&self.obj_id, &[Kind::Question])? {
            if r.state != QuestionState::Open.as_str() {
                continue;
            }
            let q = r.decode::<Question>()?;
            if q.escalation == Some(esc) {
                self.set_state(&r.id, QuestionState::Withdrawn.as_str(), COORDINATOR)?;
            }
        }
        Ok(())
    }
}
