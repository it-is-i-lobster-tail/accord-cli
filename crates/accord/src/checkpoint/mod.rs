//! Owner-only, offline recovery. The online history backup stays available
//! while a daemon is running. A checkpoint requires exclusive ownership.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use accord_core::record::{Objective, ObjectiveState};
use accord_core::{AttemptState, JobState, SystemClock, config, storage, trust};
use accord_store::Store;
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{App, CliError};

mod files;
mod projects;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MANIFEST: &str = "checkpoint.json";
const SEAL: &str = ".checkpoint-complete";

/// Local checkpoint operations. No connection to a daemon is made.
#[derive(Debug, Subcommand)]
pub enum CheckpointCmd {
    /// Stop the daemon first. Include only owned task changes and Accord data.
    Create {
        /// New, private checkpoint directory.
        dir: PathBuf,
        /// Absolute path of an agent-created untracked file to include. Repeat as needed.
        #[arg(long)]
        include: Vec<PathBuf>,
    },
    /// Verify file hashes and list requirements without opening a project.
    Inspect { dir: PathBuf },
    /// Reconstruct a checkpoint in a fresh home. Explicitly approve each replacement project first.
    Restore {
        dir: PathBuf,
        /// Map a recorded repository to a separate, trusted checkout (OLD=NEW).
        #[arg(long, value_name = "OLD=NEW")]
        project: Vec<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    config_commit: String,
    projects: Vec<projects::Project>,
    files: BTreeMap<PathBuf, String>,
}

impl App {
    pub(crate) fn checkpoint(&mut self, cmd: CheckpointCmd) -> crate::Result<()> {
        let result = execute(&self.data_dir(), cmd)
            .map_err(|e| CliError::Other(format!("checkpoint: {e}")))?;
        self.out(&result)
    }
}

fn execute(home: &Path, cmd: CheckpointCmd) -> Result<Value> {
    match cmd {
        CheckpointCmd::Create { dir, include } => create(home, &dir, include),
        CheckpointCmd::Inspect { dir } => {
            let m = inspect(&dir)?;
            Ok(
                json!({"verified":true, "version":m.version, "config_commit":m.config_commit,"projects":m.projects,"files":m.files.len()}),
            )
        }
        CheckpointCmd::Restore { dir, project } => restore(home, &dir, &project),
    }
}

fn lock(home: &Path) -> Result<File> {
    storage::check_home(home)?;
    let path = config::lock_file(home);
    if path.try_exists()? && !path.symlink_metadata()?.is_file() {
        return Err("invalid home lock".into());
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    lock.try_lock()
        .map_err(|_| "stop accordd and all workers before taking or restoring a checkpoint")?;
    if home.join(config::RESTORE_MARKER).try_exists()? {
        return Err(
            "incomplete restore. Keep this directory for inspection and retry in a fresh home"
                .into(),
        );
    }
    Ok(lock)
}

fn staging_dir(parent: &Path) -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(".accord-export-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
}

fn create(home: &Path, dest: &Path, include: Vec<PathBuf>) -> Result<Value> {
    let home = home.canonicalize()?;
    let _lock = lock(&home)?;
    Store::check_compatibility(&home)?;
    storage::check(dest)?;
    if dest.try_exists()? || !config::db_file(&home).symlink_metadata()?.is_file() {
        return Err("expected an existing Accord database and a new checkpoint directory".into());
    }
    let dest = std::path::absolute(dest)?;
    let parent = dest
        .parent()
        .ok_or("missing checkpoint parent")?
        .canonicalize()?;
    if parent.starts_with(home.join("worktrees")) || parent.starts_with(home.join("config")) {
        return Err("choose a backup directory outside configuration and managed worktrees".into());
    }
    let staging = staging_dir(&parent)?;
    let root = staging.path();
    let store = Store::open(&home, Arc::new(SystemClock))?;
    let objectives = store.read(|tx| -> Result<_> {
        for state in [AttemptState::Running, AttemptState::Uncertain] {
            if !tx.list_attempts_by_state(state)?.is_empty() {
                return Err("resolve running or uncertain attempts before capturing work".into());
            }
        }
        Ok(tx.list_objectives()?)
    })?;
    let mut allowed = include
        .into_iter()
        .map(|p| {
            if !p.is_absolute() || !p.symlink_metadata()?.is_file() {
                return Err("each --include must be an absolute path to a regular file".into());
            }
            Ok(p.canonicalize()?)
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let mut projects = Vec::new();
    for obj in objectives {
        if !matches!(
            obj.state_as::<Objective>()?,
            ObjectiveState::Completed | ObjectiveState::Cancelled
        ) {
            projects.push(projects::capture(&store, &obj, root, &mut allowed)?);
        }
    }
    if !allowed.is_empty() {
        return Err("an --include path did not belong to a captured task".into());
    }
    let config_commit = files::save_config(&home, root)?;
    store.backup(root.join("state"))?;
    store.close()?;
    let m = Manifest {
        version: 1,
        config_commit,
        projects,
        files: files::hashes(root)?,
    };
    let bytes = serde_json::to_vec(&m)?;
    config::write_file_atomic(&root.join(MANIFEST), &bytes)?;
    let hash = hex::encode(Sha256::digest(&bytes));
    config::write_file_atomic(&root.join(SEAL), hash.as_bytes())?;
    File::open(root)?.sync_all()?;
    fs::rename(root, &dest)?;
    File::open(parent)?.sync_all()?;
    Ok(
        json!({"dir":dest,"version":m.version,"projects":m.projects.len(),"sha256":hash,
        "notice":"Private checkpoint. Keep original projects and provider credentials separately."}),
    )
}

fn inspect(dir: &Path) -> Result<Manifest> {
    storage::check(dir)?;
    let seal = files::small(&dir.join(SEAL), 64)?;
    let data = files::small(&dir.join(MANIFEST), 64 * 1024 * 1024)?;
    if hex::encode(Sha256::digest(&data)).as_bytes() != seal {
        return Err("checkpoint manifest checksum mismatch".into());
    }
    let m: Manifest = serde_json::from_slice(&data)?;
    if m.version != 1 || files::hashes(dir)? != m.files {
        return Err("unsupported, incomplete or corrupt checkpoint".into());
    }
    Ok(m)
}

fn restore(home: &Path, dir: &Path, mappings: &[String]) -> Result<Value> {
    let m = inspect(dir)?;
    let dir = dir.canonicalize()?;
    let map = projects::replacements(home, &m.projects, mappings)?;
    storage::check(home)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)?;
    let home = home.canonicalize()?;
    if home.starts_with(&dir) || dir.starts_with(&home) {
        return Err("restore into a separate private home".into());
    }
    let _lock = lock(&home)?;
    for entry in fs::read_dir(&home)? {
        let name = entry?.file_name();
        if name != "trust" && name != config::LOCK_FILE {
            return Err("restore requires a fresh home containing only local grants".into());
        }
    }
    // Linked worktrees contain absolute paths. Build them at their final
    // destination, holding the home lock and blocking startup until complete.
    let marker = home.join(config::RESTORE_MARKER);
    config::write_file_atomic(&marker, b"restore incomplete\n")?;
    files::restore_config(&dir, &home, &m.config_commit)?;
    files::restore_state(&dir, &home, &m.files)?;
    let store = Store::open(&home, Arc::new(SystemClock))?;
    for project in &m.projects {
        projects::restore(&store, &dir, project, &map[&project.repo])?;
    }
    store.close()?;
    fs::remove_file(marker)?;
    File::open(&home)?.sync_all()?;
    Ok(
        json!({"home":home,"restored":true,"paused":m.projects.len(),
        "notice":"Review settings, reconfigure provider arguments, environment and setup, then resume each objective explicitly."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_permissions_and_restore() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().canonicalize()?;
        let mode =
            |p: &Path| -> std::io::Result<u32> { Ok(p.metadata()?.permissions().mode() & 0o777) };
        assert_eq!(mode(staging_dir(&parent)?.path())?, 0o700);

        let home = parent.join("source");
        Store::open(&home, Arc::new(SystemClock))?.close()?;
        let repo = home.join("config");
        fs::create_dir(&repo)?;
        files::git(&repo, &["init", "-q"])?;
        files::git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )?;
        let archive = parent.join("archive");
        create(&home, &archive, vec![])?;
        assert_eq!(mode(&archive)?, 0o700);
        assert_eq!(mode(&archive.join("config.bundle"))?, 0o600);
        restore(&parent.join("restored"), &archive, &[])?;
        Ok(())
    }
}
