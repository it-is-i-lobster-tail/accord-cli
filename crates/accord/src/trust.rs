//! Owner-local management of repository grants.
use std::path::PathBuf;

use accord_core::trust;
use clap::Subcommand;
use serde_json::json;

use crate::{App, CliError, Result};

/// Local commands. Grants are private to the selected Accord home.
#[derive(Debug, Subcommand)]
pub enum TrustCmd {
    /// Allow Accord to run work in this Git checkout.
    Grant { path: PathBuf },
    /// Remove a repository grant.
    Revoke { path: PathBuf },
    /// Check whether this checkout has a current grant.
    Status { path: PathBuf },
}

impl App {
    pub(crate) fn trust(&mut self, cmd: TrustCmd) -> Result<()> {
        let home = self.data_dir();
        let out = match cmd {
            TrustCmd::Grant { path } => {
                let root =
                    trust::grant(&home, &path).map_err(|e| CliError::Other(e.to_string()))?;
                json!({"trusted": true, "repo_path": root})
            }
            TrustCmd::Revoke { path } => {
                trust::revoke(&home, &path).map_err(|e| CliError::Other(e.to_string()))?;
                json!({"trusted": false, "repo_path": path})
            }
            TrustCmd::Status { path } => match trust::require(&home, &path) {
                Ok(root) => json!({"trusted": true, "repo_path": root}),
                Err(e) => json!({"trusted": false, "repo_path": path, "reason": e.message}),
            },
        };
        self.out(&out)
    }
}
