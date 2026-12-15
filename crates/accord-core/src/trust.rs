//! Owner-issued repository grants, stored outside the configuration repository.
//! Discovery only reads filesystem metadata and Git's small pointer files.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use nix::fcntl::OFlag;
use nix::unistd::geteuid;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Result, storage};

/// Identifies the exact checkout that was granted access to Accord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization {
    /// Canonical working directory, suitable for subsequent Git calls.
    pub root: PathBuf,
    /// Stable across grants of the same filesystem objects.
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Directory {
    path: PathBuf,
    device: u64,
    inode: u64,
    // Filesystems with a creation timestamp also distinguish recycled inodes.
    created_ns: Option<u128>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Repository {
    root: Directory,
    git: Directory,
    common: Directory,
}

// Binding the record to the grant directory stops a copied grant from taking
// effect in another Accord home. The objective identifier covers only the
// repository, so restoring an objective and explicitly granting it works.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    store: Directory,
    repository: Repository,
}

fn invalid(path: &Path, reason: impl std::fmt::Display) -> Error {
    Error::invalid(format!("{}: {reason}", path.display()))
}

fn canonical(path: &Path) -> Result<PathBuf> {
    storage::check(path)?;
    path.canonicalize().map_err(|e| invalid(path, e))
}

impl Directory {
    fn inspect(path: &Path) -> Result<Self> {
        let path = canonical(path)?;
        let metadata = fs::metadata(&path).map_err(|e| invalid(&path, e))?;
        if !metadata.is_dir() {
            return Err(invalid(&path, "expected a directory"));
        }
        Ok(Self {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
            created_ns: metadata
                .created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos()),
        })
    }
}

// Presence of a marker, even a broken symlink, stops discovery. Never
// silently fall back from a malformed nested checkout to its trusted parent.
fn working_directory(path: &Path) -> Result<PathBuf> {
    let path = canonical(path)?;
    if !path.is_dir() {
        return Err(invalid(&path, "expected a working directory"));
    }
    Ok(path)
}

fn working_root(path: &Path) -> Result<PathBuf> {
    for dir in path.ancestors() {
        if dir.file_name().is_some_and(|name| name == ".git") {
            return Err(invalid(dir, "expected a working tree, found Git storage"));
        }
        let marker = dir.join(".git");
        match marker.symlink_metadata() {
            Ok(_) => return Ok(dir.to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(invalid(&marker, e)),
        }
        if dir.join("HEAD").is_file()
            && ((dir.join("objects").is_dir() && dir.join("refs").is_dir())
                || dir.join("commondir").is_file())
        {
            return Err(invalid(dir, "expected a working tree, found Git storage"));
        }
    }
    Err(invalid(path, "no Git working tree found"))
}

fn regular_file(path: &Path) -> Result<File> {
    storage::check(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW).bits())
        .open(path)
        .map_err(|e| invalid(path, e))?;
    if !file.metadata().map_err(|e| invalid(path, e))?.is_file() {
        return Err(invalid(path, "expected a regular file"));
    }
    Ok(file)
}

fn bounded_text(file: File, path: &Path, max: u64) -> Result<String> {
    let mut text = String::new();
    file.take(max + 1)
        .read_to_string(&mut text)
        .map_err(|e| invalid(path, e))?;
    if text.len() as u64 > max {
        return Err(invalid(path, "file too large"));
    }
    Ok(text)
}

fn pointer(path: &Path, prefix: &str) -> Result<PathBuf> {
    // Resolve a possible symlink for reading; a relative path *inside* the
    // pointer is relative to the original marker's directory, as in Git.
    let target = canonical(path)?;
    let text = bounded_text(regular_file(&target)?, path, 8192)?;
    let line = text.trim_end_matches(['\r', '\n']);
    let value = line
        .strip_prefix(prefix)
        .filter(|p| !p.is_empty() && !p.contains(['\r', '\n', '\0']))
        .ok_or_else(|| invalid(path, "invalid Git pointer file"))?;
    Ok(path
        .parent()
        .ok_or_else(|| invalid(path, "missing parent"))?
        .join(value))
}

