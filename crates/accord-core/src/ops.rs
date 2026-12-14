//! Report operations: the [`Op`] set, every change payload, [`Change`],
//! [`ReportRequest`], [`Receipt`], the persona permission matrix
//! ([`permitted`]) and the terminal op of each job kind ([`terminal_ops`]).
//!
//! There is exactly one mutation path: a report (request ID + expected
//! revisions + changes), validated and applied atomically by the engine.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ConfigOverrides;
use crate::error::{Error, Result};
use crate::exec::{JobKind, Persona};
use crate::json::{decode_strict, is_false, is_zero_i64, null_default};
use crate::record::{
    Answer, ArtifactRef, Brief, CheckResult, Criterion, Exception, QuestionOption, Ref, Route,
    Severity, TaskCommit, Verdict,
};

string_enum! {
    /// A typed change operation. The payload type of each is noted.
    pub enum Op("op") {
        /// [`ObjectiveCreate`].
        ObjectiveCreate = "objective.create",
        /// [`ObjectiveUpdate`].
        ObjectiveUpdate = "objective.update",
        /// [`Reason`].
        ObjectivePause = "objective.pause",
        /// No payload.
        ObjectiveResume = "objective.resume",
        /// [`Reason`].
        ObjectiveCancel = "objective.cancel",
        /// [`Criterion`].
        CriterionAdd = "criterion.add",
        /// [`Criterion`] (ID required).
        CriterionUpdate = "criterion.update",
        /// [`Reason`] (ID required).
        CriterionRemove = "criterion.remove",
        /// [`Brief`].
        BriefPut = "brief.put",
        /// [`SectionPut`].
        SectionPut = "section.put",
        /// [`SectionRemove`].
        SectionRemove = "section.remove",
        /// [`BaselinePropose`]; pins all current sections + criteria.
        BaselinePropose = "baseline.propose",
        /// [`PlanPropose`].
        PlanPropose = "plan.propose",
        /// [`ApprovalSubmit`].
        ApprovalSubmit = "approval.submit",
        /// [`TaskSubmit`] (ID required).
        TaskSubmit = "task.submit",
        /// [`Reason`] (ID required).
        TaskBlock = "task.block",
        /// [`CandidateRecord`].
        CandidateRecord = "candidate.record",
        /// [`EvidenceRecord`].
        EvidenceRecord = "evidence.record",
        /// [`FindingOpen`].
        FindingOpen = "finding.open",
        /// [`Reason`] (ID required).
        FindingResolve = "finding.resolve",
        /// [`Reason`] (ID required).
        FindingDismiss = "finding.dismiss",
        /// [`QuestionAsk`].
        QuestionAsk = "question.ask",
        /// [`Answer`] (ID required).
        QuestionAnswer = "question.answer",
        /// [`Exception`].
        ExceptionAccept = "exception.accept",
        /// [`Reason`] (ID required).
        ExceptionRevoke = "exception.revoke",
        /// [`JobRetry`]: the user re-queues a failed/escalated job.
        JobRetry = "job.retry",
        /// [`VerifyComplete`]: the tester's terminal op (new in the Rust port).
        VerifyComplete = "verify.complete",
        /// Selector: report the difficulty judgement (terminal for `select`).
        PlanSelect = "plan.select",
        /// User: re-plan an objective that is not completed.
        ObjectiveSetPlan = "objective.set_plan",
        /// [`OutputSubmit`]: the author of a custom `document` phase submits
        /// its document (terminal for `custom`).
        OutputSubmit = "output.submit",
        /// [`InterfaceRequest`]: an agent asks for the plan to be extended
        /// with a field or a `talk_to` entry (not terminal).
        InterfaceRequest = "interface.request",
        /// [`FieldSupply`]: the supplying phase's author publishes one field
        /// it was asked for (terminal for `supply`).
        FieldSupply = "field.supply",
        /// [`JobPark`]: an agent ends its attempt waiting for answers its
        /// result depends on (any agent job; costs no attempt budget).
        JobPark = "job.park",
        /// [`ConsultRequest`]: an agent consults another phase's author
        /// agent its phase's `talk_to` allows (not terminal).
        ConsultRequest = "consult.request",
        /// [`ConsultAnswer`]: the consulted agent answers (terminal for
        /// `consult`; the manager's ruling on `{consult: manager}` too).
        ConsultAnswer = "consult.answer",
        /// [`ManagerAsk`]: the user asks the objective's manager.
        ManagerAsk = "manager.ask",
        /// [`ManagerReply`]: the manager ends its run (terminal for
        /// `manage`).
        ManagerReply = "manager.reply",
        /// [`ManagerAnswer`]: the manager answers an agent's question from
        /// the record (`answer_from_record`).
        ManagerAnswer = "manager.answer",
        /// [`ManagerGuide`]: non-binding guidance to a working agent
        /// (`guide`).
        ManagerGuide = "manager.guide",
        /// [`ManagerNoteOp`]: item context (`add_context`) or a phase
        /// digest (`digest`).
        ManagerNote = "manager.note",
        /// [`ManagerApprove`]: the approval `human` requires on a listed
        /// phase (`approve_phases`), or "add for this objective" on an
        /// interface request (`approve_interfaces`).
        ManagerApprove = "manager.approve",
    }
}

