//! Board records: kinds, the generic [`Record`] / [`Revision`] rows, and the
//! typed payload of each kind.
//!
//! A record's `data` is one of the payload structs below, tied to its
//! [`Kind`] by the [`RecordData`] trait; its `state` is a per-kind string with
//! a typed enum per kind ([`ObjectiveState`], [`TaskState`], …).

use std::collections::BTreeMap;
use std::fmt::{Debug, Display};
use std::str::FromStr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::config::ConfigOverrides;
use crate::error::{Error, Result};
use crate::exec::Persona;
use crate::json::null_default;
use crate::strenum::ParseEnumError;

string_enum! {
    /// A class of board record.
    pub enum Kind("record kind") {
        /// The objective itself.
        Objective = "objective",
        /// An acceptance criterion.
        Criterion = "criterion",
        /// The research brief (key `"brief"`, one per objective).
        Brief = "brief",
        /// A design section, keyed by section key.
        Section = "section",
        /// A complete design baseline: exact section + criterion revisions.
        Baseline = "baseline",
        /// A task plan: exact task revisions against a baseline.
        Plan = "plan",
        /// Approve/challenge bound to an exact revision or candidate commit.
        Approval = "approval",
        /// A unit of implementation work.
        Task = "task",
        /// A problem found by anyone.
        Finding = "finding",
        /// Verification evidence for one criterion on one candidate.
        Evidence = "evidence",
        /// A question for the user.
        Question = "question",
        /// An integrated runnable candidate.
        Candidate = "candidate",
        /// A user-accepted named gap.
        Exception = "exception",
        /// A plan selection or override, with its source and rationale.
        Decision = "decision",
        /// The document of a custom `document` phase (key = phase id, one
        /// per phase; every submission is a new revision).
        Output = "output",
        /// What one phase published beyond its result records: declared
        /// outputs per submission, service-filled values and fields
        /// supplied on interface requests (key = phase id, one per phase).
        Published = "published",
        /// A recorded question from one phase's agent to another phase's
        /// author agent (or the manager), including dispute rulings.
        Consultation = "consultation",
        /// Something the objective's manager is asked to act on: the
        /// user's question, an inbox item, a finished phase, a dispute.
        ManagerRequest = "manager_request",
        /// Something the manager said or did (reply, guidance, digest,
        /// item context, answer from the record, approval, ruling), with
        /// the ability it used.
        ManagerNote = "manager_note",
    }
}

impl Kind {
    /// The prefix of this kind's stable IDs (`"obj"`, `"crit"`, …), Go
    /// `model.IDPrefix`.
    pub const fn id_prefix(self) -> &'static str {
        match self {
            Kind::Objective => "obj",
            Kind::Criterion => "crit",
            Kind::Brief => "brief",
            Kind::Section => "sec",
            Kind::Baseline => "base",
            Kind::Plan => "plan",
            Kind::Approval => "appr",
            Kind::Task => "task",
            Kind::Finding => "find",
            Kind::Evidence => "evid",
            Kind::Question => "q",
            Kind::Candidate => "cand",
            Kind::Exception => "exc",
            Kind::Decision => "dec",
            Kind::Output => "out",
            Kind::Published => "pub",
            Kind::Consultation => "cons",
            Kind::ManagerRequest => "mreq",
            Kind::ManagerNote => "mnote",
        }
    }

    /// The kind whose ID prefix starts `id` (`"task_ab12…"` → `Task`).
    pub fn of_id(id: &str) -> Option<Kind> {
        let (prefix, _) = id.split_once('_')?;
        Kind::ALL.iter().copied().find(|k| k.id_prefix() == prefix)
    }
}

/// The current state of one board record. Every accepted change produces a
/// new immutable revision (`rev` increments by exactly 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Stable ID, `<kind prefix>_<16 hex>`.
    pub id: String,
    /// The record's kind.
    pub kind: Kind,
    /// Owning objective; for an objective record, its own ID.
    pub objective_id: String,
    /// Optional natural key, unique per (objective, kind).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// Current revision, starting at 1.
    pub rev: i64,
    /// Per-kind state string; parse with [`Record::state_as`].
    pub state: String,
    /// The kind's payload; decode with [`Record::decode`].
    pub data: Value,
    /// When revision 1 was written.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub created_at: OffsetDateTime,
    /// When the current revision was written.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub updated_at: OffsetDateTime,
    /// Actor string of the current revision's author (see `Actor`'s Display).
    pub updated_by: String,
}

impl Record {
    /// Presents older candidates without build commands as merge outcomes.
    pub fn normalize_legacy_candidate(&mut self) {
        if self.kind == Kind::Candidate {
            Candidate::normalize_legacy_build(&mut self.state, &mut self.data);
        }
    }

    /// Decodes `data` as `T`, checking that the record is a `T::KIND`.
    pub fn decode<T: RecordData>(&self) -> Result<T> {
        if self.kind != T::KIND {
            return Err(Error::internal(format!(
                "record {} is a {}, not a {}",
                self.id,
                self.kind,
                T::KIND
            )));
        }
        serde_json::from_value(self.data.clone()).map_err(|e| {
            Error::internal(format!(
                "record {}: decode {} data: {e}",
                self.id, self.kind
            ))
        })
    }

    /// Parses `state` as `T::State`, checking that the record is a `T::KIND`.
    pub fn state_as<T: RecordData>(&self) -> Result<T::State> {
        if self.kind != T::KIND {
            return Err(Error::internal(format!(
                "record {} is a {}, not a {}",
                self.id,
                self.kind,
                T::KIND
            )));
        }
        self.state
            .parse()
            .map_err(|e| Error::internal(format!("record {}: {e}", self.id)))
    }

    /// Replaces `data` with `payload`'s encoding.
    pub fn set_data<T: RecordData>(&mut self, payload: &T) -> Result<()> {
        self.data = encode_data(payload)?;
        Ok(())
    }

