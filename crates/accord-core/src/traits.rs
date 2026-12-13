//! Small injection points: time ([`Clock`]) and worktree observation
//! ([`WorkspaceInspector`]).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use time::OffsetDateTime;

use crate::duration::Duration;
use crate::error::{Error, Result};

/// The source of wall-clock time. Everything that stamps or compares times
/// takes a `Clock` so tests can control time.
pub trait Clock: Send + Sync {
    /// The current time, in UTC.
    fn now(&self) -> OffsetDateTime;
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }
}

/// A settable clock for tests. Time stands still unless set or advanced.
#[derive(Debug)]
pub struct TestClock {
    now: Mutex<OffsetDateTime>,
}

impl TestClock {
    /// A clock reading `start`.
    pub fn new(start: OffsetDateTime) -> Self {
        TestClock {
            now: Mutex::new(start),
        }
    }

    fn lock(&self) -> MutexGuard<'_, OffsetDateTime> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the time.
    pub fn set(&self, t: OffsetDateTime) {
        *self.lock() = t;
    }

    /// Moves the time by `d` (which may be negative) and returns the new time.
    pub fn advance(&self, d: Duration) -> OffsetDateTime {
        let mut g = self.lock();
        *g += d.to_time();
        *g
    }
}

impl Default for TestClock {
    /// A clock reading 2026-01-01T00:00:00Z.
    fn default() -> Self {
        TestClock::new(time::macros::datetime!(2026-01-01 00:00:00 UTC))
    }
}

impl Clock for TestClock {
    fn now(&self) -> OffsetDateTime {
        *self.lock()
    }
}

impl<C: Clock + ?Sized> Clock for std::sync::Arc<C> {
    fn now(&self) -> OffsetDateTime {
        (**self).now()
    }
}

/// A worktree's commit as observed by the service.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ObservedCommit {
    /// The commit the worktree's branch started from.
    pub base: String,
    /// The worktree's HEAD after committing any pending changes.
    pub head: String,
    /// The worktree's branch.
    pub branch: String,
}

/// Observes worker worktrees. Commits are observed, not claimed: when a
/// worker calls `submit_task` or `record_candidate`, the engine asks the
/// inspector (implemented by the scheduler, which owns the worktrees) for
/// the real commit and ignores whatever the worker supplied.
///
/// Implementations commit any uncommitted changes in the worktree first
/// (with a service-authored message), then read HEAD. They are synchronous
/// and called from inside the engine's report handling, so they must not
/// call back into the engine.
pub trait WorkspaceInspector: Send + Sync {
    /// The task worktree of `task_id` in `objective_id`.
    ///
    /// Returns [`crate::Code::NotFound`] if the task has no worktree.
    fn observe_task(&self, objective_id: &str, task_id: &str) -> Result<ObservedCommit>;

    /// The integration worktree of `objective_id`.
    ///
    /// Returns [`crate::Code::NotFound`] if there is none.
    fn observe_integration(&self, objective_id: &str) -> Result<ObservedCommit>;

    /// Merges approved task commits mechanically, for plans without an
    /// `integrate` phase: in the integration worktree, from the base
    /// branch, merging each task commit in order. Stops at the first
    /// conflict. The default does not support it.
    fn integrate(&self, req: &IntegrationRequest) -> Result<IntegrationOutcome> {
        let _ = req;
        Err(Error::internal(
            "mechanical integration is not supported by this workspace inspector",
        ))
    }
}

/// What to merge mechanically.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntegrationRequest {
    /// The objective.
    pub objective_id: String,
    /// The objective's repository.
    pub repo_path: String,
    /// The branch work starts from.
    pub base_branch: String,
    /// `(task id, commit)` in merge order (dependencies first).
    pub tasks: Vec<(String, String)>,
}

/// The result of a mechanical integration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegrationOutcome {
    /// Every task merged cleanly.
    Merged {
        /// The integrated commit.
        commit: String,
        /// The integration branch.
        branch: String,
    },
    /// Merging `task_id` conflicted; `commit` integrates the tasks merged
    /// before it.
    Conflict {
        /// The conflicting task.
        task_id: String,
        /// The commit of the merges before the conflict (the base commit
        /// when the first task conflicts).
        commit: String,
        /// The integration branch.
        branch: String,
        /// The conflicting paths / merge output.
        detail: String,
    },
}

/// A [`WorkspaceInspector`] backed by a table, for tests.
#[derive(Debug, Default)]
pub struct FixedInspector {
    tasks: Mutex<HashMap<(String, String), ObservedCommit>>,
    integrations: Mutex<HashMap<String, ObservedCommit>>,
    conflicts: Mutex<Vec<String>>,
}

impl FixedInspector {
    /// An empty inspector: every observation is not found.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets what `observe_task(objective_id, task_id)` returns.
    pub fn set_task(&self, objective_id: &str, task_id: &str, c: ObservedCommit) {
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((objective_id.to_owned(), task_id.to_owned()), c);
    }

    /// Makes mechanical integration conflict when it merges `task_id`.
    pub fn set_conflict(&self, task_id: &str) {
        self.conflicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task_id.to_owned());
    }

    /// Stops conflicts set with [`FixedInspector::set_conflict`].
    pub fn clear_conflicts(&self) {
        self.conflicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Sets what `observe_integration(objective_id)` returns.
    pub fn set_integration(&self, objective_id: &str, c: ObservedCommit) {
        self.integrations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(objective_id.to_owned(), c);
    }
}

impl WorkspaceInspector for FixedInspector {
    fn observe_task(&self, objective_id: &str, task_id: &str) -> Result<ObservedCommit> {
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(objective_id.to_owned(), task_id.to_owned()))
            .cloned()
            .ok_or_else(|| Error::not_found(format!("no worktree for task {task_id}")))
    }

    fn observe_integration(&self, objective_id: &str) -> Result<ObservedCommit> {
        self.integrations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(objective_id)
            .cloned()
            .ok_or_else(|| {
                Error::not_found(format!(
                    "no integration worktree for objective {objective_id}"
                ))
            })
    }

    /// Merges deterministically: the commit is `sha256` of the merged
    /// commits; a task set with [`FixedInspector::set_conflict`] conflicts.
    fn integrate(&self, req: &IntegrationRequest) -> Result<IntegrationOutcome> {
        let conflicts = self
            .conflicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let branch = format!("accord/{}/integration", req.objective_id);
        let mut merged: Vec<&str> = vec![req.base_branch.as_str()];
        for (task, commit) in &req.tasks {
            if conflicts.contains(task) {
                return Ok(IntegrationOutcome::Conflict {
                    task_id: task.clone(),
                    commit: crate::ids::sha256_hex(merged.join(",")),
                    branch,
                    detail: format!("CONFLICT (content): merging task {task} ({commit})"),
                });
            }
            merged.push(commit);
        }
        Ok(IntegrationOutcome::Merged {
            commit: crate::ids::sha256_hex(merged.join(",")),
            branch,
        })
    }
}

impl<W: WorkspaceInspector + ?Sized> WorkspaceInspector for std::sync::Arc<W> {
    fn observe_task(&self, objective_id: &str, task_id: &str) -> Result<ObservedCommit> {
        (**self).observe_task(objective_id, task_id)
    }
    fn observe_integration(&self, objective_id: &str) -> Result<ObservedCommit> {
        (**self).observe_integration(objective_id)
    }
    fn integrate(&self, req: &IntegrationRequest) -> Result<IntegrationOutcome> {
        (**self).integrate(req)
    }
}