use Persona as P;

const USER: &[Persona] = &[P::User];
const ALL_AGENTS_AND_USER: &[Persona] = &[
    P::User,
    P::Researcher,
    P::Architect,
    P::Challenger,
    P::Planner,
    P::Implementer,
    P::Reviewer,
    P::Integrator,
    P::Tester,
    P::Author,
    P::Checker,
];
const MANAGER: &[Persona] = &[P::Manager];
const CONSULTED: &[Persona] = &[
    P::Researcher,
    P::Architect,
    P::Challenger,
    P::Planner,
    P::Implementer,
    P::Reviewer,
    P::Integrator,
    P::Tester,
    P::Author,
    P::Checker,
    P::Manager,
];
const ALL_AGENTS: &[Persona] = &[
    P::Researcher,
    P::Architect,
    P::Challenger,
    P::Planner,
    P::Implementer,
    P::Reviewer,
    P::Integrator,
    P::Tester,
    P::Author,
    P::Checker,
];

/// The persona permission matrix (Go `api.Permitted`, plus
/// `verify.complete`): the personas that may submit `op`. The coordinator is
/// internal and may do anything; it is not listed.
///
/// Agents can never add, update or remove criteria, dismiss findings, accept
/// exceptions or answer questions. `approval.submit` is further restricted
/// by target kind (baseline → challenger, user; plan → architect, user;
/// task → the task's reviewer assignment, user; output → its phase's
/// checker assignment, user; candidate → user), and
/// `task.submit` / `task.block` to the task's implementer assignment.
pub const fn permitted(op: Op) -> &'static [Persona] {
    match op {
        Op::ObjectiveCreate
        | Op::ObjectiveUpdate
        | Op::ObjectivePause
        | Op::ObjectiveResume
        | Op::ObjectiveCancel
        | Op::CriterionAdd
        | Op::CriterionUpdate
        | Op::CriterionRemove
        | Op::ObjectiveSetPlan => USER,
        Op::PlanSelect => &[P::Selector],
        Op::BriefPut => &[P::Researcher],
        Op::SectionPut | Op::SectionRemove | Op::BaselinePropose => &[P::Architect],
        Op::PlanPropose => &[P::Planner],
        Op::ApprovalSubmit => &[
            P::Challenger,
            P::Architect,
            P::Reviewer,
            P::Checker,
            P::User,
        ],
        Op::OutputSubmit => &[P::Author],
        Op::InterfaceRequest | Op::FieldSupply => ALL_AGENTS,
        Op::TaskSubmit | Op::TaskBlock => &[P::Implementer],
        Op::CandidateRecord => &[P::Integrator],
        Op::EvidenceRecord | Op::VerifyComplete => &[P::Tester],
        Op::FindingOpen => ALL_AGENTS_AND_USER,
        Op::FindingResolve | Op::FindingDismiss => USER,
        Op::QuestionAsk => ALL_AGENTS,
        Op::QuestionAnswer | Op::ExceptionAccept | Op::ExceptionRevoke | Op::JobRetry => USER,
        Op::JobPark | Op::ConsultRequest => ALL_AGENTS,
        Op::ConsultAnswer => CONSULTED,
        Op::ManagerAsk => USER,
        Op::ManagerReply
        | Op::ManagerAnswer
        | Op::ManagerGuide
        | Op::ManagerNote
        | Op::ManagerApprove => MANAGER,
    }
}

/// Whether `persona` may submit `op` ([`Persona::Coordinator`] always may).
pub fn is_permitted(op: Op, persona: Persona) -> bool {
    persona == Persona::Coordinator || permitted(op).contains(&persona)
}

