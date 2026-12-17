//! The [`ConfigBackend`] trait: everything the web editor reads and writes.

use async_trait::async_trait;

use crate::types::{
    ChangeNote, Commit, CommitDiff, ConfigStatus, Document, PlanSummary, Preview, PreviewRequest,
    Problem, ProfileInfo, Saved, Schemas, Skill, SkillSummary, Validation,
};

/// Errors a backend returns. The router maps them to HTTP statuses.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BackendError {
    /// 404: the plan, skill, commit or file does not exist.
    #[error("{0}")]
    NotFound(String),
    /// 422: the document is invalid and was not saved.
    #[error("{message}")]
    Invalid {
        message: String,
        problems: Vec<Problem>,
    },
    /// 400: the request itself is malformed (bad name, missing field).
    #[error("{0}")]
    BadRequest(String),
    /// 409: the operation conflicts with the current state (e.g. deleting a
    /// built-in plan that has no user file).
    #[error("{0}")]
    Conflict(String),
    /// 500.
    #[error("{0}")]
    Internal(String),
}

impl BackendError {
    /// The stable error code sent to the web app.
    pub fn code(&self) -> &'static str {
        match self {
            BackendError::NotFound(_) => "not_found",
            BackendError::Invalid { .. } => "invalid",
            BackendError::BadRequest(_) => "bad_request",
            BackendError::Conflict(_) => "conflict",
            BackendError::Internal(_) => "internal",
        }
    }
}

/// Result alias for backend operations.
pub type BackendResult<T> = Result<T, BackendError>;

/// The configuration repository as the web editor sees it. Every write is
/// validated by the backend (the same validation the tools use) and recorded
/// as one commit; the returned [`Saved::commit`] is its id.
///
/// Object-safe (`Arc<dyn ConfigBackend>`) through `async_trait`.
#[async_trait]
pub trait ConfigBackend: Send + Sync + 'static {
    /// Objective index or an ordered page of its recorded activity.
    async fn usage(
        &self,
        objective: Option<String>,
        _after: i64,
    ) -> BackendResult<serde_json::Value> {
        if objective.is_some() {
            return Err(BackendError::NotFound("Objective not found".into()));
        }
        Ok(serde_json::json!([]))
    }

    // ---- plans ----
    /// Every plan: built-ins, user plans and overrides, valid or not.
    async fn list_plans(&self) -> BackendResult<Vec<PlanSummary>>;
    /// A plan's YAML and validation result.
    async fn get_plan(&self, name: &str) -> BackendResult<Document>;
    /// Validate plan YAML without saving.
    async fn validate_plan(&self, yaml: &str) -> BackendResult<Validation>;
    /// The resolved plan per difficulty for unsaved YAML or a stored plan.
    async fn preview_plan(&self, req: PreviewRequest) -> BackendResult<Preview>;
    /// Validate and commit `plans/<name>.yaml`. `name` must equal the
    /// file's `name`. Refuses invalid YAML with [`BackendError::Invalid`].
    async fn save_plan(&self, name: &str, yaml: &str, note: ChangeNote) -> BackendResult<Saved>;
    /// Remove a user plan (a built-in reappears if it was overridden).
    async fn delete_plan(&self, name: &str, note: ChangeNote) -> BackendResult<Saved>;

    // ---- selector.yaml ----
    async fn get_selector(&self) -> BackendResult<Document>;
    async fn validate_selector(&self, yaml: &str) -> BackendResult<Validation>;
    async fn save_selector(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved>;

    // ---- projects.yaml ----
    async fn get_projects(&self) -> BackendResult<Document>;
    async fn validate_projects(&self, yaml: &str) -> BackendResult<Validation>;
    async fn save_projects(&self, yaml: &str, note: ChangeNote) -> BackendResult<Saved>;
    /// Add a project (`project` is one entry of `projects`, in YAML shape)
    /// or replace the entry named `name`; `project.name` must equal `name`.
    async fn save_project(
        &self,
        name: &str,
        project: serde_json::Value,
        note: ChangeNote,
    ) -> BackendResult<Saved>;
    /// Remove project `name` from `projects.yaml`.
    async fn delete_project(&self, name: &str, note: ChangeNote) -> BackendResult<Saved>;

    // ---- skills/<name>/SKILL.md ----
    async fn list_skills(&self) -> BackendResult<Vec<SkillSummary>>;
    async fn get_skill(&self, name: &str) -> BackendResult<Skill>;
    async fn save_skill(
        &self,
        name: &str,
        markdown: &str,
        note: ChangeNote,
    ) -> BackendResult<Saved>;
    async fn delete_skill(&self, name: &str, note: ChangeNote) -> BackendResult<Saved>;

    // ---- reference data ----
    /// Profiles of `config.json` (read-only).
    async fn list_profiles(&self) -> BackendResult<Vec<ProfileInfo>>;
    /// JSON Schemas and the authoring guide.
    async fn schema(&self) -> BackendResult<Schemas>;

    // ---- history ----
    /// Commits, newest first, optionally only those touching `file`.
    async fn history(&self, file: Option<&str>) -> BackendResult<Vec<Commit>>;
    /// A commit's unified diff against its parent, optionally for one file.
    async fn diff(&self, commit: &str, file: Option<&str>) -> BackendResult<CommitDiff>;
    /// Restore `file` (or every file when `None`) to its content at
    /// `commit`, recorded as a new commit.
    async fn rollback(
        &self,
        commit: &str,
        file: Option<&str>,
        note: ChangeNote,
    ) -> BackendResult<Saved>;

    // ---- the repository as a whole ----
    /// Files with problems and recently committed outside edits. The
    /// default reports nothing.
    async fn status(&self) -> BackendResult<ConfigStatus> {
        Ok(ConfigStatus::default())
    }
}