impl Repository {
    fn inspect(root: &Path) -> Result<Self> {
        let root = Directory::inspect(root)?;
        let marker = root.path.join(".git");
        let target = canonical(&marker)?;
        let git = if target.is_dir() {
            Directory::inspect(&target)?
        } else {
            Directory::inspect(&pointer(&marker, "gitdir: ")?)?
        };
        let common_file = git.path.join("commondir");
        let common = match common_file.symlink_metadata() {
            Ok(_) => Directory::inspect(&pointer(&common_file, "")?)?,
            Err(e) if e.kind() == ErrorKind::NotFound => Directory::inspect(&git.path)?,
            Err(e) => return Err(invalid(&common_file, e)),
        };
        for dir in ["objects", "refs"] {
            Directory::inspect(&common.path.join(dir))?;
        }
        let head = git.path.join("HEAD");
        let target = fs::symlink_metadata(&head).map_err(|e| invalid(&head, e))?;
        let valid_head = if target.is_symlink() {
            let link = fs::read_link(&head).map_err(|e| invalid(&head, e))?;
            storage::check(&git.path.join(&link))?;
            link.starts_with("refs") && link.components().all(|c| matches!(c, Component::Normal(_)))
        } else {
            let text = bounded_text(regular_file(&head)?, &head, 8192)?;
            let value = text.trim_end_matches(['\r', '\n']);
            value
                .strip_prefix("ref: refs/")
                .is_some_and(|s| !s.is_empty() && !s.contains(['\0', '\n', '\r']))
                || (matches!(value.len(), 40 | 64) && value.bytes().all(|c| c.is_ascii_hexdigit()))
        };
        if !valid_head {
            return Err(invalid(&head, "invalid Git HEAD"));
        }
        Ok(Self { root, git, common })
    }

    fn bytes(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(|e| invalid(&self.root.path, e))
    }
}

fn private(path: &Path, meta: &Metadata, forbidden_mode: u32) -> Result<()> {
    if meta.uid() != geteuid().as_raw() || meta.mode() & forbidden_mode != 0 {
        return Err(Error::forbidden(format!(
            "unsafe ownership or permissions on {}. The local account must own its grant storage.",
            path.display()
        )));
    }
    Ok(())
}

fn grant_dir(home: &Path, create: bool) -> Result<PathBuf> {
    storage::check(home)?;
    if create {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home)
            .map_err(|e| invalid(home, e))?;
    }
    let home = canonical(home)?;
    let meta = fs::metadata(&home).map_err(|e| invalid(&home, e))?;
    if !meta.is_dir() {
        return Err(invalid(&home, "expected Accord data directory"));
    }
    private(&home, &meta, 0o022)?;
    let dir = home.join("trust");
    storage::check(&dir)?;
    if create {
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(invalid(&dir, e)),
        }
    }
    let meta = fs::symlink_metadata(&dir).map_err(|e| invalid(&dir, e))?;
    if !meta.is_dir() {
        return Err(invalid(&dir, "expected a private grant directory"));
    }
    private(&dir, &meta, 0o077)?;
    Ok(dir)
}

fn grant_path(dir: &Path, root: &Path) -> Result<PathBuf> {
    let hash = hex::encode(Sha256::digest(root.as_os_str().as_bytes()));
    let path = dir.join(format!("{hash}.json"));
    storage::check(&path)?;
    Ok(path)
}

/// Grant the local Accord installation access to the checkout containing `repo`.
/// Re-grant explicitly after moving or replacing the checkout or its Git storage.
pub fn grant(home: &Path, repo: &Path) -> Result<PathBuf> {
    let root = working_root(&working_directory(repo)?)?;
    let current = Repository::inspect(&root)?;
    let store = Directory::inspect(&grant_dir(home, true)?)?;
    let path = grant_path(&store.path, &root)?;
    let grant = Grant {
        store,
        repository: current,
    };
    let bytes = serde_json::to_vec(&grant).map_err(|e| invalid(&root, e))?;
    crate::config::write_file_atomic(&path, &bytes)?;
    Ok(root)
}