/// The ops whose acceptance ends an attempt of `kind` successfully. Each job
/// kind has exactly one terminal op, except `implement`, which ends with
/// either a submission or a block. A worker may make other reports first
/// (questions, findings, evidence); a process that exits without a terminal
/// report is retried.
pub const fn terminal_ops(kind: JobKind) -> &'static [Op] {
    match kind {
        JobKind::Research => &[Op::BriefPut],
        JobKind::Design => &[Op::BaselinePropose],
        JobKind::Challenge | JobKind::PlanCheck | JobKind::Review => &[Op::ApprovalSubmit],
        JobKind::Plan => &[Op::PlanPropose],
        JobKind::Implement => &[Op::TaskSubmit, Op::TaskBlock],
        JobKind::Integrate => &[Op::CandidateRecord],
        JobKind::Verify => &[Op::VerifyComplete],
        JobKind::Select => &[Op::PlanSelect],
        JobKind::Custom => &[Op::OutputSubmit],
        JobKind::CustomCheck => &[Op::ApprovalSubmit],
        JobKind::Supply => &[Op::FieldSupply],
        JobKind::Consult => &[Op::ConsultAnswer],
        JobKind::Manage => &[Op::ManagerReply],
    }
}

// ------------------------------------------------------------------ report

/// A report: the single mutation request.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ReportRequest {
    /// Unique per logical report. Tools may omit it; the service then derives
    /// one from (attempt, tool, canonical arguments).
    #[serde(default)]
    pub request_id: String,
    /// Empty only for `objective.create`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub objective_id: String,
    /// Record revisions the report was computed against, in addition to each
    /// change's own `expected_rev`. Any mismatch is a conflict.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "null_default"
    )]
    pub expected: BTreeMap<String, i64>,
    /// The changes, applied in order.
    #[serde(default, deserialize_with = "null_default")]
    pub changes: Vec<Change>,
    /// Acknowledges events for the reporter's own cursor (consumer =
    /// assignment ID, or `consumer` for the user). 0 = no ack.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub last_processed_seq: i64,
    /// Cursor name for the user's ack.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub consumer: String,
    /// Free-text summary kept in history.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// One typed operation. `data` is the op's payload; see [`ChangeData`] for