    /// A [`Ref`] to this record's current revision.
    pub fn to_ref(&self) -> Ref {
        Ref {
            id: self.id.clone(),
            rev: self.rev,
        }
    }
}

/// Encodes a record payload as a JSON value.
pub fn encode_data<T: Serialize>(payload: &T) -> Result<Value> {
    serde_json::to_value(payload).map_err(|e| Error::internal(format!("encode record data: {e}")))
}

/// Ties a payload struct to its record [`Kind`], ID prefix and state enum.
pub trait RecordData: Serialize + DeserializeOwned + Clone + Debug {
    /// The kind of record whose `data` this is.
    const KIND: Kind;
    /// The kind's state enum.
    type State: Copy + Eq + Debug + Display + FromStr<Err = ParseEnumError>;

    /// The kind's ID prefix.
    fn id_prefix() -> &'static str {
        Self::KIND.id_prefix()
    }
}

/// An immutable historical revision of a record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    /// The record.
    pub record_id: String,
    /// This revision's number.
    pub rev: i64,
    /// State at this revision.
    pub state: String,
    /// Data at this revision.
    pub data: Value,
    /// Actor string of the author.
    pub actor: String,
    /// The report that produced it.
    pub request_id: String,
    /// The event written with it.
    pub event_seq: i64,
    /// When it was written.
    #[serde(with = "crate::timefmt::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Pins an exact revision of a record.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct Ref {
    /// Record ID.
    #[serde(default)]
    pub id: String,
    /// Revision.
    #[serde(default)]
    pub rev: i64,
}

impl Ref {
    /// A ref to `id` at `rev`.
    pub fn new(id: impl Into<String>, rev: i64) -> Self {
        Ref { id: id.into(), rev }
    }
}

// ---------------------------------------------------------------- objective

string_enum! {
    /// Where an objective is in the engineering loop.
    pub enum Phase("phase") {
        /// The plan is being selected (selector job or user question).
        Selecting = "selecting",
        /// Researcher writes the brief.
        Research = "research",
        /// Architect and challenger agree a baseline.
        Design = "design",
        /// Planner proposes, architect checks.
        Planning = "planning",
        /// Implementers and reviewers work tasks.
        Implementation = "implementation",
        /// Integrator builds a candidate.
        Integration = "integration",
        /// Tester records evidence.
        Verification = "verification",
        /// A phase of a custom kind runs (`Objective::phase_id` names it).
        Custom = "custom",
        /// Every phase is done; the plan's acceptance (the user) decides.
        Acceptance = "acceptance",
        /// Finished.
        Done = "done",
    }
}

string_enum! {
    /// Objective record states. Deliberately distinct: waiting for input,
    /// blocked, paused, failed and completed are different situations.
    pub enum ObjectiveState("objective state") {
        /// Work proceeds.
        Active = "active",
        /// An open question or escalation needs the user.
        WaitingInput = "waiting_input",
        /// Cannot proceed for a non-user reason (e.g. no independent provider).
        Blocked = "blocked",
        /// The user paused it.
        Paused = "paused",
        /// Budget exhausted or unrecoverable failure.
        Failed = "failed",
        /// Ready, or ready with accepted exceptions.
        Completed = "completed",
        /// The user cancelled it.
        Cancelled = "cancelled",
    }
}

string_enum! {
    /// The completion verdict for an objective.
    pub enum Readiness("readiness") {
        /// Not ready.
        NotReady = "not_ready",
        /// Every required criterion has passing current evidence.
        Ready = "ready",
        /// Ready, with gaps the user accepted.
        ReadyWithExceptions = "ready_with_accepted_exceptions",
    }
}

/// Objective record payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Objective {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Existing local Git repository.
    #[serde(default)]
    pub repo_path: String,
    /// Branch work starts from.
    #[serde(default)]
    pub base_branch: String,
    /// Current phase.
    pub phase: Phase,
    /// The plan phase id when `phase` is `custom`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase_id: String,
    /// Why the objective is in its state.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status_reason: String,
    /// Completion verdict.
    pub readiness: Readiness,
    /// Merged over the service config for this objective.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<ConfigOverrides>,
    /// The resolved plan the objective runs (immutable until the next
    /// re-plan). `None` with no `selection`: an objective created before
    /// plans, which runs the built-in default (`full`, medium).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ObjectivePlan>,
    /// A plan selection in progress (selector job or user question).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<PlanSelection>,
}

/// The resolved plan stored on an objective.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectivePlan {
    /// The `accord_plan::ResolvedPlan`, as JSON.
    pub resolved: Value,
    /// The configuration repository commit it was resolved from (empty for
    /// the built-in configuration).
    #[serde(default)]
    pub config_commit: String,
    /// The execution revision retained when an interface amendment saves
    /// a newer plan file. Absent on fresh plans and pre-amendment records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_commit: Option<String>,
    /// The decision record that chose it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub decision_id: String,
}

impl ObjectivePlan {
    /// Configuration revision whose skill contents the objective approved.
    pub fn skill_revision(&self) -> &str {
        self.skill_commit.as_deref().unwrap_or(&self.config_commit)
    }
}

string_enum! {
    /// What a pending plan selection waits for.
    pub enum SelectionStage("selection stage") {
        /// A `select` job (the selector agent judges the difficulty).
        SelectorJob = "selector_job",
        /// The user (a `plan_selection` question).
        User = "user",
    }
}

