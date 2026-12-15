//! Accord's shared vocabulary.
//!
//! `accord-core` defines the types every other
//! Accord crate speaks — board records, execution rows (assignments, jobs,
//! attempts), events, configuration, report operations and their payloads,
//! the persona permission matrix, error codes and the service request /
//! response types — plus a few small traits ([`Clock`],
//! [`WorkspaceInspector`]). It performs no I/O except configuration and
//! data-directory file helpers in [`config`].
//!
//! # Wire compatibility
//!
//! Every type serialises to the same JSON as its Go counterpart: identical
//! field names, `omitempty` fields skipped when empty, identical enum strings.
//! The differences that remain are listed on the types concerned and
//! summarised here:
//!
//! * Empty lists and maps that Go leaves `nil` (and so writes as `null`) are
//!   written as `[]` / `{}`. `null` is accepted when reading.
//! * Closed string sets are Rust enums, so an unknown value is rejected when
//!   decoding rather than later during validation.
//! * Go matches JSON field names case-insensitively; serde does not.
//!
//! # Record data
//!
//! [`Record::data`] is a [`serde_json::Value`] rather than a raw JSON slice:
//! records are routinely compared, cloned, decoded into typed payloads and
//! re-encoded canonically (the report content hash sorts keys, which a
//! `Value` object does by construction), and none of that is possible on a
//! `Box<RawValue>` without re-parsing. The store writes the value's canonical
//! serialisation.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod strenum;

pub mod client_token;
pub mod config;
pub mod duration;
pub mod error;
pub mod exec;
pub mod ids;
pub mod json;
pub mod ops;
pub mod record;
pub mod service;
pub mod storage;
pub mod timefmt;
pub mod tools;
pub mod traits;
pub mod trust;
pub mod worker_tools;

pub use config::Config;
pub use duration::Duration;
pub use error::{Code, Error, Result};
pub use exec::{
    Actor, Assignment, AssignmentState, Attempt, AttemptState, Event, EventType, Identity, Job,
    JobKind, JobState, MAX_ABANDONED_PER_JOB, Persona,
};
pub use ops::{Change, ChangeData, Op, Receipt, ReportRequest};
pub use record::{Kind, Record, RecordData, Ref, Revision};
pub use strenum::ParseEnumError;
pub use traits::{
    Clock, FixedInspector, IntegrationOutcome, IntegrationRequest, ObservedCommit, SystemClock,
    TestClock, WorkspaceInspector, WorkspaceRef,
};
