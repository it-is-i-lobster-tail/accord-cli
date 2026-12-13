//! Backups: a consistent copy of the database and artifacts, and pruning
//! of old backups.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use time::{OffsetDateTime, UtcOffset};

use crate::{
    ARTIFACTS_DIR, DB_FILE, Result, Store, StoreError, create_dir_private, open_conn, private_file,
};

/// What [`Store::backup`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupInfo {
    /// Size of the backed-up database file in bytes.
    pub db_bytes: u64,
    /// Number of artifact blobs copied.
    pub artifacts: usize,
}

/// A sortable directory name for a backup taken at `t`, e.g.
/// `"20261213T101500.000Z"`. [`prune_backups`] relies on names sorting in
/// time order.
pub fn backup_dir_name(t: OffsetDateTime) -> String {
    let u = t.to_offset(UtcOffset::UTC);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}.{:03}Z",
        u.year(),
        u8::from(u.month()),
        u.day(),
        u.hour(),
        u.minute(),
        u.second(),
        u.millisecond()
    )
}

fn backup_err(e: impl std::fmt::Display) -> impl FnOnce(io::Error) -> StoreError {
    let ctx = format!("backup: {e}");
    move |err| StoreError::io(ctx, err)
}

impl Store {
    /// Writes a consistent copy of the data dir into `dest_dir`, which must
    /// not exist or be empty: `<dest_dir>/accord.sqlite3` (via `VACUUM
    /// INTO`, a transactionally consistent snapshot) and
    /// `<dest_dir>/artifacts/` (every blob present after the snapshot was
    /// taken, so every artifact the snapshot references is included, since
    /// blobs are written before the transaction that references them
    /// commits). [`Store::open`] on `dest_dir` opens the backup.
    pub fn backup(&self, dest_dir: impl AsRef<Path>) -> Result<BackupInfo> {
        let dest_dir = dest_dir.as_ref();
        create_dir_private(dest_dir).map_err(backup_err(dest_dir.display()))?;
        let mut ents = fs::read_dir(dest_dir).map_err(backup_err(dest_dir.display()))?;
        if ents.next().is_some() {
            return Err(StoreError::Invalid(format!(
                "backup: destination {} is not empty",
                dest_dir.display()
            )));
        }
        let dest =
            std::path::absolute(dest_dir.join(DB_FILE)).map_err(backup_err(dest_dir.display()))?;
        // A dedicated connection: VACUUM INTO cannot run inside a
        // transaction and writes a new file.
        // VACUUM INTO accepts an empty target; creating it first makes the
        // copy 0600 like the original.
        private_file(&dest).map_err(backup_err(dest.display()))?;
        {
            let conn = open_conn(self.path(), false)?;
            conn.execute("VACUUM INTO ?1", [dest.to_string_lossy().as_ref()])?;
        }
        if let Ok(f) = File::open(&dest) {
            let _ = f.sync_all();
        }
        let db_bytes = fs::metadata(&dest)
            .map_err(backup_err(dest.display()))?
            .len();
        let dst_arts = dest_dir.join(ARTIFACTS_DIR);
        create_dir_private(&dst_arts).map_err(backup_err(dst_arts.display()))?;
        let mut artifacts = 0;
        self.artifacts().walk(|sha, path, _| {
            let d = dst_arts.join(&sha[..2]);
            create_dir_private(&d).map_err(backup_err("artifacts"))?;
            match copy_file(path, &d.join(sha)) {
                Ok(()) => artifacts += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {} // pruned concurrently
                Err(e) => return Err(StoreError::io("backup: artifacts", e)),
            }
            Ok(())
        })?;
        Ok(BackupInfo {
            db_bytes,
            artifacts,
        })
    }
}

fn copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    let mut input = File::open(src)?;
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut out = o.open(dst)?;
    io::copy(&mut input, &mut out)?;
    out.sync_all()
}

/// Keeps the `keep` newest backups in `parent` (subdirectories that contain
/// an `accord.sqlite3`, ordered by name; see [`backup_dir_name`]) and
/// removes the rest. Other entries are left alone. Returns the removed
/// paths. A missing `parent` is not an error.
pub fn prune_backups(parent: impl AsRef<Path>, keep: usize) -> Result<Vec<PathBuf>> {
    let parent = parent.as_ref();
    let ents = match fs::read_dir(parent) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(StoreError::io("prune backups", e)),
    };
    let mut names = Vec::new();
    for e in ents {
        let e = e.map_err(|e| StoreError::io("prune backups", e))?;
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if e.path().join(DB_FILE).exists() {
            names.push(e.file_name());
        }
    }
    names.sort();
    if names.len() <= keep {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    for n in &names[..names.len() - keep] {
        let p = parent.join(n);
        fs::remove_dir_all(&p).map_err(|e| StoreError::io("prune backups", e))?;
        removed.push(p);
    }
    Ok(removed)
}