/// A plan selection in progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanSelection {
    /// What it waits for.
    pub stage: SelectionStage,
    /// Why the user is asked (`choose` / `confirm`), for stage `user`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// The `accord_plan::ExplicitSelection` given at creation, as JSON.
    #[serde(default)]
    pub explicit: Value,
    /// The plan the selector proposes (`accord_plan::ResolvedPlan`), for
    /// stage `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Value>,
    /// The selector agent's report (`accord_plan::SelectorReport`), once
    /// it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Value>,
    /// The selector agent's rationale, once it ran.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    /// The matching project.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// The selector agent's profile (`accord_plan::ResolvedProfile`), for
    /// stage `selector_job`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector_profile: Option<Value>,
    /// The selector agent's instructions, for stage `selector_job`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub selector_instructions: String,
    /// What the selector agent chooses between, for stage `selector_job`:
    /// per difficulty, the plan the rules give and its optional phases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
    /// The configuration commit selection started from.
    #[serde(default)]
    pub config_commit: String,
    /// Selection round (bumped by every restart, e.g. a re-plan).
    #[serde(default)]
    pub round: i64,
}

impl RecordData for Objective {
    const KIND: Kind = Kind::Objective;
    type State = ObjectiveState;
}

// ---------------------------------------------------------------- criterion

string_enum! {
    /// Criterion record states.
    pub enum CriterionState("criterion state") {
        /// In force.
        Active = "active",
        /// Removed (only the user may remove).
        Removed = "removed",
    }
}

string_enum! {
    /// Check levels. Declaration (and `Ord`) order is weakest to strongest,
    /// so `new < old` is a downgrade, which agents may never make.
    pub enum CheckLevel("criterion check") {
        /// A human checks it.
        Manual = "manual",
        /// Unit tests.
        Unit = "unit",
        /// End-to-end / system check (the default).
        System = "system",
    }
}

impl Default for CheckLevel {
    /// [`CheckLevel::System`], what Go substitutes for an empty check.
    fn default() -> Self {
        CheckLevel::System
    }
}

/// Reads `""` (and `null`, and absence with `default`) as
/// [`CheckLevel::System`], as the Go coordinator does.
fn check_level_or_default<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<CheckLevel, D::Error> {
    let s = Option::<std::borrow::Cow<'de, str>>::deserialize(d)?;
    match s.as_deref() {
        None | Some("") => Ok(CheckLevel::System),
        Some(s) => s.parse().map_err(serde::de::Error::custom),
    }
}

/// Criterion record payload (also the `criterion.add` / `criterion.update`
/// change payload).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Criterion {
    /// What must be true.
    #[serde(default)]
    pub text: String,
    /// Whether readiness requires it.
    #[serde(default)]
    pub required: bool,
    /// How it is checked. An empty or absent value means `system`.
    #[serde(default, deserialize_with = "check_level_or_default")]
    pub check: CheckLevel,
}

impl RecordData for Criterion {
    const KIND: Kind = Kind::Criterion;
    type State = CriterionState;
}

// ---------------------------------------------------------------- research / design

/// A research source.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Source {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Link.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Note.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

string_enum! {
    /// Brief record states.
    pub enum BriefState("brief state") {
        /// In force.
        Current = "current",
        /// An assumption-routed finding sent the objective back to research.
        Invalidated = "invalidated",
    }
}

/// Research brief payload (also the `brief.put` change payload).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Brief {
    /// Summary.
    #[serde(default)]
    pub summary: String,
    /// Body.
    #[serde(default)]
    pub body: String,
    /// Sources.
    #[serde(default, deserialize_with = "null_default")]
    pub sources: Vec<Source>,
    /// `brief.put` only: the research phase's declared outputs (a JSON
    /// object). The engine validates them and stores them in the phase's
    /// published record, not on the brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RecordData for Brief {
    const KIND: Kind = Kind::Brief;
    type State = BriefState;
}

string_enum! {
    /// Section record states.
    pub enum SectionState("section state") {
        /// In force.
        Current = "current",
        /// Removed by the architect.
        Removed = "removed",
    }
}

/// Design section payload.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Section {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Body.
    #[serde(default)]
    pub body: String,
}

impl RecordData for Section {
    const KIND: Kind = Kind::Section;
    type State = SectionState;
}

string_enum! {
    /// Baseline record states.
    pub enum BaselineState("baseline state") {
        /// Architect approved; challenger verdict pending.
        Proposed = "proposed",
        /// Architect and challenger approved this exact baseline.
        Approved = "approved",
        /// Challenger challenged.
        Challenged = "challenged",
        /// A member revision changed or a newer baseline exists.
        Superseded = "superseded",
    }
}

/// A complete design baseline: the exact revisions both design personas
/// approve. Immutable in content; only its state changes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Baseline {
    /// Design round.
    #[serde(default)]
    pub round: i64,
    /// Pinned sections.
    #[serde(default, deserialize_with = "null_default")]
    pub sections: Vec<Ref>,
    /// Pinned criteria.
    #[serde(default, deserialize_with = "null_default")]
    pub criteria: Vec<Ref>,
    /// Pinned brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<Ref>,
    /// Architect's rationale.
    #[serde(default)]
    pub rationale: String,
}

impl RecordData for Baseline {
    const KIND: Kind = Kind::Baseline;
    type State = BaselineState;
}

string_enum! {
    /// Plan record states.
    pub enum PlanState("plan state") {
        /// Planner proposed; architect verdict pending.
        Proposed = "proposed",
        /// Architect approved.
        Approved = "approved",
        /// Architect challenged.
        Challenged = "challenged",
        /// Its baseline changed or a newer plan exists.
        Superseded = "superseded",
    }
}

/// Task plan payload.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Plan {
    /// Planning round.
    #[serde(default)]
    pub round: i64,
    /// The baseline planned against.
    #[serde(default)]
    pub baseline: Ref,
    /// Exact task revisions.
    #[serde(default, deserialize_with = "null_default")]
    pub tasks: Vec<Ref>,
}

impl RecordData for Plan {
    const KIND: Kind = Kind::Plan;
    type State = PlanState;
}

// ---------------------------------------------------------------- approvals

