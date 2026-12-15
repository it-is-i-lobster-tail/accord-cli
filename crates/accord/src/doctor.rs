//! Diagnostics report only stable checks. Never print configuration,
//! tokens, provider names, paths, error bodies or model responses.
use super::{App, CliError, Result, VERSION};
use accord_core::{config, storage, trust};
use serde_json::json;
use std::{path::Path, time::Duration};

fn available(name: &str) -> bool {
    let path = Path::new(name);
    if path.is_absolute() {
        return storage::require_executable(path).is_ok();
    }
    path.components().count() == 1
        && std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                dir.is_absolute() && storage::require_executable(&dir.join(name)).is_ok()
            })
        })
}

impl App {
    pub(crate) async fn doctor(&mut self, repo: Option<&Path>) -> Result<()> {
        let home = self.data_dir();
        let mut problems = Vec::new();
        let mut warnings = Vec::new();
        if !available("git") {
            problems.push("Install Git and add it to PATH.");
        }
        if !std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .is_ok_and(|p| storage::require_executable(&p.with_file_name("accordd")).is_ok())
        {
            warnings.push("No adjacent daemon executable. Install both binaries together.");
        }
        let mut missing = 0;
        let mut matching_service = false;
        let mut scheduler = None;
        let safe_home = storage::check_home(&home).is_ok();
        let available_disk_bytes = safe_home.then(|| storage::available_bytes(&home)).flatten();
        if !safe_home {
            problems.push("Check Accord home storage and remove indirect paths before startup.");
        } else if home
            .join(config::RESTORE_MARKER)
            .try_exists()
            .unwrap_or(true)
        {
            problems.push(
                "Incomplete restore. Keep this home for inspection and restore into a fresh home.",
            );
        } else {
            if accord_store::Store::check_compatibility(&home).is_err() {
                problems.push("Database unavailable or incompatible. Check the daemon version and recovery guide.");
            }
            match config::load(&home) {
                Ok(cfg) if cfg.validate().is_ok() => {
                    missing = cfg
                        .providers
                        .values()
                        .filter(|p| !available(&p.binary))
                        .count();
                    if missing > 0 {
                        warnings.push("Some configured providers are missing from the CLI PATH. Check the service environment before running jobs.");
                    }
                    if cfg.allow_same_provider {
                        warnings.push("Same-provider review is enabled.");
                    }
                }
                _ => problems.push("Check configuration locally with accord config validate."),
            }
            if repo.is_some_and(|path| trust::require(&home, path).is_err()) {
                problems.push("No valid repository grant. Check storage and review the checkout before granting trust.");
            }
            if self.cli.url.is_some() || config::endpoint_file(&home).exists() {
                match tokio::time::timeout(Duration::from_secs(5), self.call("accord_status",json!({}))).await {
                    Ok(Ok(status)) => {
                        scheduler = status["scheduler_on"].as_bool();
                        matching_service = status["version"] == VERSION;
                        if !matching_service {
                            problems.push("Version mismatch. Restart the matching client and daemon pair.");
                        }
                    }
                    _ => problems.push("Endpoint did not answer an authenticated status request. Check the local service and home."),
                }
            } else {
                warnings.push("No running daemon detected. Start accordd in the foreground.");
            }
        }
        self.out(&json!({
            "version":VERSION, "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
            "ok":problems.is_empty(), "matching_service":matching_service, "scheduler_on":scheduler,
            "available_disk_bytes":available_disk_bytes,
            "repository_checked":repo.is_some(), "providers_missing":missing, "problems":problems, "warnings":warnings
        }))?;
        if problems.is_empty() {
            Ok(())
        } else {
            Err(CliError::Other("local readiness checks failed".into()))
        }
    }
}
