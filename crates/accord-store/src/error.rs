//! The store's error type and its mapping onto [`accord_core::Error`].

use std::collections::BTreeMap;
use std::io;

use accord_core::error::ConflictDetail;

/// `Result` with [`StoreError`].
pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Errors returned by the store (Go `store.Err*` and `*store.RevConflict`).
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A requested row does not exist (Go `ErrNotFound`).
    #[error("store: not found: {0}")]
    NotFound(String),
    /// Creating a row whose ID (or record natural key, receipt request ID, …)
    /// already exists (Go `ErrExists`).
    #[error("store: already exists: {0}")]
    Exists(String),
    /// `update_record`'s expected revision does not match the current one.
    /// `actual` is -1 when the row changed underneath the update.
    #[error("store: record {id}: expected rev {expected}, current rev {actual}")]
    RevConflict {
        /// The record.
        id: String,
        /// The revision the caller expected.
        expected: i64,
        /// The record's current revision.
        actual: i64,
    },
    /// `advance_cursor` on an existing cursor with a different objective
    /// scope (Go `ErrCursorScope`).
    #[error("store: cursor objective scope mismatch: {0}")]
    CursorScope(String),
    /// `renew_lease` on an attempt that is not running or is owned by
    /// someone else (Go `ErrLeaseLost`).
    #[error("store: lease lost: attempt {0}")]
    LeaseLost(String),
    /// A caller-supplied value is malformed (missing required field, invalid
    /// JSON, invalid sha256, non-empty backup destination, …).
    #[error("store: {0}")]
    Invalid(String),
    /// A stored value could not be decoded, or the database is from a newer
    /// schema.
    #[error("store: {0}")]
    Corrupt(String),
    /// SQLite failed.
    #[error("store: sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A filesystem operation failed.
    #[error("store: {context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

impl StoreError {
    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        StoreError::Io {
            context: context.into(),
            source,
        }
    }

    /// Whether this is [`StoreError::NotFound`].
    pub fn is_not_found(&self) -> bool {
        matches!(self, StoreError::NotFound(_))
    }

    /// Whether this is [`StoreError::Exists`].
    pub fn is_exists(&self) -> bool {
        matches!(self, StoreError::Exists(_))
    }
}

impl From<StoreError> for accord_core::Error {
    /// The Go coordinator's `mapErr`: rev conflicts become `conflict` with
    /// `{id: {expected, actual}}` details, not-found `not_found`, exists
    /// `conflict`, cursor scope and caller mistakes `invalid`, anything else
    /// `internal`.
    fn from(e: StoreError) -> Self {
        use accord_core::Error;
        match e {
            StoreError::RevConflict {
                id,
                expected,
                actual,
            } => {
                let mut m = BTreeMap::new();
                m.insert(id, ConflictDetail { expected, actual });
                Error::conflict_revisions(
                    "stale expected revision(s); re-read and resubmit with a new request ID",
                    &m,
                )
            }
            StoreError::NotFound(_) => Error::not_found(e.to_string()),
            StoreError::Exists(_) => Error::conflict(e.to_string()),
            StoreError::CursorScope(_) | StoreError::Invalid(_) => Error::invalid(e.to_string()),
            StoreError::LeaseLost(_)
            | StoreError::Corrupt(_)
            | StoreError::Sqlite(_)
            | StoreError::Io { .. } => Error::internal(e.to_string()),
        }
    }
}