/// typed access.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// The operation.
    pub op: Op,
    /// Targets an existing record. Must be empty for creations: the engine
    /// assigns IDs deterministically from the request ID and change index
    /// (see [`crate::ids::change_id`]) so that replays are stable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// Expected current revision of `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_rev: Option<i64>,
    /// The payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl Change {
    /// A change carrying `data`, targeting nothing.
    pub fn new(data: ChangeData) -> Result<Self> {
        Ok(Change {
            op: data.op(),
            id: String::new(),
            expected_rev: None,
            data: data.to_value()?,
        })
    }

    /// A change carrying `data`, targeting `id`.
    pub fn targeting(id: impl Into<String>, data: ChangeData) -> Result<Self> {
        let mut c = Self::new(data)?;
        c.id = id.into();
        Ok(c)
    }

    /// Sets `expected_rev`.
    #[must_use]
    pub fn expecting(mut self, rev: i64) -> Self {
        self.expected_rev = Some(rev);
        self
    }

    /// Strictly decodes `data` as `T` (Go `decodePayload`): unknown fields
    /// are rejected, `null` members count as absent, and absent or `null`
    /// data decodes as `{}`. Errors are [`Error::invalid`]
    /// (`invalid <op> payload: …`).
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T> {
        let v = match &self.data {
            None | Some(Value::Null) => Value::Object(Default::default()),
            Some(v) => v.clone(),
        };
        decode_strict(v)
            .map_err(|e| Error::invalid(format!("invalid {} payload: {}", self.op, e.message)))
    }

    /// Strictly decodes `data` into the typed payload for `op`.
    pub fn data(&self) -> Result<ChangeData> {
        use ChangeData as D;
        Ok(match self.op {
            Op::ObjectiveCreate => D::ObjectiveCreate(self.decode()?),
            Op::ObjectiveUpdate => D::ObjectiveUpdate(self.decode()?),
            Op::ObjectivePause => D::ObjectivePause(self.decode()?),
            Op::ObjectiveResume => D::ObjectiveResume,
            Op::ObjectiveCancel => D::ObjectiveCancel(self.decode()?),
            Op::CriterionAdd => D::CriterionAdd(self.decode()?),
            Op::CriterionUpdate => D::CriterionUpdate(self.decode()?),
            Op::CriterionRemove => D::CriterionRemove(self.decode()?),
            Op::BriefPut => D::BriefPut(self.decode()?),
            Op::SectionPut => D::SectionPut(self.decode()?),
            Op::SectionRemove => D::SectionRemove(self.decode()?),
            Op::BaselinePropose => D::BaselinePropose(self.decode()?),
            Op::PlanPropose => D::PlanPropose(self.decode()?),
            Op::ApprovalSubmit => D::ApprovalSubmit(self.decode()?),
            Op::TaskSubmit => D::TaskSubmit(self.decode()?),
            Op::TaskBlock => D::TaskBlock(self.decode()?),
            Op::CandidateRecord => D::CandidateRecord(self.decode()?),
            Op::EvidenceRecord => D::EvidenceRecord(self.decode()?),
            Op::FindingOpen => D::FindingOpen(self.decode()?),
            Op::FindingResolve => D::FindingResolve(self.decode()?),
            Op::FindingDismiss => D::FindingDismiss(self.decode()?),
            Op::QuestionAsk => D::QuestionAsk(self.decode()?),
            Op::QuestionAnswer => D::QuestionAnswer(self.decode()?),
            Op::ExceptionAccept => D::ExceptionAccept(self.decode()?),
            Op::ExceptionRevoke => D::ExceptionRevoke(self.decode()?),
            Op::JobRetry => D::JobRetry(self.decode()?),
            Op::VerifyComplete => D::VerifyComplete(self.decode()?),
            Op::PlanSelect => D::PlanSelect(self.decode()?),
            Op::ObjectiveSetPlan => D::ObjectiveSetPlan(self.decode()?),
            Op::OutputSubmit => D::OutputSubmit(self.decode()?),
            Op::InterfaceRequest => D::InterfaceRequest(self.decode()?),
            Op::FieldSupply => D::FieldSupply(self.decode()?),
            Op::JobPark => D::JobPark(self.decode()?),
            Op::ConsultRequest => D::ConsultRequest(self.decode()?),
            Op::ConsultAnswer => D::ConsultAnswer(self.decode()?),
            Op::ManagerAsk => D::ManagerAsk(self.decode()?),
            Op::ManagerReply => D::ManagerReply(self.decode()?),
            Op::ManagerAnswer => D::ManagerAnswer(self.decode()?),
            Op::ManagerGuide => D::ManagerGuide(self.decode()?),
            Op::ManagerNote => D::ManagerNote(self.decode()?),
            Op::ManagerApprove => D::ManagerApprove(self.decode()?),
        })
    }
}

/// A change's payload, typed by op. One variant per [`Op`].
#[derive(Debug, Clone, PartialEq)]
#[allow(missing_docs)]
pub enum ChangeData {
    ObjectiveCreate(ObjectiveCreate),
    ObjectiveUpdate(ObjectiveUpdate),
    ObjectivePause(Reason),
    ObjectiveResume,
    ObjectiveCancel(Reason),
    CriterionAdd(Criterion),
    CriterionUpdate(Criterion),
    CriterionRemove(Reason),
    BriefPut(Brief),
    SectionPut(SectionPut),
    SectionRemove(SectionRemove),
    BaselinePropose(BaselinePropose),
    PlanPropose(PlanPropose),
    ApprovalSubmit(ApprovalSubmit),
    TaskSubmit(TaskSubmit),
    TaskBlock(Reason),
    CandidateRecord(CandidateRecord),
    EvidenceRecord(EvidenceRecord),
    FindingOpen(FindingOpen),
    FindingResolve(Reason),
    FindingDismiss(Reason),
    QuestionAsk(QuestionAsk),
    QuestionAnswer(Answer),
    ExceptionAccept(Exception),
    ExceptionRevoke(Reason),
    JobRetry(JobRetry),
    VerifyComplete(VerifyComplete),
    PlanSelect(PlanSelect),
    ObjectiveSetPlan(ObjectiveSetPlan),
    OutputSubmit(OutputSubmit),
    InterfaceRequest(InterfaceRequest),
    FieldSupply(FieldSupply),
    JobPark(JobPark),
    ConsultRequest(ConsultRequest),
    ConsultAnswer(ConsultAnswer),
    ManagerAsk(ManagerAsk),
    ManagerReply(ManagerReply),
    ManagerAnswer(ManagerAnswer),
    ManagerGuide(ManagerGuide),
    ManagerNote(ManagerNoteOp),
    ManagerApprove(ManagerApprove),
}

