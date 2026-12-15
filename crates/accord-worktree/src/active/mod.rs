//! Recover a quiesced, Accord-owned checkout into a fresh linked worktree.
//! The caller pins the exact branch, its authorized histories and the untracked
//! paths it may export. Unchanged base content is supplied by the restore target.

use crate::{Error, Result};
use accord_core::{storage, trust};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

mod git;
mod restore;

pub use restore::restore;

/// Source pins for one task or integration checkout. Supply the same pins
/// independently during restore. All revisions are full commit IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Accord branch name without the refs/heads prefix.
    pub branch: String,
    /// Exact current HEAD of that branch.
    pub tip: String,
    /// External commit boundaries. The first is the checkout's starting commit.
    pub bases: Vec<String>,
    /// Pinned prerequisite commits belonging to this task or integration.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Exact pending MERGE_HEADs; empty when no merge is in progress.
    #[serde(default)]
    pub merge_tips: Vec<String>,
    /// Owner-approved nonignored untracked paths, relative to the linked checkout.
    #[serde(default)]
    pub untracked: Vec<PathBuf>,
}

const MAX_FILE: u64 = 128 * 1024 * 1024;
const MAX_MANIFEST: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    mode: u32,
    id: String,
    stage: u8,
}
type Index = BTreeMap<String, Vec<Stage>>;
type Work = BTreeMap<String, Option<Stage>>;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    common: PathBuf,
    dev: u64,
    ino: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    spec: Spec,
    origin: Origin,
    index: Index,
    work: Work,
    merge_message: Option<String>,
    merge_mode: Option<String>,
    objects: BTreeMap<String, String>,
}

fn invalid(s: impl Into<String>) -> Error {
    Error::Invalid(s.into())
}
fn io(e: std::io::Error) -> Error {
    crate::io_err("active work")(e)
}
fn gate(e: accord_core::Error) -> Error {
    invalid(e.to_string())
}

fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path).map_err(io)
}
fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(io)?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(io)
}
fn read_regular(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let m = path.symlink_metadata().map_err(io)?;
    if !m.is_file() || m.len() > limit {
        return Err(invalid(format!(
            "unsupported file or size at {}",
            path.display()
        )));
    }
    let f = File::open(path).map_err(io)?;
    let disk = f.metadata().map_err(io)?;
    if disk.dev() != m.dev() || disk.ino() != m.ino() {
        return Err(invalid("file changed while opening"));
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 != m.len() {
        return Err(invalid("file changed while reading"));
    }
    Ok(bytes)
}
fn check_spec(dir: &Path, spec: &Spec) -> Result<()> {
    if spec.bases.is_empty()
        || !spec.branch.starts_with("accord/")
        || spec.branch.split('/').count() < 3
    {
        return Err(invalid(
            "expected an Accord task or integration branch and pinned external base",
        ));
    }
    git::run(
        dir,
        &["check-ref-format", &format!("refs/heads/{}", spec.branch)],
        None,
    )?;
    for id in spec
        .bases
        .iter()
        .chain(&spec.dependencies)
        .chain(&spec.merge_tips)
        .chain([&spec.tip])
    {
        git::oid(id)?;
    }
    for p in &spec.untracked {
        git::path(git::strpath(p)?)?;
    }
    Ok(())
}

fn resolve_git_path(dir: &Path, flag: &str) -> Result<PathBuf> {
    let p = PathBuf::from(git::string(
        dir,
        &["rev-parse", "--path-format=absolute", flag],
    )?);
    storage::check(&p).map_err(gate)?;
    p.canonicalize().map_err(io)
}

fn origin(dir: &Path) -> Result<Origin> {
    let common = resolve_git_path(dir, "--git-common-dir")?;
    let m = common.metadata().map_err(io)?;
    Ok(Origin {
        common,
        dev: m.dev(),
        ino: m.ino(),
    })
}

fn check_checkout(dir: &Path) -> Result<()> {
    if resolve_git_path(dir, "--show-toplevel")? != dir {
        return Err(invalid(
            "Git working root differs from the authorized directory",
        ));
    }
    let common = resolve_git_path(dir, "--git-common-dir")?;
    for f in ["shallow", "info/grafts"] {
        if common.join(f).try_exists().map_err(io)? {
            return Err(invalid(format!("unsupported Git metadata: {f}")));
        }
    }
    Ok(())
}

fn optional_text(path: &Path) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
        Ok(_) => Ok(Some(
            git::utf8(&read_regular(path, MAX_MANIFEST)?)?.to_owned(),
        )),
    }
}

