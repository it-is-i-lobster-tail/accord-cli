//! The six views.
//!
//! Views are serialisable structs meant to be read by an LLM in a chat app
//! and relayed to the user. They carry IDs and revs (needed to act: answer a
//! question, accept an exception, retry a job) plus short human strings. List
//! views keep long bodies out; the design view is the one place section
//! bodies appear. Every list serialises as `[]`, never `null`; JSON field
//! names are those of the Go views.

use std::collections::{BTreeMap, HashMap};

use accord_core::record::{
    Answer, ApprovalState, ArtifactRef, BaselineState, BriefState, BuildResult, CandidateState,
    CheckResult, Escalation, ExceptionState, FindingState, Kind, ObjectiveState, OutputState,
    Phase, PlanState, QuestionOption, QuestionState, Readiness, Record, Ref, Route, SectionState,
    Severity, Source, TaskCommit, TaskState, Verdict,
};
use accord_core::service::ViewName;
use accord_core::timefmt::{GO_ZERO, format_rfc3339};
use accord_core::{
    Assignment, AssignmentState, Attempt, AttemptState, Error, Job, JobKind, JobState, Persona,
    Result,
};
use serde::Serialize;

use crate::acceptance::{CriterionAcceptance, CriterionStatus, Gap, newest};
use crate::board::{Board, Evidence, Finding, Question, Task, by_round_desc};
use crate::text::{colon, q, short, truncate, whole_seconds};

/// One rendered view.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum View {
    /// `overview`.
    Overview(OverviewView),
    /// `design`.
    Design(DesignView),
    /// `decisions`.
    Decisions(DecisionsView),
    /// `work`.
    Work(WorkView),
    /// `findings`.
    Findings(FindingsView),
    /// `acceptance`.
    Acceptance(AcceptanceView),
}

impl View {
    /// The view as a JSON value.
    pub fn to_value(&self) -> Result<serde_json::Value> {
        serde_json::to_value(self).map_err(|e| Error::internal(format!("encode view: {e}")))
    }
}

fn is_empty_str(s: &str) -> bool {
    s.is_empty()
}

// ---------------------------------------------------------------- shared items

/// A record reference with its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordRef {
    /// Record ID.
    pub id: String,
    /// Current rev.
    pub rev: i64,
    /// Current state.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub state: String,
}

impl From<&Record> for RecordRef {
    fn from(r: &Record) -> Self {
        RecordRef {
            id: r.id.clone(),
            rev: r.rev,
            state: r.state.clone(),
        }
    }
}

/// A question as shown in views.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuestionItem {
    /// Question ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// State.
    pub state: QuestionState,
    /// Title.
    pub title: String,
    /// Context.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub context: String,
    /// Options.
    pub options: Vec<QuestionOption>,
    /// A nonblank reply can be submitted without choosing an option.
    pub accepts_text_only: bool,
    /// Asker's recommendation.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub recommendation: String,
    /// Blocked record IDs, `["whole objective"]`, `["part: <name>"]` for an
    /// agent request that blocks a named part, or empty when it blocks
    /// nothing.
    pub blocked_work: Vec<String>,
    /// Why the engine raised it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub escalation: Option<Escalation>,
    /// The escalation's subject.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject_id: String,
    /// The asker.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// The user's answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    /// The label of the chosen option.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub answered_label: String,
    /// `interface_request` questions: what was asked (`request`), the YAML
    /// `diff`, whether saving is offered (`file`, `comments_lost`,
    /// `file_note`), the outcome and whether a supply job is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<serde_json::Value>,
}

/// A finding as shown in views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingItem {
    /// Finding ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// State.
    pub state: FindingState,
    /// Title.
    pub title: String,
    /// Detail (truncated).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Route.
    pub route: Route,
    /// Severity.
    pub severity: Severity,
    /// Affected criteria.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
    /// Affected task.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    /// Affected candidate.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub candidate_id: String,
    /// Reporter.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// Corrective task.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub corrective_task_id: String,
    /// User question raised for it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub question_id: String,
    /// Resolution (truncated).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub resolution: String,
    /// The accepted exception covering it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub exception_id: String,
}

/// A job as shown in views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobItem {
    /// Job ID.
    pub id: String,
    /// Kind.
    pub kind: JobKind,
    /// State.
    pub state: JobState,
    /// Subject record.
    pub subject_id: String,
    /// Subject rev when queued.
    pub subject_rev: i64,
    /// Round.
    pub round: i64,
    /// `"used/max"` attempts since the last user retry.
    pub attempts: String,
    /// The assignment's persona (else the kind's).
    pub persona: Persona,
    /// The plan's agent name the assignment runs as.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// Assignment.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub assignment_id: String,
    /// The assignment's provider.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    /// The assignment's model.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Retry backoff (queued jobs only), RFC 3339.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub not_before: String,
    /// Last error (truncated).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// An attempt as shown in views.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AttemptItem {
    /// Attempt ID.
    pub id: String,
    /// 1-based number.
    pub n: i64,
    /// State.
    pub state: AttemptState,
    /// Start, RFC 3339.
    #[serde(rename = "started_at", skip_serializing_if = "String::is_empty")]
    pub started: String,
    /// End, RFC 3339.
    #[serde(rename = "ended_at", skip_serializing_if = "String::is_empty")]
    pub ended: String,
    /// Cost.
    pub cost_usd: f64,
    /// Error (truncated).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Log artifact hash.
    #[serde(rename = "log_sha256", skip_serializing_if = "String::is_empty")]
    pub log_sha: String,
}

fn attempt_item(a: &Attempt) -> AttemptItem {
    AttemptItem {
        id: a.id.clone(),
        n: a.n,
        state: a.state,
        started: if a.started_at == GO_ZERO {
            String::new()
        } else {
            whole_seconds(format_rfc3339(a.started_at))
        },
        ended: a
            .ended_at
            .filter(|t| *t != GO_ZERO)
            .map(|t| whole_seconds(format_rfc3339(t)))
            .unwrap_or_default(),
        cost_usd: a.cost_usd,
        error: truncate(&a.error, 200),
        log_sha: a.log.as_ref().map(|l| l.sha256.clone()).unwrap_or_default(),
    }
}

fn is_active_job(j: &Job) -> bool {
    matches!(j.state, JobState::Queued | JobState::Running)
}