impl ChangeData {
    /// The op this payload belongs to.
    pub fn op(&self) -> Op {
        use ChangeData as D;
        match self {
            D::ObjectiveCreate(_) => Op::ObjectiveCreate,
            D::ObjectiveUpdate(_) => Op::ObjectiveUpdate,
            D::ObjectivePause(_) => Op::ObjectivePause,
            D::ObjectiveResume => Op::ObjectiveResume,
            D::ObjectiveCancel(_) => Op::ObjectiveCancel,
            D::CriterionAdd(_) => Op::CriterionAdd,
            D::CriterionUpdate(_) => Op::CriterionUpdate,
            D::CriterionRemove(_) => Op::CriterionRemove,
            D::BriefPut(_) => Op::BriefPut,
            D::SectionPut(_) => Op::SectionPut,
            D::SectionRemove(_) => Op::SectionRemove,
            D::BaselinePropose(_) => Op::BaselinePropose,
            D::PlanPropose(_) => Op::PlanPropose,
            D::ApprovalSubmit(_) => Op::ApprovalSubmit,
            D::TaskSubmit(_) => Op::TaskSubmit,
            D::TaskBlock(_) => Op::TaskBlock,
            D::CandidateRecord(_) => Op::CandidateRecord,
            D::EvidenceRecord(_) => Op::EvidenceRecord,
            D::FindingOpen(_) => Op::FindingOpen,
            D::FindingResolve(_) => Op::FindingResolve,
            D::FindingDismiss(_) => Op::FindingDismiss,
            D::QuestionAsk(_) => Op::QuestionAsk,
            D::QuestionAnswer(_) => Op::QuestionAnswer,
            D::ExceptionAccept(_) => Op::ExceptionAccept,
            D::ExceptionRevoke(_) => Op::ExceptionRevoke,
            D::JobRetry(_) => Op::JobRetry,
            D::VerifyComplete(_) => Op::VerifyComplete,
            D::PlanSelect(_) => Op::PlanSelect,
            D::ObjectiveSetPlan(_) => Op::ObjectiveSetPlan,
            D::OutputSubmit(_) => Op::OutputSubmit,
            D::InterfaceRequest(_) => Op::InterfaceRequest,
            D::FieldSupply(_) => Op::FieldSupply,
            D::JobPark(_) => Op::JobPark,
            D::ConsultRequest(_) => Op::ConsultRequest,
            D::ConsultAnswer(_) => Op::ConsultAnswer,
            D::ManagerAsk(_) => Op::ManagerAsk,
            D::ManagerReply(_) => Op::ManagerReply,
            D::ManagerAnswer(_) => Op::ManagerAnswer,
            D::ManagerGuide(_) => Op::ManagerGuide,
            D::ManagerNote(_) => Op::ManagerNote,
            D::ManagerApprove(_) => Op::ManagerApprove,
        }
    }

    /// The payload as JSON; `None` for payload-less ops.
    pub fn to_value(&self) -> Result<Option<Value>> {
        use ChangeData as D;
        fn enc<T: Serialize>(v: &T) -> Result<Option<Value>> {
            serde_json::to_value(v)
                .map(Some)
                .map_err(|e| Error::internal(format!("encode change payload: {e}")))
        }
        match self {
            D::ObjectiveCreate(p) => enc(p),
            D::ObjectiveUpdate(p) => enc(p),
            D::ObjectivePause(p)
            | D::ObjectiveCancel(p)
            | D::CriterionRemove(p)
            | D::TaskBlock(p)
            | D::FindingResolve(p)
            | D::FindingDismiss(p)
            | D::ExceptionRevoke(p) => enc(p),
            D::ObjectiveResume => Ok(None),
            D::CriterionAdd(p) | D::CriterionUpdate(p) => enc(p),
            D::BriefPut(p) => enc(p),
            D::SectionPut(p) => enc(p),
            D::SectionRemove(p) => enc(p),
            D::BaselinePropose(p) => enc(p),
            D::PlanPropose(p) => enc(p),
            D::ApprovalSubmit(p) => enc(p),
            D::TaskSubmit(p) => enc(p),
            D::CandidateRecord(p) => enc(p),
            D::EvidenceRecord(p) => enc(p),
            D::FindingOpen(p) => enc(p),
            D::QuestionAsk(p) => enc(p),
            D::QuestionAnswer(p) => enc(p),
            D::ExceptionAccept(p) => enc(p),
            D::JobRetry(p) => enc(p),
            D::VerifyComplete(p) => enc(p),
            D::PlanSelect(p) => enc(p),
            D::ObjectiveSetPlan(p) => enc(p),
            D::OutputSubmit(p) => enc(p),
            D::InterfaceRequest(p) => enc(p),
            D::FieldSupply(p) => enc(p),
            D::JobPark(p) => enc(p),
            D::ConsultRequest(p) => enc(p),
            D::ConsultAnswer(p) => enc(p),
            D::ManagerAsk(p) => enc(p),
            D::ManagerReply(p) => enc(p),
            D::ManagerAnswer(p) => enc(p),
            D::ManagerGuide(p) => enc(p),
            D::ManagerNote(p) => enc(p),
            D::ManagerApprove(p) => enc(p),
        }
    }
}