fn checked(home: &Path, root: &Path) -> Result<Repository> {
    let store = Directory::inspect(&grant_dir(home, false)?)?;
    let path = grant_path(&store.path, root)?;
    let file = regular_file(&path)?;
    let metadata = file.metadata().map_err(|e| invalid(&path, e))?;
    private(&path, &metadata, 0o077)?;
    let saved: Grant =
        serde_json::from_str(&bounded_text(file, &path, 65536)?).map_err(|e| invalid(&path, e))?;
    let current = Repository::inspect(root)?;
    if saved.store != store {
        return Err(invalid(&path, "this grant belongs to another Accord home"));
    }
    if saved.repository != current {
        return Err(invalid(root, "repository or Git storage identity changed"));
    }
    Ok(current)
}

fn trusted(home: &Path, repo: &Path) -> Result<Repository> {
    let root = working_root(&working_directory(repo)?)?;
    checked(home, &root).map_err(|e| Error::forbidden(format!(
        "Repository {} is not trusted: {}. Inspect the checkout, then run `accord trust grant PATH` locally.", repo.display(), e.message
    )))
}

/// Require a current owner grant before using a repository; return its canonical root.
pub fn require(home: &Path, repo: &Path) -> Result<PathBuf> {
    Ok(trusted(home, repo)?.root.path)
}

/// Require a current grant and return the identity that an objective pins.
pub fn authorization(home: &Path, repo: &Path) -> Result<Authorization> {
    let current = trusted(home, repo)?;
    let id = hex::encode(Sha256::digest(current.bytes()?));
    Ok(Authorization {
        root: current.root.path,
        id,
    })
}

/// Check a prospective checkout location beneath `home/worktrees`. Existing
/// components must be directories, including the target. An absent suffix is
/// allowed so preparation can check before creating a checkout.
pub fn check_worktree_location(home: &Path, path: &Path) -> Result<()> {
    storage::check(home)?;
    let home_path = std::path::absolute(home).map_err(|e| invalid(home, e))?;
    let canonical_home = canonical(home)?;
    let requested = std::path::absolute(path).map_err(|e| invalid(path, e))?;
    let suffix = requested
        .strip_prefix(home_path.join("worktrees"))
        .or_else(|_| requested.strip_prefix(canonical_home.join("worktrees")))
        .map_err(|_| {
            Error::forbidden(format!(
                "{} is outside Accord's worktrees directory",
                path.display()
            ))
        })?;
    if suffix.as_os_str().is_empty()
        || !suffix
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(invalid(
            path,
            "expected a path below Accord's worktrees directory",
        ));
    }
    let mut current = canonical_home;
    for part in std::iter::once(std::ffi::OsStr::new("worktrees")).chain(suffix.iter()) {
        current.push(part);
        storage::check(&current)?;
        match current.symlink_metadata() {
            Ok(m) if !m.is_dir() => {
                return Err(Error::forbidden(format!(
                    "{} must be a directory, without symlinks",
                    current.display()
                )));
            }
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(invalid(&current, e)),
            _ => {}
        }
    }
    Ok(())
}

/// Verify a managed worktree points to and is registered by the trusted repository.
pub fn require_worktree(home: &Path, repo: &Path, worktree: &Path) -> Result<PathBuf> {
    let owner = trusted(home, repo)?;
    check_worktree_location(home, worktree)?;
    check_registration(&owner, worktree)
}

/// Check both Git pointers before reusing or removing a linked checkout.
/// This verifies registration only. Callers still need the repository grant
/// and location checks in [`require_worktree`] to authorize managed work.
pub fn check_worktree_registration(repo: &Path, worktree: &Path) -> Result<PathBuf> {
    check_registration(&Repository::inspect(repo)?, worktree)
}