string_enum! {
    /// An approval's verdict.
    pub enum Verdict("verdict") {
        /// Agree.
        Approve = "approve",
        /// Dissent (never deleted).
        Challenge = "challenge",
    }
}

string_enum! {
    /// Approval record states.
    pub enum ApprovalState("approval state") {
        /// Recorded.
        Recorded = "recorded",
        /// The target changed after this approval; content preserved.
        Reopened = "reopened",
    }
}

/// Binds a verdict to an exact revision (and, for task candidates and
/// integrated candidates, an exact commit). An approval is "current" only
/// while `target.rev` equals the target's current rev (and
/// `candidate_commit` its current commit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    /// The judged revision.
    pub target: Ref,
    /// baseline | plan | task | candidate.
    pub target_kind: Kind,
    /// The judged commit, for tasks and candidates.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_commit: String,
    /// The verdict.
    pub verdict: Verdict,
    /// Why.
    #[serde(default)]
    pub rationale: String,
    /// Conditions attached to an approval.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub conditions: Vec<String>,
    /// Who judged.
    pub persona: Persona,
    /// Provider of the judging assignment.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    /// The judging assignment.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assignment_id: String,
}

impl RecordData for Approval {
    const KIND: Kind = Kind::Approval;
    type State = ApprovalState;
}

// ---------------------------------------------------------------- tasks

string_enum! {
    /// Task record states.
    pub enum TaskState("task state") {
        /// In a plan not yet approved.
        Planned = "planned",
        /// Plan approved; waiting for deps or a worker.
        Pending = "pending",
        /// Implementer working (first pass or after changes requested).
        Implementing = "implementing",
        /// Candidate commit submitted; reviewer verdict pending.
        InReview = "in_review",
        /// Reviewer approved the current candidate commit.
        Approved = "approved",
        /// Implementer reported a blocker / open question.
        Blocked = "blocked",
        /// Review cycles exhausted; needs the user.
        Escalated = "escalated",
        /// Cancelled.
        Cancelled = "cancelled",
    }
}

/// Task record payload.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Task {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Criterion IDs this task serves.
    #[serde(default, deserialize_with = "null_default")]
    pub criteria: Vec<String>,
    /// Task IDs that must be approved first.
    #[serde(default, deserialize_with = "null_default")]
    pub deps: Vec<String>,
    /// Tests the implementer must add/run.
    #[serde(default)]
    pub tests: String,
    /// Task branch.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// Task worktree path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worktree: String,
    /// Commit the task started from.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_commit: String,
    /// Latest submitted commit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_commit: String,
    /// Implementer's latest summary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// Review cycles consumed.
    #[serde(default)]
    pub review_cycles: i64,
    /// Reported blocker.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blocker: String,
    /// Set on corrective tasks: the finding being corrected.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub corrects_finding: String,
    /// Set on the service-made tasks of a custom `changes` phase: the
    /// phase id. Such a task is run by that phase's agents and is not part
    /// of the work plan.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
}

impl RecordData for Task {
    const KIND: Kind = Kind::Task;
    type State = TaskState;
}

// ---------------------------------------------------------------- findings

string_enum! {
    /// Sends a finding back to the earliest affected stage.
    pub enum Route("finding route") {
        /// Code bug → corrective task.
        Code = "code",
        /// Interface/design problem → architecture (design reopens).
        Interface = "interface",
        /// Wrong assumption → research.
        Assumption = "assumption",
        /// Product ambiguity → user question.
        Product = "product",
    }
}

string_enum! {
    /// Finding severity.
    pub enum Severity("finding severity") {
        /// Blocks readiness.
        Blocking = "blocking",
        /// Does not block readiness.
        NonBlocking = "non_blocking",
    }
}

string_enum! {
    /// Finding record states.
    pub enum FindingState("finding state") {
        /// Not yet routed.
        Open = "open",
        /// Corrective work has been created.
        Routed = "routed",
        /// Corrective work finished and verified.
        Resolved = "resolved",
        /// Covered by a user exception.
        Accepted = "accepted",
        /// Dismissed (user only).
        Dismissed = "dismissed",
    }
}

/// Finding record payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Detail.
    #[serde(default)]
    pub detail: String,
    /// Where it routes.
    pub route: Route,
    /// Severity.
    pub severity: Severity,
    /// Affected criterion IDs.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub criteria: Vec<String>,
    /// Affected task.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    /// Affected candidate.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_id: String,
    /// Actor string of the reporter.
    #[serde(default)]
    pub source: String,
    /// Corrective task created for it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub corrective_task_id: String,
    /// User question raised for it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question_id: String,
    /// How it was resolved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub resolution: String,
    /// The custom phase it is about (reopened when it is blocking).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
}

impl RecordData for Finding {
    const KIND: Kind = Kind::Finding;
    type State = FindingState;
}

// ---------------------------------------------------------------- evidence

string_enum! {
    /// Pass/fail: an evidence result or a candidate build result.
    pub enum CheckResult("result") {
        /// Passed.
        Pass = "pass",
        /// Failed.
        Fail = "fail",
    }
}

string_enum! {
    /// Evidence record states (evidence is immutable).
    pub enum EvidenceState("evidence state") {
        /// Recorded.
        Recorded = "recorded",
    }
}

/// A content-addressed artifact.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArtifactRef {
    /// Lowercase hex sha256 of the content.
    #[serde(default)]
    pub sha256: String,
    /// File name.
    #[serde(default)]
    pub name: String,
    /// MIME type.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub media_type: String,
    /// Size in bytes.
    #[serde(default)]
    pub size: i64,
}

impl ArtifactRef {
    /// Retain only display fields shared by all references to the same blob.
    pub fn retain_common_metadata(&mut self, other: &Self) {
        if self.name != other.name {
            self.name.clear();
        }
        if self.media_type != other.media_type {
            self.media_type.clear();
        }
    }
}