// ---- change payloads

/// `objective.create`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ObjectiveCreate {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Existing local Git repository.
    #[serde(default)]
    pub repo_path: String,
    /// Default: the repository's current branch.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_branch: String,
    /// At least one.
    #[serde(default, deserialize_with = "null_default")]
    pub criteria: Vec<Criterion>,
    /// Per-objective config overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<ConfigOverrides>,
    /// The plan to run (else the project's, the selector's or the
    /// built-in default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The difficulty (`trivial`, `small`, `medium`, `large`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    /// Phase ids to skip (`Some(vec![])`: skip nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_phases: Option<Vec<String>>,
}

/// `objective.set_plan` payload: re-plans an objective. Missing fields come
/// from the project's and the selector's defaults and rules.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ObjectiveSetPlan {
    /// The plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The difficulty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    /// Phase ids to skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_phases: Option<Vec<String>>,
    /// Why (recorded on the decision).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// `plan.select` payload: the selector agent's judgement.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanSelect {
    /// `trivial`, `small`, `medium` or `large`.
    #[serde(default)]
    pub difficulty: String,
    /// Why.
    #[serde(default)]
    pub rationale: String,
    /// Optional phase ids to skip.
    #[serde(default, deserialize_with = "null_default")]
    pub skip_phases: Vec<String>,
}
/// `objective.update`: absent fields are unchanged.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ObjectiveUpdate {
    /// New title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// New description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// New overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<ConfigOverrides>,
}

/// A free-text reason (pause, cancel, remove, block, resolve, dismiss,
/// revoke).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Reason {
    /// The reason.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// `section.put`: creates or updates the section with natural key `key`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SectionPut {
    /// Natural key.
    #[serde(default)]
    pub key: String,
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Body.
    #[serde(default)]
    pub body: String,
}

/// `section.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SectionRemove {
    /// Natural key.
    #[serde(default)]
    pub key: String,
}

/// `baseline.propose`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BaselinePropose {
    /// Rationale.
    #[serde(default)]
    pub rationale: String,
    /// The phase's declared outputs (a JSON object), validated against the
    /// plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// One task of a [`PlanPropose`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanTask {
    /// Plan-local key, used by `deps`; becomes the task record key.
    #[serde(default)]
    pub key: String,
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Criterion IDs.
    #[serde(default, deserialize_with = "null_default")]
    pub criteria: Vec<String>,
    /// Keys of other tasks in this plan.
    #[serde(default, deserialize_with = "null_default")]
    pub deps: Vec<String>,
    /// Tests to add/run.
    #[serde(default)]
    pub tests: String,
}

/// `plan.propose`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanPropose {
    /// The tasks.
    #[serde(default, deserialize_with = "null_default")]
    pub tasks: Vec<PlanTask>,
    /// The phase's declared outputs (a JSON object), validated against the
    /// plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// `approval.submit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalSubmit {
    /// Exact revision being judged.
    #[serde(default)]
    pub target: Ref,
    /// The judged commit (tasks, candidates).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_commit: String,
    /// approve | challenge.
    pub verdict: Verdict,
    /// Why (required for a challenge).
    #[serde(default)]
    pub rationale: String,
    /// Conditions.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub conditions: Vec<String>,
}

/// `task.submit`.
///
/// Commits are observed, not claimed: the service commits the task worktree
/// and fills `candidate_commit`, `base_commit` and `branch` from the
/// [`crate::WorkspaceInspector`]. Values supplied by a worker are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskSubmit {
    /// Filled by the service (observed HEAD of the task worktree).
    #[serde(default)]
    pub candidate_commit: String,
    /// The implementer's summary.
    #[serde(default)]
    pub summary: String,
    /// Filled by the service (the task's base commit).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_commit: String,
    /// Filled by the service (the task branch).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// The task's declared outputs (a JSON object), validated against the
    /// plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// `candidate.record`.
