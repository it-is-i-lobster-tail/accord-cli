//! Problems and the crate's error type.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One validation or parse problem, located by the path of the offending
/// field (`phases[2].check.max_rounds`, `agents.architect.profile.large`;
/// empty for the document root) and, for parse problems, the line and
/// column the YAML library reported (1-based).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// Path of the offending field; empty for the whole document.
    pub path: String,
    /// What is wrong.
    pub message: String,
    /// 1-based line, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// 1-based column, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

impl Problem {
    /// A problem at `path` without a source location.
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Problem {
            path: path.into(),
            message: message.into(),
            line: None,
            column: None,
        }
    }

    /// Prefixes the path with `prefix` (joined with `.` unless the path
    /// starts with an index).
    #[must_use]
    pub fn prefixed(mut self, prefix: &str) -> Self {
        self.path = join_path(prefix, &self.path);
        self
    }
}

/// Joins two path segments: `a.b`, `a[0]`, or whichever is non-empty.
pub(crate) fn join_path(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        path.to_owned()
    } else if path.is_empty() {
        prefix.to_owned()
    } else if path.starts_with('[') {
        format!("{prefix}{path}")
    } else {
        format!("{prefix}.{path}")
    }
}

impl fmt::Display for Problem {
    /// `path: message (line L, column C)`; the root path renders as `(root)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = if self.path.is_empty() {
            "(root)"
        } else {
            &self.path
        };
        write!(f, "{path}: {}", self.message)?;
        match (self.line, self.column) {
            (Some(l), Some(c)) => write!(f, " (line {l}, column {c})"),
            (Some(l), None) => write!(f, " (line {l})"),
            _ => Ok(()),
        }
    }
}

/// Errors of this crate.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    /// A document (plan, selector, projects file, or a selection) is
    /// invalid. `origin` names it (`plan "full"`, a file path,
    /// `selection`); `problems` lists every problem found.
    #[error("{origin} is invalid: {}", render_problems(.problems))]
    Invalid {
        /// What was being read or resolved.
        origin: String,
        /// Every problem, in document order.
        problems: Vec<Problem>,
    },
    /// No plan of that name exists.
    #[error("unknown plan {name:?}")]
    UnknownPlan {
        /// The requested name.
        name: String,
    },
    /// A file could not be read or written.
    #[error("{}: {source}", .path.display())]
    Io {
        /// The file or directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
}

fn render_problems(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(Problem::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

impl PlanError {
    /// An [`PlanError::Invalid`] for `origin`.
    pub fn invalid(origin: impl Into<String>, problems: Vec<Problem>) -> Self {
        PlanError::Invalid {
            origin: origin.into(),
            problems,
        }
    }

    /// The problems of an [`PlanError::Invalid`]; empty otherwise.
    pub fn problems(&self) -> &[Problem] {
        match self {
            PlanError::Invalid { problems, .. } => problems,
            _ => &[],
        }
    }

    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        PlanError::Io {
            path: path.into(),
            source,
        }
    }
}

impl From<PlanError> for accord_core::Error {
    /// `Invalid` → `invalid` with `{"problems": [...]}` details,
    /// `UnknownPlan` → `not_found`, `Io` → `internal`.
    fn from(e: PlanError) -> Self {
        let msg = e.to_string();
        match e {
            PlanError::Invalid { problems, .. } => accord_core::Error::invalid(msg)
                .with_details(serde_json::json!({ "problems": problems })),
            PlanError::UnknownPlan { .. } => accord_core::Error::not_found(msg),
            PlanError::Io { .. } => accord_core::Error::internal(msg),
        }
    }
}

/// `Result` with [`PlanError`].
pub type Result<T, E = PlanError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_core_conversion() {
        let mut p = Problem::new("phases[0].kind", "bad");
        p.line = Some(3);
        p.column = Some(5);
        assert_eq!(p.to_string(), "phases[0].kind: bad (line 3, column 5)");
        assert_eq!(Problem::new("", "x").to_string(), "(root): x");
        let e = PlanError::invalid("plan \"x\"", vec![p.clone()]);
        assert!(e.to_string().contains("phases[0].kind: bad"));
        let core: accord_core::Error = e.into();
        assert!(core.is(accord_core::Code::Invalid));
        let details = core.details.unwrap();
        assert_eq!(details["problems"][0]["path"], "phases[0].kind");
        let nf: accord_core::Error = PlanError::UnknownPlan { name: "x".into() }.into();
        assert!(nf.is(accord_core::Code::NotFound));
    }

    #[test]
    fn join() {
        assert_eq!(join_path("a", "b"), "a.b");
        assert_eq!(join_path("a", "[0].b"), "a[0].b");
        assert_eq!(join_path("", "b"), "b");
        assert_eq!(join_path("a", ""), "a");
        assert_eq!(Problem::new("x", "m").prefixed("p").path, "p.x");
    }
}