/// Immutable verification evidence for one criterion revision on one
/// candidate. Current only if `criterion.rev` is the criterion's current rev
/// and `candidate_id` the objective's current candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// The criterion revision checked.
    pub criterion: Ref,
    /// The candidate checked.
    #[serde(default)]
    pub candidate_id: String,
    /// The candidate's commit.
    #[serde(default)]
    pub candidate_commit: String,
    /// Verification environment name.
    #[serde(default)]
    pub environment: String,
    /// Fingerprint of the assigned verification environment and its configuration.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub environment_key: String,
    /// What was done.
    #[serde(default)]
    pub procedure: String,
    /// Command actually run, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Observed process exit code, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Pass or fail.
    pub result: CheckResult,
    /// Details.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub details: String,
    /// Attached artifacts.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub artifacts: Vec<ArtifactRef>,
}

impl RecordData for Evidence {
    const KIND: Kind = Kind::Evidence;
    type State = EvidenceState;
}

// ---------------------------------------------------------------- questions

string_enum! {
    /// Question record states.
    pub enum QuestionState("question state") {
        /// Awaiting an answer.
        Open = "open",
        /// Answered by the user.
        Answered = "answered",
        /// No longer relevant.
        Withdrawn = "withdrawn",
    }
}

string_enum! {
    /// Why the coordinator raised a question (`Question::escalation`).
    pub enum Escalation("escalation") {
        /// Design rounds exhausted; subject = objective.
        DesignRounds = "design_rounds",
        /// Plan rounds exhausted; subject = objective.
        PlanRounds = "plan_rounds",
        /// Review cycles exhausted; subject = task.
        ReviewCycles = "review_cycles",
        /// Correction rounds exhausted; subject = objective.
        CorrectionRounds = "correction_rounds",
        /// A product-routed finding; subject = finding.
        ProductFinding = "product_finding",
        /// Manual model selection; subject = `<persona>/<assignment subject>`.
        ManualModel = "manual_model",
        /// A job failed; subject = job.
        JobFailed = "job_failed",
        /// A job made no progress; subject = job.
        NoProgress = "no_progress",
        /// An implementer blocked a task; subject = task.
        TaskBlocked = "task_blocked",
        /// The plan must be chosen or confirmed by the user; subject =
        /// objective.
        PlanSelection = "plan_selection",
        /// A phase's accepted result awaits the user's approval
        /// (`human.approve`); subject = `<phase id>:<record id>@<rev>`.
        PhaseApproval = "phase_approval",
        /// Every phase is done and the user accepts the result
        /// (`acceptance: user`); subject = the result's signature.
        Acceptance = "acceptance",
        /// The check rounds of a custom `document` phase are exhausted;
        /// subject = the output record.
        OutputRounds = "output_rounds",
        /// An agent asked for the plan to be extended (a field or a
        /// `talk_to` entry); subject = `<asking phase>:<n>`.
        InterfaceRequest = "interface_request",
    }
}

/// One answer option of a question. (Go `model.Option`; renamed to avoid
/// shadowing `std::option::Option`.)
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QuestionOption {
    /// Option key, quoted by an answer.
    #[serde(default)]
    pub key: String,
    /// Label.
    #[serde(default)]
    pub label: String,
    /// What choosing it means.
    #[serde(default)]
    pub consequences: String,
}

/// The user's answer (also the `question.answer` change payload).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Answer {
    /// Chosen option.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub option_key: String,
    /// Free text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Plan selection answers: the plan to run.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plan: String,
    /// Plan selection answers: the difficulty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub difficulty: String,
    /// Plan selection answers: phase ids to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_phases: Option<Vec<String>>,
    /// Interface request answered directly: the typed value (validated
    /// against the requested field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Exact exception offered when correction rounds run out. The first
/// finding triggered the question. The rest are earlier attempts to
/// correct the same failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrectionScope {
    /// Latest candidate at the time of the question, if any.
    pub candidate: Option<Ref>,
    /// Failed required criteria named by the initiating finding.
    pub criteria: Vec<Ref>,
    /// Blocking findings included in this decision.
    pub findings: Vec<Ref>,
}

/// Escalates a material ambiguity to the user before dependent work.
/// `blocks` lists the record IDs (tasks) whose work is blocked; empty means
/// the whole objective waits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Question {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Context.
    #[serde(default)]
    pub context: String,
    /// Options.
    #[serde(default, deserialize_with = "null_default")]
    pub options: Vec<QuestionOption>,
    /// Asker's recommendation.
    #[serde(default)]
    pub recommendation: String,
    /// Blocked record IDs.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub blocks: Vec<String>,
    /// Actor string of the asker.
    #[serde(default)]
    pub source: String,
    /// Set on coordinator-generated questions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation: Option<Escalation>,
    /// The escalation's subject.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subject_id: String,
    /// The user's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    /// Pinned exception for a correction-round question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction: Option<CorrectionScope>,
    /// `interface_request` questions: the request, the proposed amendment
    /// and its outcome (see the engine's `InterfaceAsk`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<Value>,
    /// Requests an agent made (its questions and interface requests): the
    /// ticket — what the answer blocks and which job waits for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<Ticket>,
    /// Set when the manager answered the question itself
    /// (`answer_from_record`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<ManagerCite>,
    /// Preserved when the user replaces a manager answer. The current
    /// answer is the user's and does not inherit these citations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overridden_manager: Option<ManagerCite>,
}

impl Question {
    /// Whether a nonblank text reply can stand alone, without an option.
    pub fn accepts_text_only(&self) -> bool {
        self.options.is_empty()
            || matches!(
                self.escalation,
                None | Some(
                    Escalation::TaskBlocked
                        | Escalation::ProductFinding
                        | Escalation::DesignRounds
                        | Escalation::PlanRounds
                        | Escalation::ReviewCycles
                        | Escalation::CorrectionRounds
                        | Escalation::OutputRounds
                        | Escalation::PhaseApproval
                        | Escalation::Acceptance
                )
            )
    }
}