///
/// Commits are observed, not claimed: the service commits the integration
/// worktree and fills `commit` and `branch` from the
/// [`crate::WorkspaceInspector`]. Values supplied by a worker are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRecord {
    /// Filled by the service (observed HEAD of the integration worktree).
    #[serde(default)]
    pub commit: String,
    /// Filled by the service (the integration branch).
    #[serde(default)]
    pub branch: String,
    /// Every non-cancelled task with its approved commit.
    #[serde(default, deserialize_with = "null_default")]
    pub tasks: Vec<TaskCommit>,
    /// How it was built.
    #[serde(default)]
    pub build_command: String,
    /// Verification environment name.
    #[serde(default)]
    pub environment: String,
    /// pass | fail.
    pub build_result: CheckResult,
    /// Build log artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_log: Option<ArtifactRef>,
    /// Notes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// The phase's declared outputs (a JSON object), validated against the
    /// plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// `evidence.record`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    /// The criterion.
    #[serde(default)]
    pub criterion_id: String,
    /// Defaults to the current revision; if given it must be current.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub criterion_rev: i64,
    /// Defaults to the current candidate; if given it must be current.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_id: String,
    /// Verification environment name.
    #[serde(default)]
    pub environment: String,
    /// What was done.
    #[serde(default)]
    pub procedure: String,
    /// pass | fail.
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

/// `finding.open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingOpen {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Detail.
    #[serde(default)]
    pub detail: String,
    /// code | interface | assumption | product.
    pub route: Route,
    /// blocking | non_blocking.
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
    /// The custom phase the finding is about (a phase id of the
    /// objective's plan); a blocking finding then reopens that phase.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
}

/// `output.submit`: the document of a custom `document` phase. The phase is
/// the submitting job's; `phase`, if given, must name it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OutputSubmit {
    /// The phase id (optional; defaults to the job's phase).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
    /// Title.
    #[serde(default)]
    pub title: String,
    /// One-paragraph summary.
    #[serde(default)]
    pub summary: String,
    /// The document, in Markdown.
    #[serde(default)]
    pub body: String,
    /// Optional structured data (a JSON object), stored with the document
    /// and passed to later phases as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// `question.ask`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QuestionAsk {
    /// Title.
    #[serde(default)]
    pub title: String,
    /// Context.
    #[serde(default)]
    pub context: String,
    /// Options.
    #[serde(default, deserialize_with = "null_default")]
    pub options: Vec<QuestionOption>,
    /// Recommendation.
    #[serde(default)]
    pub recommendation: String,
    /// Blocked record IDs.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub blocks: Vec<String>,
    /// What the answer blocks for the asking agent (default `result`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_blocks: Option<crate::record::TicketBlocks>,
    /// The part of the work it blocks (`ticket_blocks: part`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
    /// A ticket the manager answered from the record whose answer the
    /// agent does not accept: the user is asked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub insist: String,
}

/// `job.retry`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JobRetry {
    /// The job.
    #[serde(default)]
    pub job_id: String,
}

/// `verify.complete` (new in the Rust port): the tester's terminal op, sent
/// after its evidence (and any findings) for the current candidate.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VerifyComplete {
    /// The tester's summary.
    #[serde(default)]
    pub summary: String,
    /// The phase's declared outputs (a JSON object), validated against the
    /// plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// `interface.request`: an agent asks for data (or a consultation) the plan
/// does not hand it. The asking phase is the job's.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InterfaceRequest {
    /// `field` (a typed output of an earlier phase) or `talk_to` (leave to
    /// consult an earlier phase or the user).
    #[serde(default)]
    pub kind: String,
    /// field: the phase that should supply the field.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from_phase: String,
    /// field: the field name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// field: the field declaration (`{type, ...}` as in a plan's
    /// `outputs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<Value>,
    /// talk_to: a phase id, or `human`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// talk_to: `anytime` (default) or `no_accord`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub when: String,
    /// talk_to: bound on consultations (0: none).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub max: i64,
    /// Why the data is needed.
    #[serde(default)]
    pub why: String,
    /// What the agent would do without it.
    #[serde(default)]
    pub without_it: String,
    /// What the outcome blocks for the asking agent (default `result`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_blocks: Option<crate::record::TicketBlocks>,
    /// The part of the work it blocks (`ticket_blocks: part`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
}