impl Board {
    fn question_item(&self, qn: &Question) -> QuestionItem {
        let d = &qn.data;
        let answered_label = d
            .answer
            .as_ref()
            .and_then(|a| {
                d.options
                    .iter()
                    .rev() // Go keeps the last matching option's label
                    .find(|o| o.key == a.option_key)
            })
            .map(|o| o.label.clone())
            .unwrap_or_default();
        QuestionItem {
            id: qn.rec.id.clone(),
            rev: qn.rec.rev,
            state: qn.state,
            title: d.title.clone(),
            context: d.context.clone(),
            options: d.options.clone(),
            accepts_text_only: d.accepts_text_only(),
            recommendation: d.recommendation.clone(),
            blocked_work: match &d.ticket {
                // An agent's request holds only its own job: nothing, the
                // named part, or its result.
                Some(t) if t.blocks == accord_core::record::TicketBlocks::Nothing => Vec::new(),
                Some(t) if !t.part.is_empty() => vec![format!("part: {}", t.part)],
                _ if d.blocks.is_empty() => vec!["whole objective".to_owned()],
                _ => d.blocks.clone(),
            },
            escalation: d.escalation,
            subject_id: d.subject_id.clone(),
            source: d.source.clone(),
            answer: d.answer.clone(),
            answered_label,
            interface: self.interface_item(qn),
        }
    }

    /// The interface-request part of a question item.
    fn interface_item(&self, qn: &Question) -> Option<serde_json::Value> {
        let a: crate::InterfaceAsk = serde_json::from_value(qn.data.interface.clone()?).ok()?;
        Some(serde_json::json!({
            "asker_phase": a.asker_phase,
            "request": a.request,
            "why": a.why,
            "without_it": a.without_it,
            "diff": a.diff,
            "save_offered": a.file.is_some(),
            "comments_lost": a.file.as_ref().is_some_and(|f| f.comments_lost),
            "file_note": a.file_note,
            "supplier_finished": a.supplier_finished,
            "outcome": a.outcome,
            "commit": a.commit,
            "supply_pending": a.supply_pending(self),
        }))
    }

    fn finding_item(&self, f: &Finding) -> FindingItem {
        let d = &f.data;
        FindingItem {
            id: f.rec.id.clone(),
            rev: f.rec.rev,
            state: f.state,
            title: d.title.clone(),
            detail: truncate(&d.detail, 240),
            route: d.route,
            severity: d.severity,
            criteria: d.criteria.clone(),
            task_id: d.task_id.clone(),
            candidate_id: d.candidate_id.clone(),
            source: d.source.clone(),
            corrective_task_id: d.corrective_task_id.clone(),
            question_id: d.question_id.clone(),
            resolution: truncate(&d.resolution, 240),
            exception_id: self
                .exception_covering(&f.rec.id)
                .map(|e| e.rec.id.clone())
                .unwrap_or_default(),
        }
    }

    fn job_item(&self, j: &Job) -> JobItem {
        let asg = self.assignment(&j.assignment_id);
        JobItem {
            id: j.id.clone(),
            kind: j.kind,
            state: j.state,
            subject_id: j.subject_id.clone(),
            subject_rev: j.subject_rev,
            round: j.round,
            attempts: format!("{}/{}", j.attempts_used(), j.max_attempts),
            persona: asg.map_or(j.kind.persona(), |a| a.persona),
            agent: asg.map(|a| a.agent.clone()).unwrap_or_default(),
            assignment_id: j.assignment_id.clone(),
            provider: asg.map(|a| a.provider.clone()).unwrap_or_default(),
            model: asg.map(|a| a.model.clone()).unwrap_or_default(),
            not_before: if j.state == JobState::Queued && j.not_before != GO_ZERO {
                whole_seconds(format_rfc3339(j.not_before))
            } else {
                String::new()
            },
            error: truncate(&j.error, 200),
        }
    }
}

// ---------------------------------------------------------------- overview

/// The objective's budget.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Budget {
    /// Attempts used.
    pub attempts: i64,
    /// Attempt bound.
    pub max_attempts: i64,
    /// Total reported cost. Zero does not imply that a provider was free.
    pub cost_usd: f64,
    /// At least one attempt has no positive cost measurement.
    pub cost_incomplete: bool,
    /// Cost bound; 0 = unlimited.
    pub max_cost_usd: f64,
}

/// The `overview` view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OverviewView {
    /// `"overview"`.
    pub view: ViewName,
    /// Objective ID.
    pub objective_id: String,
    /// Objective rev.
    pub rev: i64,
    /// Title.
    pub title: String,
    /// Derived from the records.
    pub phase: Phase,
    /// As recorded on the objective.
    pub stored_phase: Phase,
    /// Objective state.
    pub state: ObjectiveState,
    /// Why it is in that state.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status_reason: String,
    /// Completion verdict.
    pub readiness: Readiness,
    /// Active criteria per status (every status present).
    pub criteria_by_status: BTreeMap<CriterionStatus, usize>,
    /// Required active criteria.
    pub required_criteria: usize,
    /// Open questions.
    pub open_questions: Vec<QuestionItem>,
    /// Open/routed blocking findings.
    pub blocking_findings: Vec<FindingItem>,
    /// Queued and running jobs.
    pub jobs: Vec<JobItem>,
    /// Budget.
    pub budget: Budget,
    /// Readiness gaps.
    pub gaps: Vec<Gap>,
    /// One sentence on what happens next.
    pub next: String,
    /// The resolved plan (`None` while it is being selected).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Box<PlanSummary>>,
    /// Plan selections and overrides, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plan_decisions: Vec<PlanDecisionItem>,
    /// What each phase has published so far (declared and built-in
    /// fields), by phase id; omitted while nothing is published.
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub published: serde_json::Value,
    /// Snapshot cursor.
    pub cursor: i64,
}

/// A custom phase in the plan summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomPhaseSummary {
    /// Phase ID.
    pub id: String,
    /// Custom kind name.
    pub kind: String,
    /// `document` or `changes`.
    pub produces: String,
    /// The kind's description.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// The objective's resolved plan, as the overview shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanSummary {
    /// Plan name.
    pub name: String,
    /// Content hash.
    pub hash: String,
    /// Difficulty.
    pub difficulty: String,
    /// Who chose it.
    pub source: String,
    /// The project whose defaults applied.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Acceptance.
    pub acceptance: String,
    /// Phase ids that run, in order.
    pub phases: Vec<String>,
    /// Custom phases: phase ID to the custom kind it uses and what that
    /// kind produces.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_phases: Vec<CustomPhaseSummary>,
    /// Phase ids skipped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Configuration commit it was resolved from.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub config_commit: String,
    /// Interface amendments agreed for this objective, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub amendments: Vec<serde_json::Value>,
}