impl RecordData for Question {
    const KIND: Kind = Kind::Question;
    type State = QuestionState;
}

// ---------------------------------------------------------------- candidate / exception

string_enum! {
    /// Candidate record states.
    pub enum CandidateState("candidate state") {
        /// Built.
        Built = "built",
        /// The build failed.
        BuildFailed = "build_failed",
        /// The service merged all task commits without an integrator build.
        Merged = "merged",
        /// The service encountered a merge conflict before any build.
        MergeFailed = "merge_failed",
        /// A newer `candidate.record` replaced it.
        Superseded = "superseded",
    }
}

string_enum! {
    /// Whether the integrated candidate's build ran and its reported outcome.
    pub enum BuildResult("build result") {
        /// The integrator reported a successful build.
        Pass = "pass",
        /// The integrator reported a failed build.
        Fail = "fail",
        /// No build command ran.
        Skipped = "skipped",
    }
}

impl From<CheckResult> for BuildResult {
    fn from(result: CheckResult) -> Self {
        match result {
            CheckResult::Pass => Self::Pass,
            CheckResult::Fail => Self::Fail,
        }
    }
}

/// An approved task commit included in a candidate.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskCommit {
    /// The task.
    #[serde(default)]
    pub task_id: String,
    /// The task revision.
    #[serde(default)]
    pub rev: i64,
    /// The approved commit.
    #[serde(default)]
    pub commit: String,
}

/// Integrated candidate payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// Integration commit.
    #[serde(default)]
    pub commit: String,
    /// Integration branch.
    #[serde(default)]
    pub branch: String,
    /// Included task commits.
    #[serde(default, deserialize_with = "null_default")]
    pub tasks: Vec<TaskCommit>,
    /// How it was built.
    #[serde(default)]
    pub build_command: String,
    /// Where it was built.
    #[serde(default)]
    pub environment: String,
    /// Build result.
    pub build_result: BuildResult,
    /// Build log artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_log: Option<ArtifactRef>,
    /// Notes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

impl Candidate {
    /// Projects pre-skipped candidate rows for reads. Those rows used the
    /// merge outcome as a build result even when no command was recorded.
    /// Keep the revision identity, unrelated payload fields and supersession.
    pub fn normalize_legacy_build(state: &mut String, data: &mut Value) {
        let no_command = match data.get("build_command") {
            Some(Value::String(command)) => command.trim().is_empty(),
            None => true,
            Some(_) => false,
        };
        if !no_command || !matches!(data["build_result"].as_str(), Some("pass" | "fail")) {
            return;
        }
        data["build_result"] = Value::from(BuildResult::Skipped.as_str());
        match state.as_str() {
            "built" => *state = CandidateState::Merged.to_string(),
            "build_failed" => *state = CandidateState::MergeFailed.to_string(),
            _ => {}
        }
    }
}

impl RecordData for Candidate {
    const KIND: Kind = Kind::Candidate;
    type State = CandidateState;
}

string_enum! {
    /// Exception record states.
    pub enum ExceptionState("exception state") {
        /// In force.
        Accepted = "accepted",
        /// Revoked by the user.
        Revoked = "revoked",
    }
}

/// The user's explicit acceptance of named gaps (also the `exception.accept`
/// change payload).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Exception {
    /// Criterion IDs accepted as unmet.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub criteria: Vec<String>,
    /// Finding IDs accepted.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub findings: Vec<String>,
    /// Why.
    #[serde(default)]
    pub rationale: String,
}

impl RecordData for Exception {
    const KIND: Kind = Kind::Exception;
    type State = ExceptionState;
}

// ---------------------------------------------------------------- decisions

string_enum! {
    /// Decision record states.
    pub enum DecisionState("decision state") {
        /// Recorded (decisions are history; a later one supersedes it).
        Recorded = "recorded",
    }
}

/// A plan selection or override, recorded so the board shows why an
/// objective runs the way it does.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Decision {
    /// What was decided (`plan`).
    #[serde(default)]
    pub subject: String,
    /// The plan chosen.
    #[serde(default)]
    pub plan: String,
    /// The difficulty.
    #[serde(default)]
    pub difficulty: String,
    /// Who chose (`user`, `project_default`, `selector_agent`, `rule`,
    /// `default`).
    #[serde(default)]
    pub source: String,
    /// Why.
    #[serde(default)]
    pub rationale: String,
    /// Phase ids skipped.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub skipped: Vec<String>,
    /// The configuration commit.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub config_commit: String,
}

impl RecordData for Decision {
    const KIND: Kind = Kind::Decision;
    type State = DecisionState;
}

// ---------------------------------------------------------------- outputs

string_enum! {
    /// Output record states.
    pub enum OutputState("output state") {
        /// Submitted; the checker's verdict is pending.
        Proposed = "proposed",
        /// Accepted (by the checker, the user, or the service where the
        /// phase has no check).
        Approved = "approved",
        /// The checker challenged it; the author revises.
        Challenged = "challenged",
        /// A finding or the user sent the phase back; the author revises.
        Reopened = "reopened",
    }
}

/// The document of a custom `document` phase. One record per (objective,
/// phase), keyed by the phase id; each `output.submit` writes a new
/// revision. Approvals bind to the revision written by the submission
/// they judge (`submitted_rev`): state changes do not make them stale, a
/// new submission does.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Output {
    /// The phase id.
    #[serde(default)]
    pub phase: String,
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Summary.
    #[serde(default)]
    pub summary: String,
    /// The document (Markdown).
    #[serde(default)]
    pub body: String,
    /// Optional structured data (a JSON object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Submissions so far (1 for the first).
    #[serde(default)]
    pub round: i64,
    /// The record revision the latest submission wrote.
    #[serde(default)]
    pub submitted_rev: i64,
    /// The round last accepted (0: none yet); check rounds are counted
    /// from it.
    #[serde(default)]
    pub accepted_round: i64,
}