fn merge_state(dir: &Path, spec: &Spec) -> Result<(Option<String>, Option<String>)> {
    let private = resolve_git_path(dir, "--absolute-git-dir")?;
    for name in [
        "index.lock",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "MERGE_AUTOSTASH",
    ] {
        if private.join(name).try_exists().map_err(io)? {
            return Err(invalid(format!("unsupported active Git operation: {name}")));
        }
    }
    let parents = optional_text(&private.join("MERGE_HEAD"))?.unwrap_or_default();
    if !parents
        .lines()
        .eq(spec.merge_tips.iter().map(String::as_str))
    {
        return Err(invalid("MERGE_HEAD differs from pinned merge tips"));
    }
    if spec.merge_tips.is_empty() {
        return Ok((None, None));
    }
    let msg = optional_text(&private.join("MERGE_MSG"))?
        .ok_or_else(|| invalid("missing merge message"))?;
    let mode = optional_text(&private.join("MERGE_MODE"))?;
    if mode
        .as_deref()
        .is_some_and(|m| !matches!(m.trim_end_matches('\n'), "" | "no-ff"))
    {
        return Err(invalid("unsupported merge mode"));
    }
    Ok((Some(msg), mode))
}

fn untracked(dir: &Path, spec: &Spec) -> Result<BTreeSet<String>> {
    let listed = git::run(
        dir,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        None,
    )?;
    let found: BTreeSet<String> = git::utf8(&listed)?
        .split_terminator('\0')
        .map(|name| git::path(name).map(str::to_owned))
        .collect::<Result<_>>()?;
    let permitted: BTreeSet<_> = spec
        .untracked
        .iter()
        .map(|p| git::strpath(p).map(str::to_owned))
        .collect::<Result<_>>()?;
    if found != permitted {
        let missing: Vec<_> = found.difference(&permitted).collect();
        let extra: Vec<_> = permitted.difference(&found).collect();
        return Err(invalid(format!(
            "untracked selection differs: explicit approval needed for {missing:?}; not an eligible untracked file: {extra:?}"
        )));
    }
    Ok(found)
}

fn check_attrs(dir: &Path, names: &BTreeSet<String>) -> Result<()> {
    let input: Vec<u8> = names.iter().flat_map(|n| n.bytes().chain([0])).collect();
    let attrs = git::run(
        dir,
        &[
            "check-attr",
            "-z",
            "--stdin",
            "filter",
            "working-tree-encoding",
            "ident",
            "eol",
            "text",
            "crlf",
        ],
        Some(&input),
    )?;
    let fields: Vec<_> = git::utf8(&attrs)?.split_terminator('\0').collect();
    for attr in fields.chunks_exact(3) {
        if !matches!(attr[2], "unspecified" | "unset") {
            return Err(invalid(format!(
                "unsupported checkout conversion {} on {:?}",
                attr[1], attr[0]
            )));
        }
    }
    Ok(())
}

// A file-to-directory or directory-to-file change deletes the original path.
// A symlink in either position must never be traversed.
fn checkout_file(dir: &Path, name: &str) -> Result<Option<(Vec<u8>, u32)>> {
    let mut p = dir.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        p.push(part);
        let m = match p.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(e)),
        };
        if m.file_type().is_symlink() {
            return Err(invalid(format!("symlink in active checkout: {name:?}")));
        }
        if m.is_dir() {
            continue;
        }
        if !m.is_file() {
            return Err(invalid(format!("unsupported checkout entry: {name:?}")));
        }
        if parts.peek().is_some() {
            return Ok(None);
        }
        let bytes = read_regular(&p, MAX_FILE)?;
        let mode = if m.mode() & 0o111 != 0 {
            0o100755
        } else {
            0o100644
        };
        return Ok(Some((bytes, mode)));
    }
    Ok(None)
}