/// A plan selection or override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanDecisionItem {
    /// Decision record ID.
    pub id: String,
    /// Plan.
    pub plan: String,
    /// Difficulty.
    pub difficulty: String,
    /// Who chose.
    pub source: String,
    /// Why.
    pub rationale: String,
    /// Phase ids skipped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// When, RFC 3339.
    pub at: String,
}

impl Board {
    /// Renders the `overview` view.
    pub fn overview(&self) -> OverviewView {
        let (ready, gaps) = self.readiness();
        let phase = self.phase();
        let mut by_status: BTreeMap<CriterionStatus, usize> =
            CriterionStatus::ALL.iter().map(|&s| (s, 0)).collect();
        let mut required = 0;
        for cs in self.acceptance() {
            *by_status.entry(cs.status).or_default() += 1;
            if cs.required {
                required += 1;
            }
        }
        OverviewView {
            view: ViewName::Overview,
            objective_id: self.objective.id.clone(),
            rev: self.objective.rev,
            title: self.obj.title.clone(),
            phase,
            stored_phase: self.obj.phase,
            state: self.obj_state,
            status_reason: self.obj.status_reason.clone(),
            readiness: ready,
            criteria_by_status: by_status,
            required_criteria: required,
            open_questions: self
                .open_questions()
                .into_iter()
                .map(|qn| self.question_item(qn))
                .collect(),
            blocking_findings: self
                .blocking_findings()
                .into_iter()
                .map(|f| self.finding_item(f))
                .collect(),
            jobs: self
                .jobs
                .iter()
                .filter(|j| is_active_job(j))
                .map(|j| self.job_item(j))
                .collect(),
            budget: self.budget(),
            gaps,
            next: self.next(phase, ready),
            plan: self.plan_summary().map(Box::new),
            published: {
                let all = self.all_published();
                if all.as_object().is_some_and(|m| m.is_empty()) {
                    serde_json::Value::Null
                } else {
                    all
                }
            },
            // Plan selections and re-plans only (rulings are decisions too;
            // the decisions view lists them).
            plan_decisions: self
                .decisions
                .iter()
                .filter(|d| {
                    d.data.subject == "plan"
                        || (d.data.subject.is_empty() && !d.data.plan.is_empty())
                })
                .map(|d| PlanDecisionItem {
                    id: d.rec.id.clone(),
                    plan: d.data.plan.clone(),
                    difficulty: d.data.difficulty.clone(),
                    source: d.data.source.clone(),
                    rationale: d.data.rationale.clone(),
                    skipped: d.data.skipped.clone(),
                    at: whole_seconds(format_rfc3339(d.rec.created_at)),
                })
                .collect(),
            cursor: self.cursor,
        }
    }

    fn plan_summary(&self) -> Option<PlanSummary> {
        let p = self.plan()?;
        Some(PlanSummary {
            name: p.plan.clone(),
            hash: p.hash.clone(),
            difficulty: p.difficulty.as_str().to_owned(),
            source: p.source.as_str().to_owned(),
            project: p.project.clone().unwrap_or_default(),
            acceptance: p.acceptance.as_str().to_owned(),
            phases: p.phases.iter().map(|x| x.id.clone()).collect(),
            custom_phases: p
                .custom_phases()
                .filter_map(|x| {
                    x.custom.as_ref().map(|k| CustomPhaseSummary {
                        id: x.id.clone(),
                        kind: k.name.clone(),
                        produces: k.produces.as_str().to_owned(),
                        description: k.description.clone(),
                    })
                })
                .collect(),
            skipped: p.skipped.clone(),
            config_commit: self
                .obj
                .plan
                .as_ref()
                .map(|x| x.config_commit.clone())
                .unwrap_or_default(),
            amendments: p
                .amendments
                .iter()
                .filter_map(|a| serde_json::to_value(a).ok())
                .collect(),
        })
    }

    /// The best available accounting: the larger of the assignment totals and
    /// the attempt rows (attempts are optional in [`crate::State`]).
    fn budget(&self) -> Budget {
        let n: i64 = self.assignments.iter().map(|a| a.attempts).sum();
        let cost: f64 = self.assignments.iter().map(|a| a.cost_usd).sum();
        let cost2: f64 = self.attempts.iter().map(|a| a.cost_usd).sum();
        Budget {
            attempts: n
                .max(i64::try_from(self.attempts.len()).unwrap_or(i64::MAX))
                .saturating_sub(
                    i64::try_from(
                        self.attempts
                            .iter()
                            .filter(|a| a.state == accord_core::AttemptState::Parked)
                            .count(),
                    )
                    .unwrap_or(i64::MAX),
                ),
            cost_incomplete: self.attempts.iter().any(|a| a.cost_usd == 0.0)
                || (self.attempts.is_empty() && n > 0 && cost == 0.0),
            max_attempts: self.limits.max_objective_attempts,
            cost_usd: cost.max(cost2),
            max_cost_usd: self.limits.max_objective_cost_usd,
        }
    }

