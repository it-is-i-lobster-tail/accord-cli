//! The content-addressed artifact store: blobs on disk named by their
//! sha256, written atomically, and pruned by age when nothing references
//! them.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use accord_core::record::ArtifactRef;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::{ReadTx, Result, Store, StoreError, create_dir_private};

/// A content-addressed file store: each blob lives at
/// `<dir>/<sha[0:2]>/<sha256>`. Writes are atomic (temp file + fsync +
/// rename) and idempotent. Safe for concurrent use.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    dir: PathBuf,
}

/// Whether `s` is a lowercase hex sha256.
pub(crate) fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(is_lower_hex)
}

fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

const TMP_PREFIX: &str = ".tmp-";

/// A temp file that is removed when dropped unless committed.
struct TempFile {
    path: PathBuf,
    file: Option<File>,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl ArtifactStore {
    /// Creates `dir` if needed and returns a store rooted there.
    pub fn new(dir: impl Into<PathBuf>) -> Result<ArtifactStore> {
        let dir = dir.into();
        create_dir_private(&dir).map_err(|e| StoreError::io("create artifacts dir", e))?;
        Ok(ArtifactStore { dir })
    }

    /// The store's root directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file path for `sha` (it may not exist), or `None` for a string
    /// that is not a lowercase hex sha256 (the path-traversal guard).
    pub fn path(&self, sha: &str) -> Option<PathBuf> {
        valid_sha(sha).then(|| self.dir.join(&sha[..2]).join(sha))
    }

    fn checked_path(&self, sha: &str) -> Result<PathBuf> {
        let p = self
            .path(sha)
            .ok_or_else(|| StoreError::Invalid(format!("invalid artifact sha256 {sha:?}")))?;
        if self.dir.is_symlink() || self.dir.join(&sha[..2]).is_symlink() || p.is_symlink() {
            return Err(StoreError::Invalid("indirect artifact path".into()));
        }
        if let Ok(meta) = p.symlink_metadata()
            && !meta.is_file()
        {
            return Err(StoreError::Invalid("expected regular artifact file".into()));
        }
        Ok(p)
    }

    /// Stores `content` and returns its ref. Storing identical content again
    /// is a no-op apart from refreshing the file's mtime (so a re-put blob
    /// is not pruned as old). The ref's `name` / `media_type` are the
    /// caller's; the file is named only by its hash.
    pub fn put(&self, name: &str, media_type: &str, content: &[u8]) -> Result<ArtifactRef> {
        let sha = hex::encode(Sha256::digest(content));
        let r = ArtifactRef {
            sha256: sha.clone(),
            name: name.to_owned(),
            media_type: media_type.to_owned(),
            size: i64::try_from(content.len()).unwrap_or(i64::MAX),
        };
        if self.touch(&sha) {
            return Ok(r);
        }
        let mut tmp = self.temp_file()?;
        if let Some(f) = tmp.file.as_mut() {
            f.write_all(content)
                .map_err(|e| StoreError::io("write artifact", e))?;
        }
        self.commit(tmp, &sha)?;
        Ok(r)
    }

    /// Streams the file at `path` into the store (for large logs) and
    /// returns its ref. An empty `name` defaults to the file's base name.
    pub fn put_file(
        &self,
        path: impl AsRef<Path>,
        name: &str,
        media_type: &str,
    ) -> Result<ArtifactRef> {
        let path = path.as_ref();
        let name = if name.is_empty() {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            name.to_owned()
        };
        let mut src =
            File::open(path).map_err(|e| StoreError::io(format!("open {}", path.display()), e))?;
        let mut tmp = self.temp_file()?;
        let mut h = Sha256::new();
        let mut n: u64 = 0;
        let mut buf = vec![0u8; 64 * 1024];
        if let Some(f) = tmp.file.as_mut() {
            loop {
                let k = match src.read(&mut buf) {
                    Ok(0) => break,
                    Ok(k) => k,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(StoreError::io("copy artifact", e)),
                };
                h.update(&buf[..k]);
                f.write_all(&buf[..k])
                    .map_err(|e| StoreError::io("copy artifact", e))?;
                n += k as u64;
            }
        }
        let sha = hex::encode(h.finalize());
        let r = ArtifactRef {
            sha256: sha.clone(),
            name,
            media_type: media_type.to_owned(),
            size: i64::try_from(n).unwrap_or(i64::MAX),
        };
        if self.touch(&sha) {
            return Ok(r); // tmp removed on drop
        }
        self.commit(tmp, &sha)?;
        Ok(r)
    }

    fn temp_file(&self) -> Result<TempFile> {
        loop {
            let path = self
                .dir
                .join(format!("{TMP_PREFIX}{}", accord_core::ids::random_hex(8)));
            let mut o = fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            match o.open(&path) {
                Ok(f) => {
                    return Ok(TempFile {
                        path,
                        file: Some(f),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(StoreError::io("create temp artifact", e)),
            }
        }
    }

    /// Refreshes the mtime of an existing blob; reports whether it exists.
    fn touch(&self, sha: &str) -> bool {
        let Ok(p) = self.checked_path(sha) else {
            return false;
        };
        if !p.is_file() {
            return false;
        }
        let Ok(mut f) = File::open(&p) else {
            return false;
        };
        let mut hash = Sha256::new();
        io::copy(&mut f, &mut hash).is_ok()
            && hex::encode(hash.finalize()) == sha
            && f.set_modified(SystemTime::now()).is_ok()
    }

    fn commit(&self, mut tmp: TempFile, sha: &str) -> Result<()> {
        let dest = self.checked_path(sha)?;
        if let Some(f) = tmp.file.as_ref() {
            f.sync_all()
                .map_err(|e| StoreError::io("fsync artifact", e))?;
        }
        let dir = self.dir.join(&sha[..2]);
        create_dir_private(&dir).map_err(|e| StoreError::io("create artifact dir", e))?;
        fs::rename(&tmp.path, dest).map_err(|e| StoreError::io("rename artifact", e))?;
        // Renamed: nothing left to clean up.
        drop(tmp.file.take());
        sync_dir(&dir);
        Ok(())
    }

    /// The bytes of `sha`, or [`StoreError::NotFound`].
    pub fn get(&self, sha: &str) -> Result<Vec<u8>> {
        let p = self.checked_path(sha)?;
        let data = fs::read(&p).map_err(|e| not_found_or_io(e, sha))?;
        if hex::encode(Sha256::digest(&data)) != sha {
            return Err(StoreError::Invalid("artifact checksum mismatch".into()));
        }
        Ok(data)
    }

    /// Opens the blob `sha` for streaming reads ([`StoreError::NotFound`] if
    /// missing).
    pub fn open(&self, sha: &str) -> Result<File> {
        let p = self.checked_path(sha)?;
        File::open(&p).map_err(|e| not_found_or_io(e, sha))
    }

    /// Whether blob `sha` exists.
    pub fn has(&self, sha: &str) -> bool {
        self.path(sha).is_some_and(|p| p.is_file())
    }

    /// Calls `f(sha, path, mtime)` for every blob in the store.
    pub(crate) fn walk(
        &self,
        mut f: impl FnMut(&str, &Path, SystemTime) -> Result<()>,
    ) -> Result<()> {
        let shards = fs::read_dir(&self.dir).map_err(|e| StoreError::io("read artifacts", e))?;
        for sh in shards {
            let sh = sh.map_err(|e| StoreError::io("read artifacts", e))?;
            let shard = sh.file_name().to_string_lossy().into_owned();
            if shard.len() != 2 || !sh.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let dir = sh.path();
            let ents = fs::read_dir(&dir).map_err(|e| StoreError::io("read artifacts", e))?;
            for e in ents {
                let e = e.map_err(|e| StoreError::io("read artifacts", e))?;
                let name = e.file_name().to_string_lossy().into_owned();
                if !valid_sha(&name) || name[..2] != shard {
                    continue;
                }
                let md = match e.metadata() {
                    Ok(m) => m,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(StoreError::io("stat artifact", err)),
                };
                if md.is_dir() {
                    continue;
                }
                let mtime = md
                    .modified()
                    .map_err(|err| StoreError::io("stat artifact", err))?;
                f(&name, &e.path(), mtime)?;
            }
        }
        Ok(())
    }

    /// Deletes blobs whose mtime is before `older_than` and for which
    /// `referenced(sha)` is false, plus stale temp files older than
    /// `older_than`. Returns the deleted shas.
    pub fn prune(
        &self,
        older_than: OffsetDateTime,
        referenced: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>> {
        let (removed, res) = self.prune_partial(older_than, referenced);
        res.map(|()| removed)
    }

    /// [`ArtifactStore::prune`] that also reports what it removed before a
    /// failure.
    fn prune_partial(
        &self,
        older_than: OffsetDateTime,
        referenced: impl Fn(&str) -> bool,
    ) -> (Vec<String>, Result<()>) {
        let cutoff = SystemTime::from(older_than);
        let mut removed = Vec::new();
        let res = self.walk(|sha, path, mtime| {
            if mtime >= cutoff || referenced(sha) {
                return Ok(());
            }
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::io("remove artifact", e)),
            }
            removed.push(sha.to_owned());
            Ok(())
        });
        if res.is_err() {
            return (removed, res);
        }
        if let Ok(ents) = fs::read_dir(&self.dir) {
            for e in ents.flatten() {
                if !e.file_name().to_string_lossy().starts_with(TMP_PREFIX) {
                    continue;
                }
                if let Ok(md) = e.metadata()
                    && md.modified().is_ok_and(|m| m < cutoff)
                {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        (removed, Ok(()))
    }
}

fn not_found_or_io(e: io::Error, sha: &str) -> StoreError {
    if e.kind() == io::ErrorKind::NotFound {
        StoreError::NotFound(format!("artifact {sha}"))
    } else {
        StoreError::io(format!("read artifact {sha}"), e)
    }
}

pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Every maximal leftmost run of 64 lowercase hex characters in `s`, like
/// Go's `regexp.MustCompile("[0-9a-f]{64}").FindAllString(s, -1)`.
fn scan_shas(s: &str, out: &mut HashSet<String>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !is_lower_hex(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && is_lower_hex(b[i]) {
            i += 1;
        }
        let mut j = start;
        while i - j >= 64 {
            out.insert(s[j..j + 64].to_owned());
            j += 64;
        }
    }
}

impl ReadTx<'_> {
    /// The set of sha256 strings that appear anywhere in current records'
    /// data, revision data, or attempts' logs. It errs on the side of
    /// retention: any 64-hex token counts as a reference.
    pub fn referenced_artifacts(&self) -> Result<HashSet<String>> {
        let mut refs = HashSet::new();
        for q in [
            "SELECT data FROM records",
            "SELECT data FROM revisions",
            "SELECT log FROM attempts WHERE log IS NOT NULL",
        ] {
            let mut stmt = self.conn.prepare_cached(q)?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let s: String = r.get(0)?;
                scan_shas(&s, &mut refs);
            }
        }
        Ok(refs)
    }
}

const REPOSITORY_IDS: &str = "IN (SELECT substr(key, length('engine.repository.') + 1) FROM meta
    WHERE key GLOB 'engine.repository.*' AND value = ?1)";

impl ReadTx<'_> {
    /// Only typed references grant access. A digest quoted in a prompt,
    /// arbitrary record data or prose must never confer permission.
    pub fn artifact_in_objective(&self, objective_id: &str, sha256: &str) -> Result<bool> {
        Ok(self
            .artifact_in_scope("= ?1", objective_id, sha256, false)?
            .is_some())
    }

    /// Check immutable references across objectives pinned to a repository.
    pub fn artifact_in_repository(&self, repository: &str, sha256: &str) -> Result<bool> {
        Ok(self
            .artifact_in_scope(REPOSITORY_IDS, repository, sha256, false)?
            .is_some())
    }

    /// Return only unambiguous display metadata from this objective's references.
    pub fn objective_artifact(
        &self,
        objective_id: &str,
        sha256: &str,
    ) -> Result<Option<ArtifactRef>> {
        self.artifact_in_scope("= ?1", objective_id, sha256, true)
    }

    /// The corresponding references across a viewer's repository grant.
    pub fn repository_artifact(
        &self,
        repository: &str,
        sha256: &str,
    ) -> Result<Option<ArtifactRef>> {
        self.artifact_in_scope(REPOSITORY_IDS, repository, sha256, true)
    }

    fn artifact_in_scope(
        &self,
        predicate: &str,
        scope: &str,
        sha256: &str,
        metadata: bool,
    ) -> Result<Option<ArtifactRef>> {
        if !valid_sha(sha256) {
            return Ok(None);
        }
        // Restrict each source before comparing references. No global
        // filename or media type from the deduplicated index is consulted.
        let mut found: Option<ArtifactRef> = None;
        for q in [
            format!("SELECT json_extract(v.data, '$.build_log') FROM revisions v JOIN records r ON r.id = v.record_id
              WHERE r.objective_id {predicate} AND r.kind = 'candidate' AND json_extract(v.data, '$.build_log.sha256') = ?2"),
            format!("SELECT item.value FROM revisions v JOIN records r ON r.id = v.record_id,
              json_each(v.data, '$.artifacts') AS item WHERE r.objective_id {predicate} AND r.kind = 'evidence'
              AND json_extract(item.value, '$.sha256') = ?2"),
            format!("SELECT a.log FROM attempts a JOIN jobs j ON j.id = a.job_id
              WHERE j.objective_id {predicate} AND json_extract(a.log, '$.sha256') = ?2"),
        ] {
            let mut stmt = self.conn.prepare_cached(&q)?;
            let mut rows = stmt.query(rusqlite::params![scope, sha256])?;
            while let Some(row) = rows.next()? {
                if !metadata {
                    return Ok(Some(ArtifactRef::default()));
                }
                let reference: ArtifactRef = serde_json::from_str(&row.get::<_, String>(0)?)
                    .map_err(|e| StoreError::Invalid(format!("invalid artifact reference: {e}")))?;
                if let Some(meta) = &mut found {
                    meta.retain_common_metadata(&reference);
                    if meta.name.is_empty() && meta.media_type.is_empty() {
                        return Ok(found);
                    }
                } else {
                    found = Some(reference);
                }
            }
        }
        Ok(found)
    }
}

impl Store {
    /// Stores `content` in the artifact store and indexes it, in its own
    /// write transaction. Code already inside a write should call
    /// `tx.artifacts().put` followed by [`crate::WriteTx::put_artifact_meta`]
    /// instead.
    pub fn put_artifact(
        &self,
        name: &str,
        media_type: &str,
        content: &[u8],
    ) -> Result<ArtifactRef> {
        let r = self.artifacts().put(name, media_type, content)?;
        self.write(|tx| tx.put_artifact_meta(&r))?;
        Ok(r)
    }

    /// Deletes artifacts older than `older_than` (by file mtime) that are
    /// not referenced by any record, revision or attempt log (see
    /// [`ReadTx::referenced_artifacts`]), and removes them from the index.
    /// Returns the number of blobs deleted. `older_than` should leave a
    /// generous margin so blobs written for an in-flight transaction are
    /// never considered.
    ///
    /// Runs inside one write transaction, so no write can add a reference
    /// to a blob between the reference scan and its deletion.
    pub fn prune_artifacts(&self, older_than: OffsetDateTime) -> Result<usize> {
        let arts = self.artifacts();
        self.write(|tx| {
            let refs = tx.referenced_artifacts()?;
            let (removed, res) = arts.prune_partial(older_than, |sha| refs.contains(sha));
            // Unindex what was deleted even if the walk failed later.
            for sha in &removed {
                tx.delete_artifact_meta(sha)?;
            }
            Ok::<_, StoreError>(res.map(|()| removed.len()))
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_matches_go_regexp() {
        let a = "a".repeat(64);
        let mut out = HashSet::new();
        scan_shas(&format!("x{a}y"), &mut out);
        assert_eq!(out.len(), 1);
        out.clear();
        // 70 hex chars: one match (the first 64), like Go's leftmost match.
        scan_shas(&format!("{}{}", a, "b".repeat(6)), &mut out);
        assert_eq!(out, HashSet::from([a.clone()]));
        out.clear();
        scan_shas(&"A".repeat(64), &mut out);
        assert!(out.is_empty());
    }
}