/// `field.supply`: the value of the one field a `supply` job publishes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FieldSupply {
    /// The field name (the job's).
    #[serde(default)]
    pub name: String,
    /// The value, validated against the field's declaration.
    #[serde(default)]
    pub value: Value,
}

/// `job.park`: the agent ends its attempt waiting for the answers its
/// result depends on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JobPark {
    /// What the agent has done so far (handed back when it resumes).
    #[serde(default)]
    pub done_so_far: String,
    /// The tickets it waits on (informative; the engine knows them).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub waiting_on: Vec<String>,
}

/// `consult.request`: a question to another phase's author agent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConsultRequest {
    /// The phase to consult (one the asker's phase may talk to anytime).
    #[serde(default)]
    pub phase: String,
    /// The question.
    #[serde(default)]
    pub question: String,
    /// Context for the consulted agent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context: String,
    /// What the answer blocks (default `result`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_blocks: Option<crate::record::TicketBlocks>,
    /// The part of the work it blocks.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub part: String,
}

/// `consult.answer`: the consulted agent's answer (and ruling).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConsultAnswer {
    /// The answer.
    #[serde(default)]
    pub answer: String,
    /// The ruling (required on a dispute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruling: Option<crate::record::Ruling>,
    /// Typed data for the asker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// The consultation (the manager's rulings name it; a consult job's
    /// is its subject).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub consultation: String,
}

/// `manager.ask`: the user's question to the objective's manager.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerAsk {
    /// The question (or a status request).
    #[serde(default)]
    pub question: String,
}

/// `manager.reply`: the manager's reply that ends its run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerReply {
    /// The reply (to the user's questions in this run; else a summary of
    /// what the run did).
    #[serde(default)]
    pub answer: String,
    /// The records the reply is based on.
    #[serde(default, deserialize_with = "null_default")]
    pub based_on: Vec<String>,
}

/// `manager.answer`: the manager answers an agent's question itself.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerAnswer {
    /// The question (the agent's ticket).
    #[serde(default)]
    pub ticket: String,
    /// The answer: an option key of the question, or text.
    #[serde(default)]
    pub answer: String,
    /// Records of this objective that settle the question.
    #[serde(default, deserialize_with = "null_default")]
    pub based_on: Vec<String>,
}

/// `manager.guide`: guidance to the agents of a phase or a task.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerGuide {
    /// The phase id (or empty with `task`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
    /// The task id (or empty with `phase`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task: String,
    /// The guidance.
    #[serde(default)]
    pub text: String,
    /// Also open a blocking finding on the phase (or task), e.g. when a
    /// later answer contradicts a submitted result.
    #[serde(default, skip_serializing_if = "is_false")]
    pub finding: bool,
}

/// `manager.note`: context for an inbox item or a phase digest.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerNoteOp {
    /// `context` (`add_context`) or `digest` (`digest`).
    #[serde(default)]
    pub kind: String,
    /// The inbox item (context) or phase (digest).
    #[serde(default)]
    pub target: String,
    /// The text.
    #[serde(default)]
    pub text: String,
    /// context: duplicate items merged into `target`.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub merges: Vec<String>,
    /// context: position in the inbox (lower first).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub order: i64,
}

/// `manager.approve`: an approval the plan lets the manager give.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManagerApprove {
    /// The `phase_approval` or `interface_request` question.
    #[serde(default)]
    pub question: String,
    /// Why.
    #[serde(default)]
    pub text: String,
}

/// The durable outcome of an accepted report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Receipt {
    /// The report.
    pub request_id: String,
    /// Its objective.
    #[serde(default)]
    pub objective_id: String,
    /// Always true for a stored receipt.
    #[serde(default)]
    pub accepted: bool,
    /// True when returned for a duplicate request.
    #[serde(default, skip_serializing_if = "is_false")]
    pub replayed: bool,
    /// First event written by this report.
    #[serde(default)]
    pub first_seq: i64,
    /// Last event written by this report.
    #[serde(default)]
    pub last_seq: i64,
    /// Resulting revisions, in change order (then derived).
    #[serde(default, deserialize_with = "null_default")]
    pub records: Vec<Ref>,
    /// Job IDs queued as a result.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub jobs: Vec<String>,
    /// The reporter's cursor after the ack.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub cursor: i64,
}