fn capture_into(dir: &Path, spec: &Spec, dest: &Path) -> Result<()> {
    check_checkout(dir)?;
    check_spec(dir, spec)?;
    let branch = format!("refs/heads/{}", spec.branch);
    if git::string(dir, &["symbolic-ref", "HEAD"])? != branch
        || git::string(dir, &["rev-parse", "HEAD"])? != spec.tip
    {
        return Err(invalid("checkout branch or HEAD differs from its pin"));
    }
    let owned = git::check_history(dir, spec)?;
    let (merge_message, merge_mode) = merge_state(dir, spec)?;
    let head = git::tree(dir, &spec.tip)?;
    let index = git::index(dir)?;
    let others = untracked(dir, spec)?;
    let names: BTreeSet<_> = head
        .keys()
        .chain(index.keys())
        .chain(&others)
        .cloned()
        .collect();
    check_attrs(dir, &names)?;
    let mut manifest = Manifest {
        version: 1,
        spec: spec.clone(),
        origin: origin(dir)?,
        index: Index::new(),
        work: Work::new(),
        merge_message,
        merge_mode,
        objects: BTreeMap::new(),
    };
    let objdir = dest.join("objects");
    private_dir(&objdir)?;
    let known: BTreeSet<_> = head.values().flatten().map(|s| s.id.as_str()).collect();
    let mut stored = owned;
    for name in names {
        let original = head.get(&name);
        let staged = index.get(&name);
        if staged != original {
            let stages = staged.cloned().unwrap_or_default();
            stored.extend(
                stages
                    .iter()
                    .filter(|s| !known.contains(s.id.as_str()))
                    .map(|s| s.id.clone()),
            );
            manifest.index.insert(name.clone(), stages);
        }
        let data = if staged.is_some() || others.contains(&name) {
            checkout_file(dir, &name)?
        } else {
            None
        };
        let current = if let Some((bytes, mode)) = data {
            let hash = git::run(
                dir,
                &["hash-object", "--no-filters", "--stdin"],
                Some(&bytes),
            )?;
            let id = git::utf8(&hash)?.trim_end().to_string();
            git::oid(&id)?;
            if !known.contains(id.as_str()) && !manifest.objects.contains_key(&id) {
                private_write(&objdir.join(&id), &bytes)?;
                manifest.objects.insert(id.clone(), "blob".into());
            }
            Some(Stage { mode, id, stage: 0 })
        } else {
            None
        };
        if original.and_then(|v| v.first()) != current.as_ref() {
            manifest.work.insert(name, current);
        }
    }
    for id in stored {
        if manifest.objects.contains_key(&id) {
            continue;
        }
        let kind = git::string(dir, &["cat-file", "-t", &id])?;
        if !matches!(kind.as_str(), "blob" | "commit" | "tree") {
            return Err(invalid("unexpected owned Git object type"));
        }
        private_write(&objdir.join(&id), &git::object(dir, &kind, &id)?)?;
        manifest.objects.insert(id, kind);
    }
    if git::string(dir, &["rev-parse", "HEAD"])? != spec.tip
        || git::string(dir, &["symbolic-ref", "HEAD"])? != branch
        || index != git::index(dir)?
        || others != untracked(dir, spec)?
        || merge_state(dir, spec)? != (manifest.merge_message.clone(), manifest.merge_mode.clone())
    {
        return Err(invalid("checkout changed during capture"));
    }
    let bytes = serde_json::to_vec(&manifest).map_err(|e| invalid(e.to_string()))?;
    if bytes.len() as u64 > MAX_MANIFEST {
        return Err(invalid("active work manifest is too large"));
    }
    private_write(&dest.join("manifest.json"), &bytes)
}

/// Capture into a new private directory. The owner must quiesce source
/// writers for the duration. Source files, refs and index are read-only.
pub fn capture(home: &Path, repo: &Path, worktree: &Path, spec: &Spec, dest: &Path) -> Result<()> {
    let root = trust::require(home, repo).map_err(gate)?;
    let dir = trust::require_worktree(home, &root, worktree).map_err(gate)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(io)?;
    storage::check(&parent).map_err(gate)?;
    if parent.starts_with(&root)
        || parent.starts_with(&dir)
        || parent.starts_with(origin(&dir)?.common)
    {
        return Err(invalid(
            "capture destination lies inside source Git storage or checkout",
        ));
    }
    private_dir(dest)?;
    let result = capture_into(&dir, spec, dest);
    if result.is_err() {
        let _ = fs::remove_dir_all(dest);
    }
    result
}