    /// One sentence on what happens next / what is needed from the user.
    fn next(&self, phase: Phase, ready: Readiness) -> String {
        match self.obj_state {
            ObjectiveState::Cancelled => {
                return "The objective is cancelled; nothing further will run.".to_owned();
            }
            ObjectiveState::Completed => {
                return if ready == Readiness::ReadyWithExceptions {
                    "Complete with accepted exceptions; nothing further is needed.".to_owned()
                } else {
                    "Complete; every required criterion is satisfied on the current candidate."
                        .to_owned()
                };
            }
            ObjectiveState::Paused => {
                // Accord pauses objectives too (their repository lost its
                // trust grant or changed identity): say why, not "by you".
                let reason = self.obj.status_reason.trim().trim_end_matches('.');
                return if reason.is_empty() || reason == crate::PAUSED_BY_USER {
                    "Paused by you; resume the objective to continue.".to_owned()
                } else {
                    format!("Paused: {reason}. Resume the objective to continue.")
                };
            }
            ObjectiveState::Failed => {
                return format!(
                    "Failed{}; retry the failed job or cancel the objective.",
                    colon(&self.obj.status_reason)
                );
            }
            ObjectiveState::Blocked => {
                return format!("Blocked{}.", colon(&self.obj.status_reason));
            }
            ObjectiveState::Active | ObjectiveState::WaitingInput => {}
        }
        let qs = self.open_questions();
        if !qs.is_empty() {
            let titles: Vec<String> = qs
                .iter()
                .map(|qn| format!("{} ({})", qn.rec.id, q(&qn.data.title)))
                .collect();
            return format!(
                "Waiting for your answer to {} question(s): {}.",
                qs.len(),
                titles.join(", ")
            );
        }
        let design_rounds = self.round_limit(accord_plan::PhaseKind::Design);
        let plan_rounds = self.round_limit(accord_plan::PhaseKind::Breakdown);
        match phase {
            Phase::Selecting => match &self.obj.selection {
                Some(sel) if sel.stage == accord_core::record::SelectionStage::User => {
                    "The plan waits for your choice.".to_owned()
                }
                _ => "The selector is judging the objective's difficulty to choose its plan."
                    .to_owned(),
            },
            Phase::Acceptance => {
                "Every phase is done; the result waits for you to accept it.".to_owned()
            }
            Phase::Research => "A researcher is preparing the research brief.".to_owned(),
            Phase::Design => match self.latest_baseline() {
                None => format!(
                    "The architect is drafting the design (round 1/{}).",
                    design_rounds
                ),
                Some(lb) if lb.state == BaselineState::Proposed => format!(
                    "The challenger is reviewing baseline {} rev {} (round {}/{}).",
                    lb.rec.id, lb.rec.rev, lb.data.round, design_rounds
                ),
                Some(lb) => format!(
                    "The architect is revising the design after baseline {} was {} (next round {}/{}).",
                    lb.rec.id,
                    lb.state,
                    lb.data.round + 1,
                    design_rounds
                ),
            },
            Phase::Planning => match self.latest_plan() {
                None => format!(
                    "The planner is breaking the design into tasks (round 1/{}).",
                    plan_rounds
                ),
                Some(lp) if lp.state == PlanState::Proposed => format!(
                    "The architect is checking plan {} rev {}.",
                    lp.rec.id, lp.rec.rev
                ),
                Some(lp) => format!(
                    "The planner is revising the plan after {} was {}.",
                    lp.rec.id, lp.state
                ),
            },
            Phase::Implementation => {
                let live = self.live_tasks();
                let (mut approved, mut review, mut implementing) = (0, 0, 0);
                for t in &live {
                    if self.task_approved(t) {
                        approved += 1;
                    } else if t.state == TaskState::InReview {
                        review += 1;
                    } else if t.state == TaskState::Implementing {
                        implementing += 1;
                    }
                }
                format!(
                    "Implementation: {approved} of {} tasks approved, {review} in review, {implementing} being implemented.",
                    live.len()
                )
            }
            Phase::Integration => {
                if self.has_phase(accord_plan::PhaseKind::Integrate) {
                    "All tasks are approved; the integrator is building a runnable candidate."
                        .to_owned()
                } else {
                    "All tasks are approved; the service merges them into a candidate.".to_owned()
                }
            }
            Phase::Verification => {
                let mut failed: Vec<String> = Vec::new();
                let mut lacking = 0usize;
                for cs in self.acceptance() {
                    if !cs.required {
                        continue;
                    }
                    match cs.status {
                        CriterionStatus::Failed => failed.push(cs.criterion_id),
                        CriterionStatus::Satisfied => {}
                        _ => lacking += 1,
                    }
                }
                if !failed.is_empty() {
                    format!(
                        "Required criteria failed ({}); corrective work follows, or you may accept an exception.",
                        failed.join(", ")
                    )
                } else if lacking > 0 {
                    format!(
                        "A tester is verifying {lacking} required criteria lacking current evidence."
                    )
                } else if !self.blocking_findings().is_empty() {
                    "Blocking findings are being corrected before the objective can complete."
                        .to_owned()
                } else {
                    "Verification is in progress.".to_owned()
                }
            }
            Phase::Custom => self.custom_next(),
            Phase::Done => {
                if ready == Readiness::ReadyWithExceptions {
                    "Ready with accepted exceptions; the coordinator will mark the objective complete."
                        .to_owned()
                } else {
                    "Ready; the coordinator will mark the objective complete.".to_owned()
                }
            }
        }
    }
}

impl Board {
    /// What happens next in the open custom phase.
    fn custom_next(&self) -> String {
        let Some(p) = self.open_phase().filter(|p| p.kind.is_custom()) else {
            return "A custom phase is in progress.".to_owned();
        };
        let limit = self.phase_round_limit(p);
        if p.is_changes() {
            let tasks = self.phase_tasks(&p.id);
            return match tasks.first() {
                None => format!("Phase {}: the service is opening its task.", p.id),
                Some(t) if t.state == TaskState::InReview => format!(
                    "Phase {}: the checker is reviewing task {} (cycle {}/{limit}).",
                    p.id, t.rec.id, t.data.review_cycles
                ),
                Some(t) => format!(
                    "Phase {}: the author is working on task {} ({}).",
                    p.id, t.rec.id, t.state
                ),
            };
        }
        match self.output_for_phase(&p.id) {
            None => format!(
                "Phase {}: the author is writing its document (round 1/{limit}).",
                p.id
            ),
            Some(o) if o.state == OutputState::Proposed => format!(
                "Phase {}: the checker is reviewing output {} rev {} (round {}/{limit}).",
                p.id, o.rec.id, o.rec.rev, o.data.round
            ),
            Some(o) => format!(
                "Phase {}: the author is revising output {} after it was {} (next round {}/{limit}).",
                p.id,
                o.rec.id,
                o.state,
                o.data.round + 1
            ),
        }
    }
}

// ---------------------------------------------------------------- design

/// The brief as shown in the design view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BriefItem {
    /// Brief ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// State.
    pub state: BriefState,
    /// Summary.
    pub summary: String,
    /// Sources.
    pub sources: Vec<Source>,
}

/// A section as shown in the design view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SectionItem {
    /// Section ID.
    pub id: String,
    /// Section key.
    pub key: String,
    /// Rev.
    pub rev: i64,
    /// State.
    pub state: SectionState,
    /// Title.
    pub title: String,
    /// Body (current sections only).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
}

/// One approval or challenge on a baseline or plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerdictItem {
    /// Approval ID.
    pub approval_id: String,
    /// Judge's persona.
    pub persona: Persona,
    /// Judge's provider.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    /// Verdict.
    pub verdict: Verdict,
    /// Rationale.
    pub rationale: String,
    /// Conditions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
    /// The judged rev.
    pub target_rev: i64,
    /// Whether the approval is current.
    pub current: bool,
    /// Approval state.
    pub state: ApprovalState,
}

/// A baseline as shown in the design view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BaselineItem {
    /// Baseline ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// `"n/max"`.
    pub round: String,
    /// State.
    pub state: BaselineState,
    /// Whether it is current.
    pub current: bool,
    /// Why it is not current.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub not_current_reason: String,
    /// Whether it is the approved baseline.
    pub approved: bool,
    /// Pinned sections.
    pub sections: Vec<Ref>,
    /// Pinned criteria.
    pub criteria: Vec<Ref>,
    /// Pinned brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief: Option<Ref>,
    /// Architect's rationale.
    pub rationale: String,
    /// Approvals and challenges.
    pub verdicts: Vec<VerdictItem>,
}

