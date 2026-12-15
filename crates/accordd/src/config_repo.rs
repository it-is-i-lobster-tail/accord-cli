//! The configuration repository (`<data>/config`, docs/PLANS.md "Files"):
//! opened once at start and shared by the MCP tools, the web editor and
//! (through [`crate::Service::config_repo`]) the engine's plan source.

use std::path::Path;
use std::sync::Arc;

use accord_config::{ConfigRepo, SyncReport};
use accord_core::Clock;

use crate::DaemonError;

/// Opens (creating and initialising on first start) `<data>/config` and
/// commits hand edits made while the service was stopped, logging them.
pub fn open(
    data_dir: &Path,
    config: &accord_core::Config,
    clock: Arc<dyn Clock>,
) -> Result<(ConfigRepo, Option<SyncReport>), DaemonError> {
    let repo = ConfigRepo::open(data_dir, config, clock)
        .map_err(|e| DaemonError::Setup(format!("configuration repository: {}", e.message)))?;
    let report = match repo.sync() {
        Ok(r) => r,
        Err(e) => {
            // Not fatal: every later operation syncs again.
            tracing::warn!(error = %e.message, "configuration repository: sync at start");
            None
        }
    };
    log_sync(report.as_ref());
    match repo.loaded() {
        Ok(l) if !l.problems.is_empty() => tracing::warn!(
            commit = %l.commit,
            files = ?l.problems.iter().map(|p| p.file.as_str()).collect::<Vec<_>>(),
            "configuration repository: files with problems (invalid plans are not selectable)"
        ),
        Ok(l) => {
            tracing::info!(commit = %l.commit, root = %repo.root().display(), "configuration repository ready")
        }
        Err(e) => tracing::warn!(error = %e.message, "configuration repository: read"),
    }
    Ok((repo, report))
}

/// Logs hand edits committed by a sync.
pub fn log_sync(report: Option<&SyncReport>) {
    if let Some(r) = report {
        tracing::info!(
            commit = %r.short_id,
            files = ?r.files,
            invalid = r.problems.len(),
            "configuration repository: committed edits made outside Accord"
        );
    }
}
