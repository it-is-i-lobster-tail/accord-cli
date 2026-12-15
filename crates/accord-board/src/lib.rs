//! Accord's pure judgments over a snapshot of one objective: approval currency, baseline / plan / candidate
//! / evidence currency, per-criterion acceptance, readiness, phase derivation
//! and the six views.
//!
//! Everything here is a pure function of the [`State`] passed to
//! [`Board::load`]: no I/O, no database, no clock. The engine uses the same
//! functions both to render views and to make gate decisions, so a view can
//! never disagree with a gate.
//!
//! `load` decodes every record's data exactly once (and parses its state into
//! the kind's typed state enum); accessors hand out references to small typed
//! wrappers (`{rec, data, state}`) so callers never re-decode JSON. A
//! [`Board`] is immutable after `load` and is `Send + Sync`.
//!
//! # Differences from the Go package
//!
//! * A record whose state string is not valid for its kind is rejected by
//!   `load` (Go accepted any string). Record kinds are a closed enum, so the
//!   only "unknown kind" left is a second objective record, which is still
//!   rejected.
//! * The view name is a [`ViewName`]; [`Board::view_named`] keeps Go's
//!   string entry point and its `invalid` error for unknown names.
//! * A job's `attempts` is shown as `attempts_used/max_attempts` (attempts
//!   since the last user retry, which is what `max_attempts` budgets).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod acceptance;
mod board;
mod comms;
mod currency;
mod handoff;
mod interface;
mod plan;
mod published;
mod text;
mod views;

/// The status reason of an objective its user paused without giving one.
pub const PAUSED_BY_USER: &str = "paused by user";

pub use acceptance::{CriterionAcceptance, CriterionStatus, Gap, GapKind, blocks_nothing};
pub use accord_core::service::ViewName;
pub use board::{
    Approval, Baseline, Board, Brief, Candidate, Consultation, Criterion, Decision, Evidence,
    Exception, Finding, ManagerNote, ManagerRequest, Output, Plan, Published, Question, Section,
    State, Task,
};
pub use comms::{
    InboxBlock, InboxItem, TicketView, consultation_answer, inbox_rank, question_answer,
};
pub use currency::VerificationCriteria;
pub use handoff::TaskHandoff;
pub use interface::{
    InterfaceAsk, OPT_ADD, OPT_ADD_AND_SAVE, OPT_ANSWER, OPT_DECLINE, PlanFileChange,
};
pub use plan::{
    OPT_ACCEPT, OPT_APPROVE, OPT_REJECT, builtin_default_plan, phase_of, phase_of_phase,
};
pub use published::{CRITERIA_KEY, Inputs, TASKS_KEY, earlier_phase_ids};
pub use views::{
    AcceptanceItem, AcceptanceView, AttemptItem, BaselineItem, BriefItem, Budget, CandidateItem,
    CustomPhaseSummary, DecisionItem, DecisionsView, DesignView, EvidenceItem, ExceptionItem,
    FindingGroup, FindingItem, FindingsView, JobItem, OutputItem, OverviewView, PlanDecisionItem,
    PlanItem, PlanSummary, QuestionItem, RecordRef, SectionItem, TaskItem, TaskJobItem,
    VerdictItem, View, WorkView, WorkerItem,
};