/// A custom phase's document as shown in the design or work view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutputItem {
    /// Output ID.
    pub id: String,
    /// The custom phase's ID.
    pub phase: String,
    /// The phase's custom kind.
    pub kind: String,
    /// Rev.
    pub rev: i64,
    /// `"n/max"`.
    pub round: String,
    /// State.
    pub state: OutputState,
    /// Approved at its current revision by a current verdict.
    pub approved: bool,
    /// Title.
    pub title: String,
    /// Summary.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Body.
    pub body: String,
    /// Structured data, when the author gave some.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// The author.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<WorkerItem>,
    /// Approvals and challenges.
    pub verdicts: Vec<VerdictItem>,
}

/// The `design` view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DesignView {
    /// `"design"`.
    pub view: ViewName,
    /// Objective ID.
    pub objective_id: String,
    /// The newest brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief: Option<BriefItem>,
    /// Current sections, with bodies.
    pub sections: Vec<SectionItem>,
    /// Removed sections, without bodies.
    pub removed_sections: Vec<SectionItem>,
    /// Baselines, by round ascending.
    pub baselines: Vec<BaselineItem>,
    /// The approved baseline.
    #[serde(skip_serializing_if = "is_empty_str")]
    pub approved_baseline_id: String,
    /// Whether there is an approved current design.
    #[serde(rename = "has_approved_current_design")]
    pub has_approved_design: bool,
    /// Documents of custom phases that come before the first phase that
    /// changes code (or every document when no phase changes code).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<OutputItem>,
    /// Snapshot cursor.
    pub cursor: i64,
}

impl Board {
    fn verdicts(&self, target_id: &str) -> Vec<VerdictItem> {
        self.approvals_for(target_id)
            .into_iter()
            .map(|a| VerdictItem {
                approval_id: a.rec.id.clone(),
                persona: a.data.persona,
                provider: a.data.provider.clone(),
                verdict: a.data.verdict,
                rationale: a.data.rationale.clone(),
                conditions: a.data.conditions.clone(),
                target_rev: a.data.target.rev,
                current: self.approval_current(a),
                state: a.state,
            })
            .collect()
    }

    /// Documents of custom phases, in plan order: those before the first
    /// phase that changes code (`early`) or those after it.
    fn output_items(&self, early: bool) -> Vec<OutputItem> {
        let Some(plan) = self.plan() else {
            return Vec::new();
        };
        let first_code = plan.phases.iter().position(|p| p.produces_code());
        let mut out = Vec::new();
        for (i, p) in plan.phases.iter().enumerate() {
            if !p.is_document() {
                continue;
            }
            let before = first_code.is_none_or(|fc| i < fc);
            if before != early {
                continue;
            }
            let Some(o) = self.output_for_phase(&p.id) else {
                continue;
            };
            out.push(OutputItem {
                id: o.rec.id.clone(),
                phase: p.id.clone(),
                kind: p.kind.to_string(),
                rev: o.rec.rev,
                round: format!("{}/{}", o.data.round, self.phase_round_limit(p)),
                state: o.state,
                approved: self.output_approved(o),
                title: o.data.title.clone(),
                summary: o.data.summary.clone(),
                body: o.data.body.clone(),
                data: o.data.custom_data(),
                author: self.worker_for_subject(
                    Persona::Author,
                    &format!("{}:{}", self.objective.id, p.id),
                ),
                verdicts: self.verdicts(&o.rec.id),
            });
        }
        out
    }

    /// Renders the `design` view.
    pub fn design_view(&self) -> DesignView {
        let brief = self.brief().map(|br| BriefItem {
            id: br.rec.id.clone(),
            rev: br.rec.rev,
            state: br.state,
            summary: br.data.summary.clone(),
            sources: br.data.sources.clone(),
        });
        let mut sections = Vec::new();
        let mut removed = Vec::new();
        for s in &self.sections {
            let mut it = SectionItem {
                id: s.rec.id.clone(),
                key: s.rec.key.clone(),
                rev: s.rec.rev,
                state: s.state,
                title: s.data.title.clone(),
                body: String::new(),
            };
            if s.state == SectionState::Removed {
                removed.push(it);
            } else {
                it.body = s.data.body.clone();
                sections.push(it);
            }
        }
        let ab = self.approved_baseline();
        let mut list = by_round_desc(&self.baselines, |x| x.data.round, |x| &x.rec);
        list.reverse(); // ascending by round
        let baselines = list
            .into_iter()
            .map(|bl| {
                let cur = self.baseline_currency(bl);
                BaselineItem {
                    id: bl.rec.id.clone(),
                    rev: bl.rec.rev,
                    round: format!(
                        "{}/{}",
                        bl.data.round,
                        self.round_limit(accord_plan::PhaseKind::Design)
                    ),
                    state: bl.state,
                    current: cur.is_ok(),
                    not_current_reason: cur.err().unwrap_or_default(),
                    approved: ab.is_some_and(|ab| ab.rec.id == bl.rec.id),
                    sections: bl.data.sections.clone(),
                    criteria: bl.data.criteria.clone(),
                    brief: bl.data.brief.clone(),
                    rationale: bl.data.rationale.clone(),
                    verdicts: self.verdicts(&bl.rec.id),
                }
            })
            .collect();
        DesignView {
            view: ViewName::Design,
            objective_id: self.objective.id.clone(),
            brief,
            sections,
            removed_sections: removed,
            baselines,
            approved_baseline_id: ab.map(|b| b.rec.id.clone()).unwrap_or_default(),
            has_approved_design: ab.is_some(),
            outputs: self.output_items(true),
            cursor: self.cursor,
        }
    }
}

// ---------------------------------------------------------------- decisions

/// One approval or challenge, as recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionItem {
    /// Approval ID.
    pub approval_id: String,
    /// Approval rev.
    pub rev: i64,
    /// Target kind.
    pub target_kind: Kind,
    /// The judged revision.
    pub target: Ref,
    /// A short title of the target.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_title: String,
    /// The judged commit.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub candidate_commit: String,
    /// Verdict.
    pub verdict: Verdict,
    /// Judge's persona.
    pub persona: Persona,
    /// Judge's provider.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
    /// Rationale.
    pub rationale: String,
    /// Conditions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
    /// recorded | reopened.
    pub state: ApprovalState,
    /// Whether it is current.
    pub current: bool,
    /// Why it is not current.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stale_reason: String,
    /// When it was recorded, RFC 3339.
    pub at: String,
}

