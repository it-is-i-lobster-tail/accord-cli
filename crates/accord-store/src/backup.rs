//! Backups: a consistent copy of the database and artifacts, and pruning
//! of old backups.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use time::{OffsetDateTime, UtcOffset};

use crate::{
    ARTIFACTS_DIR, DB_FILE, Result, Store, StoreError, create_dir_private, open_conn, private_file,
};

const COMPLETE: &str = ".accord-complete";
const MANAGED: &str = ".accord-managed";
const MANAGED_MARKER: &str = "accord-retention-v1\n";
const MARKER: &str = "accord-backup-v1\n";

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
    /// Publish a consistent database snapshot and just the blobs indexed
    /// by that snapshot. Uncommitted uploads and unrelated files stay out.
    /// A concurrent removal of a required blob fails the entire backup.
    pub fn backup(&self, dest_dir: impl AsRef<Path>) -> Result<BackupInfo> {
        self.publish_backup(dest_dir.as_ref(), false)
    }

    /// Publish an automatically named snapshot eligible for retention.
    pub fn backup_managed(&self, dest_dir: impl AsRef<Path>) -> Result<BackupInfo> {
        self.publish_backup(dest_dir.as_ref(), true)
    }

    fn publish_backup(&self, dest_dir: &Path, managed: bool) -> Result<BackupInfo> {
        let parent = dest_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        create_dir_private(parent).map_err(backup_err(parent.display()))?;
        let temp = parent.join(format!(".partial-{}", accord_core::ids::new_uuid()));
        let result = self.stage_backup(&temp, managed).and_then(|info| {
            fs::rename(&temp, dest_dir).map_err(backup_err(dest_dir.display()))?;
            File::open(parent)
                .and_then(|d| d.sync_all())
                .map_err(backup_err(parent.display()))?;
            Ok(info)
        });
        if result.is_err() {
            let _ = fs::remove_dir_all(&temp);
        }
        result
    }

    fn stage_backup(&self, dest_dir: &Path, managed: bool) -> Result<BackupInfo> {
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
        File::open(&dest)
            .and_then(|f| f.sync_all())
            .map_err(backup_err(dest.display()))?;
        let db_bytes = fs::metadata(&dest)
            .map_err(backup_err(dest.display()))?
            .len();
        let dst_arts = dest_dir.join(ARTIFACTS_DIR);
        create_dir_private(&dst_arts).map_err(backup_err(dst_arts.display()))?;
        let artifacts = indexed_artifacts(&dest, |sha, size| {
            let src = self
                .artifacts()
                .path(sha)
                .ok_or_else(|| StoreError::Corrupt("invalid artifact index".into()))?;
            let shard = dst_arts.join(&sha[..2]);
            create_dir_private(&shard).map_err(backup_err("artifacts"))?;
            let dst = shard.join(sha);
            copy_file(&src, &dst).map_err(backup_err("copy indexed artifact"))?;
            verify_blob(&dst, sha, size)?;
            File::open(shard)
                .and_then(|f| f.sync_all())
                .map_err(backup_err("sync shard"))
        })?;
        if managed {
            let marker = dest_dir.join(MANAGED);
            fs::write(&marker, MANAGED_MARKER)
                .and_then(|()| File::open(&marker)?.sync_all())
                .map_err(backup_err("retention marker"))?;
        }
        let marker = dest_dir.join(COMPLETE);
        fs::write(&marker, MARKER).map_err(backup_err("completion marker"))?;
        for path in [&marker, &dst_arts, dest_dir] {
            File::open(path)
                .and_then(|f| f.sync_all())
                .map_err(backup_err(path.display()))?;
        }
        Ok(BackupInfo {
            db_bytes,
            artifacts,
        })
    }
}

// Read the index from the frozen copy. Walking the live artifact directory
// can accidentally include an interrupted upload or data from a later job.
fn indexed_artifacts(
    database: &Path,
    mut visit: impl FnMut(&str, u64) -> Result<()>,
) -> Result<usize> {
    let db = rusqlite::Connection::open_with_flags(
        database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let check: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(StoreError::Corrupt(check));
    }
    let mut stmt = db.prepare("SELECT sha256, size FROM artifacts")?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let sha: String = row.get(0)?;
        let size = u64::try_from(row.get::<_, i64>(1)?)
            .map_err(|_| StoreError::Corrupt(format!("negative artifact size for {sha}")))?;
        visit(&sha, size)?;
        count += 1;
    }
    Ok(count)
}

fn verify_blob(path: &Path, sha: &str, size: u64) -> Result<()> {
    let mut file = File::open(path).map_err(backup_err("verify artifact"))?;
    let mut h = Sha256::new();
    let bytes = io::copy(&mut file, &mut h).map_err(backup_err("hash artifact"))?;
    if bytes != size || hex::encode(h.finalize()) != sha {
        return Err(StoreError::Corrupt(format!("corrupt artifact {sha}")));
    }
    Ok(())
}

fn copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    if !src.symlink_metadata()?.is_file()
        || !src
            .parent()
            .is_some_and(|dir| dir.symlink_metadata().is_ok_and(|m| m.is_dir()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular artifact in a private shard",
        ));
    }
    let mut input = File::open(src)?;
    let mut o = fs::OpenOptions::new();
    o.write(true).create_new(true);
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
/// a timestamp name, retention and completion markers and `accord.sqlite3`, ordered by name; see [`backup_dir_name`]) and
/// removes the rest. Other entries are left alone. Returns the removed
/// paths. A missing `parent` is not an error.
pub fn prune_backups(parent: impl AsRef<Path>, keep: usize) -> Result<Vec<PathBuf>> {
    prune_backups_preserving(parent, keep, None)
}

/// Prune timestamped snapshots, giving the just-published directory name
/// priority over later timestamps after a wall-clock rollback.
pub fn prune_backups_preserving(
    parent: impl AsRef<Path>,
    keep: usize,
    published: Option<&std::ffi::OsStr>,
) -> Result<Vec<PathBuf>> {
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
        let name = e.file_name();
        let timestamp = time::macros::format_description!(
            "[year][month][day]T[hour][minute][second].[subsecond digits:3]Z"
        );
        if name.to_str().is_some_and(|s| {
            time::PrimitiveDateTime::parse(s, timestamp)
                .is_ok_and(|t| backup_dir_name(t.assume_utc()) == s)
        }) && e.path().join(DB_FILE).is_file()
            && fs::read_to_string(e.path().join(MANAGED)).as_deref().ok() == Some(MANAGED_MARKER)
            && fs::read_to_string(e.path().join(COMPLETE)).as_deref().ok() == Some(MARKER)
        {
            names.push(name);
        }
    }
    names.sort_by(|a, b| {
        (Some(a.as_os_str()) == published, a).cmp(&(Some(b.as_os_str()) == published, b))
    });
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