impl Output {
    /// Structured fields for readers, excluding canonical document fields
    /// that older submissions could duplicate inside the data object.
    pub fn custom_data(&self) -> Option<Value> {
        let mut data = self.data.clone()?;
        Self::remove_canonical_fields(&mut data);
        Some(data)
    }

    /// Removes canonical field collisions from a legacy document's extra data.
    pub fn remove_canonical_fields(data: &mut Value) {
        if let Value::Object(fields) = data {
            for name in ["title", "summary", "body"] {
                fields.remove(name);
            }
        }
    }
}

impl RecordData for Output {
    const KIND: Kind = Kind::Output;
    type State = OutputState;
}

/// The state strings valid for `kind`, in declaration order.
pub fn states_of(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Objective => ObjectiveState::STRS,
        Kind::Criterion => CriterionState::STRS,
        Kind::Brief => BriefState::STRS,
        Kind::Section => SectionState::STRS,
        Kind::Baseline => BaselineState::STRS,
        Kind::Plan => PlanState::STRS,
        Kind::Approval => ApprovalState::STRS,
        Kind::Task => TaskState::STRS,
        Kind::Finding => FindingState::STRS,
        Kind::Evidence => EvidenceState::STRS,
        Kind::Question => QuestionState::STRS,
        Kind::Candidate => CandidateState::STRS,
        Kind::Exception => ExceptionState::STRS,
        Kind::Decision => DecisionState::STRS,
        Kind::Output => OutputState::STRS,
        Kind::Published => PublishedState::STRS,
        Kind::Consultation => ConsultationState::STRS,
        Kind::ManagerRequest => ManagerRequestState::STRS,
        Kind::ManagerNote => ManagerNoteState::STRS,
    }
}

// ---------------------------------------------------------------- published

string_enum! {
    /// Published record states.
    pub enum PublishedState("published state") {
        /// In force.
        Current = "current",
    }
}

/// What one phase published beyond its result records (one record per
/// (objective, phase), keyed by the phase id). Every change is a new
/// revision; nothing binds to these revisions, so supplying a field never
/// reopens the phase or its approvals.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Published {
    /// The phase id.
    #[serde(default)]
    pub phase: String,
    /// Declared outputs as last submitted, per submission subject: the
    /// result record (brief, baseline, plan, candidate) or the task.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub submitted: BTreeMap<String, Value>,
    /// Values the service filled at submission, per subject (implement:
    /// a task's `files`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service: BTreeMap<String, Value>,
    /// Fields supplied later on interface requests (name → value).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub supplied: BTreeMap<String, Value>,
    /// Accepted source subjects and revisions for all supplied values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supplied_revision: Vec<String>,
}

impl RecordData for Published {
    const KIND: Kind = Kind::Published;
    type State = PublishedState;
}

// ---------------------------------------------------------------- tickets

string_enum! {
    /// What the answer to an agent's request (its ticket) blocks.
    pub enum TicketBlocks("ticket blocks") {
        /// Nothing: the agent goes on and may submit.
        Nothing = "nothing",
        /// A named part of the agent's work; the agent may still submit.
        Part = "part",
        /// The agent's result: it may not submit until the answer is in
        /// (it parks).
        Result = "result",
    }
}

impl Default for TicketBlocks {
    /// [`TicketBlocks::Result`]: a request that says nothing blocks the
    /// result (what a question always did).
    fn default() -> Self {
        TicketBlocks::Result
    }
}

/// The ticket of an agent's request: what its answer blocks and which job
/// it belongs to. The ticket ID is the request's record ID.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Ticket {
    /// What the answer blocks.
    #[serde(default)]
    pub blocks: TicketBlocks,
    /// The part of the work it blocks (`blocks: part`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
    /// The asking job.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    /// The ticket whose manager answer the asker does not accept: the
    /// user is asked anyway.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub insist: String,
}

impl Ticket {
    /// Whether the answer blocks the asking job's result.
    pub fn blocks_result(&self) -> bool {
        self.blocks == TicketBlocks::Result
    }
}

/// How the manager answered a question itself.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerCite {
    /// The records that settle it.
    #[serde(default, deserialize_with = "null_default")]
    pub based_on: Vec<String>,
    /// The ability used (`answer_from_record`).
    #[serde(default)]
    pub ability: String,
    /// The manage job that answered.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_id: String,
}

// ---------------------------------------------------------------- consultations

string_enum! {
    /// Consultation record states.
    pub enum ConsultationState("consultation state") {
        /// Waiting for the consulted agent's answer.
        Open = "open",
        /// Answered (and, for disputes, ruled).
        Answered = "answered",
        /// The chain was too deep: the user was asked instead
        /// (`redirected_to`).
        Redirected = "redirected",
        /// No longer needed.
        Withdrawn = "withdrawn",
    }
}

string_enum! {
    /// A consulted agent's ruling on a dispute.
    pub enum Ruling("ruling") {
        /// The author's latest result stands; the checker should accept
        /// it unless something else is wrong.
        SideWithAuthor = "side_with_author",
        /// The checker's objections stand; the author must address them.
        SideWithChecker = "side_with_checker",
        /// Guidance for both sides (in the answer text).
        Guidance = "guidance",
    }
}

/// The dispute a consultation asks a ruling on (an `on_no_accord` step).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Dispute {
    /// The phase whose check (or correction loop) found no accord.
    #[serde(default)]
    pub phase: String,
    /// What ran out (`design_rounds`, `plan_rounds`, `review_cycles`,
    /// `output_rounds`, `correction_rounds`).
    #[serde(default)]
    pub what: String,
    /// The escalation subject (objective, task or output subject).
    #[serde(default)]
    pub subject: String,
    /// Index of the step in the effective chain.
    #[serde(default)]
    pub step: i64,
    /// The author's (or implementer's) position.
    #[serde(default)]
    pub author_position: String,
    /// The checker's (or tester's) position.
    #[serde(default)]
    pub checker_position: String,
}