/// An exception as shown in the decisions view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExceptionItem {
    /// Exception ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// State.
    pub state: ExceptionState,
    /// Criteria accepted as unmet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
    /// Findings accepted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    /// Why.
    pub rationale: String,
}

/// The `decisions` view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DecisionsView {
    /// `"decisions"`.
    pub view: ViewName,
    /// Objective ID.
    pub objective_id: String,
    /// Every approve and challenge, oldest first; dissent preserved.
    pub approvals: Vec<DecisionItem>,
    /// Count of challenge verdicts (current or not).
    pub challenges: usize,
    /// Answered questions.
    pub answered_questions: Vec<QuestionItem>,
    /// Exceptions.
    pub exceptions: Vec<ExceptionItem>,
    /// Consultations between phases (and dispute consultations), oldest
    /// first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub consultations: Vec<serde_json::Value>,
    /// Rulings on disputes (each also a decision record), oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rulings: Vec<serde_json::Value>,
    /// What the manager was asked and what it said or did, with the
    /// ability used, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manager: Vec<serde_json::Value>,
    /// Snapshot cursor.
    pub cursor: i64,
}

impl Board {
    fn title_of(&self, id: &str) -> String {
        match self.kind_of(id) {
            Some(Kind::Task) => self
                .task_by_id(id)
                .map(|t| t.data.title.clone())
                .unwrap_or_default(),
            Some(Kind::Baseline) => self
                .baseline_by_id(id)
                .map(|b| format!("design baseline round {}", b.data.round))
                .unwrap_or_default(),
            Some(Kind::Plan) => self
                .plan_by_id(id)
                .map(|p| format!("plan round {}", p.data.round))
                .unwrap_or_default(),
            Some(Kind::Candidate) => self
                .candidate_by_id(id)
                .map(|c| format!("candidate {}", short(&c.data.commit)))
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// Renders the `decisions` view.
    pub fn decisions_view(&self) -> DecisionsView {
        let approvals = self
            .approvals
            .iter()
            .map(|a| {
                let cur = self.approval_currency(a);
                DecisionItem {
                    approval_id: a.rec.id.clone(),
                    rev: a.rec.rev,
                    target_kind: a.data.target_kind,
                    target: a.data.target.clone(),
                    target_title: self.title_of(&a.data.target.id),
                    candidate_commit: a.data.candidate_commit.clone(),
                    verdict: a.data.verdict,
                    persona: a.data.persona,
                    provider: a.data.provider.clone(),
                    rationale: a.data.rationale.clone(),
                    conditions: a.data.conditions.clone(),
                    state: a.state,
                    current: cur.is_ok(),
                    stale_reason: cur.err().unwrap_or_default(),
                    at: whole_seconds(format_rfc3339(a.rec.created_at)),
                }
            })
            .collect();
        DecisionsView {
            view: ViewName::Decisions,
            objective_id: self.objective.id.clone(),
            approvals,
            challenges: self
                .approvals
                .iter()
                .filter(|a| a.data.verdict == Verdict::Challenge)
                .count(),
            answered_questions: self
                .questions
                .iter()
                .filter(|qn| qn.state == QuestionState::Answered)
                .map(|qn| self.question_item(qn))
                .collect(),
            exceptions: self
                .exceptions
                .iter()
                .map(|e| ExceptionItem {
                    id: e.rec.id.clone(),
                    rev: e.rec.rev,
                    state: e.state,
                    criteria: e.data.criteria.clone(),
                    findings: e.data.findings.clone(),
                    rationale: e.data.rationale.clone(),
                })
                .collect(),
            consultations: self.consultation_items(),
            rulings: self
                .consultations()
                .iter()
                .filter_map(|c| c.data.dispute.as_ref().map(|d| d.phase.clone()))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .flat_map(|p| self.rulings_for_phase(&p))
                .collect(),
            manager: self.manager_activity(),
            cursor: self.cursor,
        }
    }
}

// ---------------------------------------------------------------- work

/// The latest plan as shown in the work view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanItem {
    /// Plan ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// `"n/max"`.
    pub round: String,
    /// State.
    pub state: PlanState,
    /// The baseline planned against.
    pub baseline: Ref,
    /// Pinned tasks.
    pub tasks: Vec<Ref>,
    /// Whether it is current.
    pub current: bool,
    /// Whether it is the approved plan.
    pub approved: bool,
    /// Approvals and challenges.
    pub verdicts: Vec<VerdictItem>,
}

/// The assignment working (or reviewing) a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerItem {
    /// Assignment ID.
    pub assignment_id: String,
    /// The plan's agent name.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// Provider.
    pub provider: String,
    /// Model.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
}

/// A job with its attempts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskJobItem {
    /// The job.
    #[serde(flatten)]
    pub job: JobItem,
    /// Its attempts, by number.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attempt_list: Vec<AttemptItem>,
}

/// A task as shown in the work view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskItem {
    /// Task ID.
    pub id: String,
    /// Key.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// The custom phase whose task this is (empty for work tasks).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phase: String,
    /// Rev.
    pub rev: i64,
    /// Title.
    pub title: String,
    /// State.
    pub state: TaskState,
    /// Approved at its current commit by a current review.
    pub approved: bool,
    /// Dependencies.
    pub deps: Vec<String>,
    /// Criteria served.
    pub criteria: Vec<String>,
    /// Branch.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// Latest submitted commit.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub candidate_commit: String,
    /// `"x/max"`.
    pub review_cycles: String,
    /// The finding a corrective task corrects.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub corrects_finding: String,
    /// Implementer's summary (truncated).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// The implementer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub implementer: Option<WorkerItem>,
    /// The reviewer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<WorkerItem>,
    /// What holds it up.
    pub blockers: Vec<String>,
    /// Its jobs.
    pub jobs: Vec<TaskJobItem>,
}

/// A candidate as shown in the work view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandidateItem {
    /// Candidate ID.
    pub id: String,
    /// Rev.
    pub rev: i64,
    /// State.
    pub state: CandidateState,
    /// Integration commit.
    pub commit: String,
    /// Integration branch.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// Build command.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub build_command: String,
    /// Whether an integrator recorded a build command and outcome.
    pub build_ran: bool,
    /// Build result.
    pub build_result: BuildResult,
    /// Environment.
    pub environment: String,
    /// Included task commits.
    pub tasks: Vec<TaskCommit>,
    /// Whether it is the current candidate.
    pub current: bool,
    /// Why it is not current.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub not_current_reason: String,
    /// Build log artifact hash.
    #[serde(rename = "build_log_sha256", skip_serializing_if = "String::is_empty")]
    pub build_log_sha: String,
}

