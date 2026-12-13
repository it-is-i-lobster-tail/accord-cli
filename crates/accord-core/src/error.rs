//! The error type that crosses crate and wire boundaries (port of the error
//! section of `internal/api/api.go`).
//!
//! Errors travel as `{"code", "message", "details"}`. Crates use `thiserror`
//! internally and convert to [`Error`] at their public boundary.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

string_enum! {
    /// Error codes (Go `api.Code*`).
    pub enum Code("error code") {
        /// Malformed request or payload.
        Invalid = "invalid",
        /// Bad or expired credential.
        Unauthorized = "unauthorized",
        /// The caller's persona may not perform this operation.
        Forbidden = "forbidden",
        /// The named record, job, artifact … does not exist.
        NotFound = "not_found",
        /// An expected revision does not match; reconcile and resubmit with a
        /// NEW request ID.
        Conflict = "conflict",
        /// The same request ID was used with different content.
        RequestIdReuse = "request_id_reuse",
        /// A phase gate or state-machine rule forbids the change now.
        Gate = "gate",
        /// Anything else: a bug or an I/O failure.
        Internal = "internal",
    }
}

/// Accord's error: a [`Code`], a human-readable message and optional
/// structured details.
///
/// For [`Code::Conflict`] the details are a map of record ID to
/// [`ConflictDetail`] (see [`Error::conflict_revisions`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Error {
    /// The machine-readable code.
    pub code: Code,
    /// The human-readable message.
    pub message: String,
    /// Optional structured details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// `Result` with [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// One entry of a conflict error's details: the revision the caller expected
/// and the one that is current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictDetail {
    /// The revision the report was computed against.
    pub expected: i64,
    /// The record's current revision.
    pub actual: i64,
}

impl Error {
    /// An error with `code` and `message` and no details.
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Error {
            code,
            message: message.into(),
            details: None,
        }
    }

    /// Attaches structured details.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// [`Code::Invalid`].
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Code::Invalid, message)
    }
    /// [`Code::Unauthorized`].
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(Code::Unauthorized, message)
    }
    /// [`Code::Forbidden`].
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(Code::Forbidden, message)
    }
    /// [`Code::NotFound`].
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(Code::NotFound, message)
    }
    /// [`Code::Conflict`] without details.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(Code::Conflict, message)
    }
    /// [`Code::RequestIdReuse`].
    pub fn request_id_reuse(message: impl Into<String>) -> Self {
        Self::new(Code::RequestIdReuse, message)
    }
    /// [`Code::Gate`].
    pub fn gate(message: impl Into<String>) -> Self {
        Self::new(Code::Gate, message)
    }
    /// [`Code::Internal`].
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Code::Internal, message)
    }

    /// A [`Code::Conflict`] whose details map each record ID to
    /// `{"expected": n, "actual": m}`, as the Go coordinator reports them.
    pub fn conflict_revisions(
        message: impl Into<String>,
        mismatches: &BTreeMap<String, ConflictDetail>,
    ) -> Self {
        let details = mismatches
            .iter()
            .map(|(id, d)| {
                (
                    id.clone(),
                    serde_json::json!({"expected": d.expected, "actual": d.actual}),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        Self::conflict(message).with_details(Value::Object(details))
    }

    /// Decodes conflict details back into a map (empty when absent or not in
    /// the conflict shape).
    pub fn conflict_details(&self) -> BTreeMap<String, ConflictDetail> {
        self.details
            .as_ref()
            .and_then(|d| serde_json::from_value(d.clone()).ok())
            .unwrap_or_default()
    }

    /// Whether this error has `code`.
    pub fn is(&self, code: Code) -> bool {
        self.code == code
    }
}

impl fmt::Display for Error {
    /// Renders `"<code>: <message>"`, like Go's `(*api.Error).Error`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {}

impl From<crate::ParseEnumError> for Error {
    fn from(e: crate::ParseEnumError) -> Self {
        Error::invalid(e.to_string())
    }
}

/// Returns the [`Code`] of an [`Error`] found anywhere in `err`'s source
/// chain (Go `api.CodeOf`).
pub fn code_of(err: &(dyn std::error::Error + 'static)) -> Option<Code> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if let Some(ae) = e.downcast_ref::<Error>() {
            return Some(ae.code);
        }
        cur = e.source();
    }
    None
}