/// A recorded question from one agent to another phase's author agent (or
/// the manager), answered in that agent's own session.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Consultation {
    /// Actor string of the asker (`coordinator` for disputes).
    #[serde(default)]
    pub asker: String,
    /// The asker's phase.
    #[serde(default)]
    pub asker_phase: String,
    /// The consulted phase id, or `manager`.
    #[serde(default)]
    pub target: String,
    /// The question.
    #[serde(default)]
    pub question: String,
    /// Context the asker gave.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context: String,
    /// What the answer blocks and which job waits (none for disputes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<Ticket>,
    /// The phases on the chain so far, the original asker's first.
    #[serde(default, deserialize_with = "null_default")]
    pub chain: Vec<String>,
    /// The consultation being answered when this one was asked onward.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent: String,
    /// Set when this consultation asks for a ruling on a dispute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispute: Option<Dispute>,
    /// The answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub answer: String,
    /// The ruling (disputes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruling: Option<Ruling>,
    /// Typed data the consulted agent added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Actor string of who answered.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub answered_by: String,
    /// The user question it was turned into (state redirected).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub redirected_to: String,
    /// The decision record of a ruling.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub decision: String,
}

impl RecordData for Consultation {
    const KIND: Kind = Kind::Consultation;
    type State = ConsultationState;
}

// ---------------------------------------------------------------- manager

string_enum! {
    /// Manager request states.
    pub enum ManagerRequestState("manager request state") {
        /// Waiting for a manage run.
        Pending = "pending",
        /// The manager replied (or acted).
        Answered = "answered",
        /// The manager could not run; see `failure`.
        Failed = "failed",
    }
}

/// Something the manager is asked to act on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerRequest {
    /// `ask` (the user's question), `inbox` (an item reached the inbox),
    /// `phase_done` (digest) or `dispute` (a ruling).
    #[serde(default)]
    pub trigger: String,
    /// The user's question (`ask`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    /// What it is about: the inbox item, the phase, the consultation.
    #[serde(default, deserialize_with = "null_default")]
    pub refs: Vec<String>,
    /// Names offered to the manager for a single skill selection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_choices: Vec<String>,
    /// The validated subset selected for this job.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_skills: Vec<String>,
    /// Immutable revision with the selected instructions.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub skill_commit: String,
    /// The manager's reply.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub answer: String,
    /// The records the reply is based on.
    #[serde(default, deserialize_with = "null_default")]
    pub based_on: Vec<String>,
    /// The manage job that handled it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    /// Why the manager could not handle it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub failure: String,
}

impl RecordData for ManagerRequest {
    const KIND: Kind = Kind::ManagerRequest;
    type State = ManagerRequestState;
}

string_enum! {
    /// Manager note states.
    pub enum ManagerNoteState("manager note state") {
        /// Recorded.
        Recorded = "recorded",
    }
}

/// Something the manager said or did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerNote {
    /// Objective-wide creation order for context edits. Older records use record order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_sequence: Option<u64>,
    /// The ability used (empty: the thin role, e.g. a reply).
    #[serde(default)]
    pub ability: String,
    /// `reply`, `guidance`, `digest`, `context`, `answer`, `approval`,
    /// `finding` or `ruling`.
    #[serde(default)]
    pub kind: String,
    /// What it is about (question, phase, task, request or consultation).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// The text.
    #[serde(default)]
    pub text: String,
    /// The records it is based on.
    #[serde(default, deserialize_with = "null_default")]
    pub based_on: Vec<String>,
    /// `context`: duplicates merged into `target`.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub merges: Vec<String>,
    /// `context`: the position of `target` in the inbox (lower first; 0:
    /// unordered).
    #[serde(default, skip_serializing_if = "crate::json::is_zero_i64")]
    pub order: i64,
    /// The manage job.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job_id: String,
}

impl RecordData for ManagerNote {
    const KIND: Kind = Kind::ManagerNote;
    type State = ManagerNoteState;
}

#[cfg(test)]
mod tests {
    use super::Candidate;
    use serde_json::json;

    #[test]
    fn legacy_document_data_preserves_only_custom_fields() {
        let output = super::Output {
            data: Some(json!({
                "title": "old", "summary": null, "body": false,
                "extra": {"body": "custom nested body"}
            })),
            ..Default::default()
        };
        assert_eq!(
            output.custom_data(),
            Some(json!({"extra": {"body": "custom nested body"}}))
        );
    }

    #[test]
    fn legacy_merge_builds_preserve_supersession_and_extensions() {
        for (old, result, expected) in [
            ("built", "pass", "merged"),
            ("build_failed", "fail", "merge_failed"),
            ("superseded", "pass", "superseded"),
        ] {
            let mut state = old.to_owned();
            let mut data = json!({"build_result": result, "extension": 42});
            Candidate::normalize_legacy_build(&mut state, &mut data);
            Candidate::normalize_legacy_build(&mut state, &mut data);
            assert_eq!(state, expected);
            assert_eq!(data, json!({"build_result": "skipped", "extension": 42}));
        }
    }

    #[test]
    fn only_blank_commands_suppress_legacy_build_results() {
        for (command, state, result) in [
            ("  \t", "merged", "skipped"),
            ("cargo build", "built", "pass"),
        ] {
            let mut old_state = "built".to_owned();
            let mut data = json!({"build_command": command, "build_result": "pass"});
            Candidate::normalize_legacy_build(&mut old_state, &mut data);
            assert_eq!(old_state, state);
            assert_eq!(data["build_result"], result);
        }
    }
}