/// The `work` view.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkView {
    /// `"work"`.
    pub view: ViewName,
    /// Objective ID.
    pub objective_id: String,
    /// The latest plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanItem>,
    /// Every task.
    pub tasks: Vec<TaskItem>,
    /// Every candidate.
    pub candidates: Vec<CandidateItem>,
    /// The current candidate.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current_candidate_id: String,
    /// Documents of custom phases after the first phase that changes code.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<OutputItem>,
    /// Jobs whose subject is not a task.
    pub other_jobs: Vec<TaskJobItem>,
    /// Agents' requests (questions, interface requests, consultations) and
    /// what each blocks.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tickets: Vec<crate::comms::TicketView>,
    /// Jobs parked until the answers that block their results arrive.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waiting_jobs: Vec<String>,
    /// Snapshot cursor.
    pub cursor: i64,
}

impl Board {
    fn worker(&self, p: Persona, task_id: &str) -> Option<WorkerItem> {
        self.worker_for_subject(p, task_id)
    }

    fn worker_for_subject(&self, p: Persona, subject: &str) -> Option<WorkerItem> {
        let mut best: Option<&Assignment> = None;
        for a in &self.assignments {
            if a.persona != p || a.subject_id != subject {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => {
                    (a.state == AssignmentState::Active && b.state != AssignmentState::Active)
                        || (a.state == b.state && a.created_at > b.created_at)
                }
            };
            if better {
                best = Some(a);
            }
        }
        best.map(|a| WorkerItem {
            assignment_id: a.id.clone(),
            agent: a.agent.clone(),
            provider: a.provider.clone(),
            model: a.model.clone(),
        })
    }

    fn task_job(&self, j: &Job) -> TaskJobItem {
        TaskJobItem {
            job: self.job_item(j),
            attempt_list: self
                .attempts_for(&j.id)
                .into_iter()
                .map(attempt_item)
                .collect(),
        }
    }

    fn task_blockers(&self, t: &Task) -> Vec<String> {
        let mut out = Vec::new();
        if !t.data.blocker.is_empty() {
            out.push(format!("blocker: {}", truncate(&t.data.blocker, 200)));
        }
        if t.state == TaskState::Escalated {
            out.push(format!(
                "escalated after {} review cycles; needs your decision",
                t.data.review_cycles
            ));
        }
        for d in &t.data.deps {
            match self.task_by_id(d) {
                None => out.push(format!("dependency {d} does not exist")),
                Some(dt) if !self.task_approved(dt) => {
                    out.push(format!("waiting for dependency {d} ({})", dt.state));
                }
                Some(_) => {}
            }
        }
        for qn in self.questions_blocking_task(&t.rec.id) {
            out.push(format!("open question {}: {}", qn.rec.id, qn.data.title));
        }
        if self.objective_wide_question_open() {
            out.push(
                "an objective-wide question is open; no new work starts until it is answered"
                    .to_owned(),
            );
        }
        out
    }

    /// Renders the `work` view.
    pub fn work_view(&self) -> WorkView {
        let plan = self.latest_plan().map(|lp| PlanItem {
            id: lp.rec.id.clone(),
            rev: lp.rec.rev,
            round: format!(
                "{}/{}",
                lp.data.round,
                self.round_limit(accord_plan::PhaseKind::Breakdown)
            ),
            state: lp.state,
            baseline: lp.data.baseline.clone(),
            tasks: lp.data.tasks.clone(),
            current: self.plan_current(lp),
            approved: self
                .approved_plan()
                .is_some_and(|ap| ap.rec.id == lp.rec.id),
            verdicts: self.verdicts(&lp.rec.id),
        });
        let mut jobs_by_subject: HashMap<&str, Vec<&Job>> = HashMap::new();
        for j in &self.jobs {
            jobs_by_subject.entry(&j.subject_id).or_default().push(j);
        }
        let tasks = self
            .tasks
            .iter()
            .map(|t| {
                let approved = self.task_approved(t);
                TaskItem {
                    id: t.rec.id.clone(),
                    key: t.rec.key.clone(),
                    phase: t.data.phase.clone(),
                    rev: t.rec.rev,
                    title: t.data.title.clone(),
                    state: t.state,
                    approved,
                    deps: t.data.deps.clone(),
                    criteria: t.data.criteria.clone(),
                    branch: t.data.branch.clone(),
                    candidate_commit: t.data.candidate_commit.clone(),
                    review_cycles: format!("{}/{}", t.data.review_cycles, self.task_round_limit(t)),
                    corrects_finding: t.data.corrects_finding.clone(),
                    summary: truncate(&t.data.summary, 240),
                    implementer: self.worker(Persona::Implementer, &t.rec.id),
                    reviewer: self.worker(Persona::Reviewer, &t.rec.id),
                    blockers: if t.state != TaskState::Cancelled && !approved {
                        self.task_blockers(t)
                    } else {
                        Vec::new()
                    },
                    jobs: jobs_by_subject
                        .get(t.rec.id.as_str())
                        .map(|js| js.iter().map(|j| self.task_job(j)).collect())
                        .unwrap_or_default(),
                }
            })
            .collect();
        let other_jobs = self
            .jobs
            .iter()
            .filter(|j| self.kind_of(&j.subject_id) != Some(Kind::Task))
            .map(|j| self.task_job(j))
            .collect();
        let cc = self.current_candidate();
        let candidates = self
            .candidates
            .iter()
            .map(|c| {
                let cur = self.candidate_currency(c);
                let is_cur = cur.is_ok() && cc.is_some_and(|cc| cc.rec.id == c.rec.id);
                let reason = match cur {
                    Ok(()) if !is_cur => "a newer current candidate exists".to_owned(),
                    Ok(()) => String::new(),
                    Err(why) => why,
                };
                CandidateItem {
                    id: c.rec.id.clone(),
                    rev: c.rec.rev,
                    state: c.state,
                    commit: c.data.commit.clone(),
                    branch: c.data.branch.clone(),
                    build_command: c.data.build_command.clone(),
                    build_ran: c.data.build_result != BuildResult::Skipped,
                    build_result: c.data.build_result,
                    environment: c.data.environment.clone(),
                    tasks: c.data.tasks.clone(),
                    current: is_cur,
                    not_current_reason: reason,
                    build_log_sha: c
                        .data
                        .build_log
                        .as_ref()
                        .map(|l| l.sha256.clone())
                        .unwrap_or_default(),
                }
            })
            .collect();
        WorkView {
            view: ViewName::Work,
            objective_id: self.objective.id.clone(),
            plan,
            tasks,
            candidates,
            current_candidate_id: cc.map(|c| c.rec.id.clone()).unwrap_or_default(),
            outputs: self.output_items(false),
            other_jobs,
            tickets: self.tickets(),
            waiting_jobs: self.waiting_jobs().iter().map(|j| j.id.clone()).collect(),
            cursor: self.cursor,
        }
    }
}