fn check_registration(owner: &Repository, worktree: &Path) -> Result<PathBuf> {
    let linked = Repository::inspect(worktree)?;
    let registrations = owner.common.path.join("worktrees");
    if linked.common != owner.common || linked.git.path.parent() != Some(registrations.as_path()) {
        return Err(Error::forbidden(format!(
            "{} is not a linked worktree of {}",
            worktree.display(),
            owner.root.path.display()
        )));
    }
    let backlink = pointer(&linked.git.path.join("gitdir"), "")?;
    let parent = backlink
        .parent()
        .ok_or_else(|| invalid(&backlink, "missing worktree directory"))?;
    if backlink.file_name().is_none_or(|name| name != ".git")
        || canonical(parent)? != linked.root.path
        || !fs::symlink_metadata(&backlink)
            .map_err(|e| invalid(&backlink, e))?
            .is_file()
    {
        return Err(Error::forbidden(format!(
            "Git registration does not point back to {}",
            worktree.display()
        )));
    }
    Ok(linked.root.path)
}

/// Remove the grant for a checkout. A stale grant can be removed by its old root path.
pub fn revoke(home: &Path, repo: &Path) -> Result<()> {
    storage::check(repo)?;
    let dir = grant_dir(home, false)?;
    let exact = match repo.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let path = std::path::absolute(repo).map_err(|e| invalid(repo, e))?;
            let name = path
                .file_name()
                .ok_or_else(|| invalid(repo, "missing root name"))?;
            canonical(
                path.parent()
                    .ok_or_else(|| invalid(repo, "missing parent"))?,
            )?
            .join(name)
        }
        Err(e) => return Err(invalid(repo, e)),
    };
    let mut path = grant_path(&dir, &exact)?;
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        && exact.is_dir()
    {
        path = grant_path(&dir, &working_root(&exact)?)?;
    }
    fs::remove_file(&path).map_err(|e| invalid(&path, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Code;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn git_directory(git: &Path) {
        fs::create_dir_all(git.join("refs")).unwrap();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    #[test]
    fn grants_bind_root_and_gitdir_but_allow_ordinary_workspace_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let root = dir.path().join("repo with spaces");
        git_directory(&root.join(".git"));
        let subdir = root.join("src");
        fs::create_dir(&subdir).unwrap();
        assert_eq!(require(&home, &subdir).unwrap_err().code, Code::Forbidden);
        assert!(!home.exists());
        assert_eq!(
            require(&home, &root.join("missing")).unwrap_err().code,
            Code::Invalid
        );
        let alias = dir.path().join("alias");
        symlink(&root, &alias).unwrap();
        grant(&home, &alias).unwrap();
        let auth = authorization(&home, &subdir).unwrap();
        assert_eq!(auth.root, root.canonicalize().unwrap());
        fs::write(root.join("new"), "new").unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/new\n").unwrap();
        assert_eq!(authorization(&home, &alias).unwrap(), auth);
        fs::rename(root.join(".git"), root.join("old-git")).unwrap();
        git_directory(&root.join(".git"));
        assert_eq!(require(&home, &root).unwrap_err().code, Code::Forbidden);
        grant(&home, &root).unwrap();
        assert_ne!(authorization(&home, &root).unwrap().id, auth.id);
        fs::rename(&root, dir.path().join("moved")).unwrap();
        git_directory(&root.join(".git"));
        assert!(require(&home, &root).is_err());
        revoke(&home, &root).unwrap();
        assert_eq!(fs::read_dir(home.join("trust")).unwrap().count(), 0);
    }

    #[test]
    fn nested_checkouts_and_broken_markers_stop_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let root = dir.path().join("parent");
        git_directory(&root.join(".git"));
        grant(&home, &root).unwrap();
        let nested = root.join("nested");
        git_directory(&nested.join(".git"));
        assert!(require(&home, &nested).is_err());
        fs::rename(nested.join(".git"), nested.join("old")).unwrap();
        symlink("missing", nested.join(".git")).unwrap();
        assert!(require(&home, &nested).is_err());
        assert!(grant(&home, &nested).is_err());
        let bare = root.join("bare");
        git_directory(&bare);
        assert!(require(&home, &bare).is_err());
    }

    #[test]
    fn linked_worktree_checks_its_registration_and_common_repository() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let root = dir.path().join("repo");
        let git = root.join(".git");
        git_directory(&git);
        grant(&home, &root).unwrap();
        let linked = home.join("worktrees/obj/task");
        check_worktree_location(&home, &linked).unwrap();
        fs::create_dir_all(&linked).unwrap();
        let registration = git.join("worktrees/task");
        fs::create_dir_all(&registration).unwrap();
        fs::write(registration.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
        fs::write(registration.join("commondir"), "../..\n").unwrap();
        fs::write(
            registration.join("gitdir"),
            linked.join(".git").as_os_str().as_bytes(),
        )
        .unwrap();
        fs::write(
            linked.join(".git"),
            "gitdir: ../../../../repo/.git/worktrees/task\n",
        )
        .unwrap();
        assert!(require(&home, &linked).is_err());
        assert_eq!(
            require_worktree(&home, &root, &linked).unwrap(),
            linked.canonicalize().unwrap()
        );
        grant(&home, &linked).unwrap();
        assert_eq!(
            require(&home, &linked).unwrap(),
            linked.canonicalize().unwrap()
        );
        let alias = home.join("worktrees/obj/alias");
        symlink(&linked, &alias).unwrap();
        assert!(require_worktree(&home, &root, &alias).is_err());
        let other = home.join("worktrees/obj/other");
        fs::create_dir(&other).unwrap();
        symlink(linked.join(".git"), other.join(".git")).unwrap();
        assert!(require_worktree(&home, &root, &other).is_err());
        let replacement = dir.path().join("other-common");
        git_directory(&replacement);
        fs::write(
            registration.join("commondir"),
            replacement.as_os_str().as_bytes(),
        )
        .unwrap();
        assert!(require(&home, &linked).is_err());
        assert!(require_worktree(&home, &root, &linked).is_err());
    }

    #[test]
    fn restoring_to_another_home_requires_a_fresh_local_grant() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        git_directory(&root.join(".git"));
        let old = dir.path().join("original");
        let new = dir.path().join("restored");
        let root = grant(&old, &root).unwrap();
        let original = authorization(&old, &root).unwrap();
        let old_record = grant_path(&old.join("trust"), &root).unwrap();
        let new_store = grant_dir(&new, true).unwrap();
        fs::copy(old_record, grant_path(&new_store, &root).unwrap()).unwrap();
        assert!(require(&new, &root).is_err());
        grant(&new, &root).unwrap();
        assert_eq!(authorization(&new, &root).unwrap(), original);
    }

    #[test]
    fn private_grants_reject_links_loose_permissions_and_invalid_records() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        git_directory(&root.join(".git"));
        let home = dir.path().join("home");
        grant(&home, &root).unwrap();
        let grants = home.join("trust");
        let path = grant_path(&grants, &root.canonicalize().unwrap()).unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(grants.metadata().unwrap().mode() & 0o777, 0o700);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(require(&home, &root).is_err());
        grant(&home, &root).unwrap();
        let saved = dir.path().join("record");
        fs::rename(&path, &saved).unwrap();
        symlink(&saved, &path).unwrap();
        assert!(require(&home, &root).is_err());
        grant(&home, &root).unwrap();
        fs::write(&path, "{}").unwrap();
        assert!(require(&home, &root).is_err());
        fs::rename(&grants, home.join("moved")).unwrap();
        symlink("moved", &grants).unwrap();
        assert!(grant(&home, &root).is_err());
        assert!(require(&home, &root).is_err());
    }
}