// ---------------------------------------------------------------- findings

/// Findings in one state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingGroup {
    /// The state.
    pub state: FindingState,
    /// Its findings, oldest first.
    pub findings: Vec<FindingItem>,
}

/// The `findings` view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingsView {
    /// `"findings"`.
    pub view: ViewName,
    /// Objective ID.
    pub objective_id: String,
    /// Open/routed blocking findings.
    #[serde(rename = "blocking_open")]
    pub blocking: usize,
    /// Non-empty groups: open, routed, resolved, accepted, dismissed.
    pub groups: Vec<FindingGroup>,
    /// Snapshot cursor.
    pub cursor: i64,
}

impl Board {
    /// Renders the `findings` view.
    pub fn findings_view(&self) -> FindingsView {
        const ORDER: [FindingState; 5] = [
            FindingState::Open,
            FindingState::Routed,
            FindingState::Resolved,
            FindingState::Accepted,
            FindingState::Dismissed,
        ];
        let groups = ORDER
            .iter()
            .filter_map(|&s| {
                let findings: Vec<FindingItem> = self
                    .findings
                    .iter()
                    .filter(|f| f.state == s)
                    .map(|f| self.finding_item(f))
                    .collect();
                (!findings.is_empty()).then_some(FindingGroup { state: s, findings })
            })
            .collect();
        FindingsView {
            view: ViewName::Findings,
            objective_id: self.objective.id.clone(),
            blocking: self.blocking_findings().len(),
            groups,
            cursor: self.cursor,
        }
    }
}

// ---------------------------------------------------------------- acceptance

/// Evidence as shown in the acceptance view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceItem {
    /// Evidence ID.
    pub id: String,
    /// The criterion rev checked.
    pub criterion_rev: i64,
    /// The candidate checked.
    pub candidate_id: String,
    /// Its commit.
    pub candidate_commit: String,
    /// Environment.
    pub environment: String,
    /// Procedure (truncated).
    pub procedure: String,
    /// Result.
    pub result: CheckResult,
    /// Details (truncated).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub details: String,
    /// Artifacts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactRef>,
    /// Whether it is current.
    pub current: bool,
    /// When it was recorded, RFC 3339.
    pub at: String,
}

/// One criterion's acceptance with its evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcceptanceItem {
    /// The verdict.
    #[serde(flatten)]
    pub status: CriterionAcceptance,
    /// The evidence the verdict rests on (failed/satisfied), or the newest
    /// stale evidence when there is no such evidence. A failed verdict during
    /// corrective work rests on evidence that is no longer current.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EvidenceItem>,
    /// All evidence records for the criterion.
    pub evidence_count: usize,
}

/// The `acceptance` view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcceptanceView {
    /// `"acceptance"`.
    pub view: ViewName,
    /// Objective ID.
    pub objective_id: String,
    /// Completion verdict.
    pub readiness: Readiness,
    /// Readiness gaps.
    pub gaps: Vec<Gap>,
    /// Active criteria.
    pub criteria: Vec<AcceptanceItem>,
    /// Latest integrated candidate's verification receipt for the applicable inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<crate::acceptance::VerificationResult>,
    /// The current candidate.
    #[serde(
        rename = "current_candidate_id",
        skip_serializing_if = "String::is_empty"
    )]
    pub candidate_id: String,
    /// Snapshot cursor.
    pub cursor: i64,
}

impl Board {
    fn evidence_item(&self, e: &Evidence) -> EvidenceItem {
        EvidenceItem {
            id: e.rec.id.clone(),
            criterion_rev: e.data.criterion.rev,
            candidate_id: e.data.candidate_id.clone(),
            candidate_commit: e.data.candidate_commit.clone(),
            environment: e.data.environment.clone(),
            procedure: truncate(&e.data.procedure, 400),
            result: e.data.result,
            details: truncate(&e.data.details, 400),
            artifacts: e.data.artifacts.clone(),
            // failed may rest on the newest integrated candidate while corrective
            // work keeps it from being current: report currency honestly.
            current: self.evidence_current(e),
            at: whole_seconds(format_rfc3339(e.rec.created_at)),
        }
    }

    /// Renders the `acceptance` view.
    pub fn acceptance_view(&self) -> AcceptanceView {
        let (ready, gaps) = self.readiness();
        let criteria = self
            .acceptance()
            .into_iter()
            .map(|cs| {
                let all = self.evidence_for(&cs.criterion_id);
                let rests_on = cs
                    .evidence_id
                    .as_deref()
                    .and_then(|id| self.evidence_by_id(id));
                let shown = rests_on.or_else(|| newest(all.iter().copied()));
                AcceptanceItem {
                    evidence: shown.map(|e| self.evidence_item(e)),
                    evidence_count: all.len(),
                    status: cs,
                }
            })
            .collect();
        AcceptanceView {
            view: ViewName::Acceptance,
            verification: self
                .latest_integrated_candidate()
                .and_then(|c| self.verification_result(c)),
            objective_id: self.objective.id.clone(),
            readiness: ready,
            gaps,
            criteria,
            candidate_id: self
                .current_candidate()
                .map(|c| c.rec.id.clone())
                .unwrap_or_default(),
            cursor: self.cursor,
        }
    }

    // ------------------------------------------------------------ dispatch

    /// Renders one of the six views.
    pub fn view(&self, name: ViewName) -> View {
        match name {
            ViewName::Overview => View::Overview(self.overview()),
            ViewName::Design => View::Design(self.design_view()),
            ViewName::Decisions => View::Decisions(self.decisions_view()),
            ViewName::Work => View::Work(self.work_view()),
            ViewName::Findings => View::Findings(self.findings_view()),
            ViewName::Acceptance => View::Acceptance(self.acceptance_view()),
        }
    }

    /// Renders a view by its wire name; an unknown name is an `invalid`
    /// error (Go `Board.View`).
    pub fn view_named(&self, name: &str) -> Result<View> {
        let name: ViewName = name.parse().map_err(|_| {
            Error::invalid(format!(
                "unknown view {} (want one of {})",
                q(name),
                ViewName::STRS.join(", ")
            ))
        })?;
        Ok(self.view(name))
    }
}
