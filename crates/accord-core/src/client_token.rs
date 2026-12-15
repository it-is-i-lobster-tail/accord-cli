//! Owner-issued, individually revocable bearer credentials for the local MCP endpoint.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::{fcntl::OFlag, unistd::geteuid};

use crate::{Error, Result, config, ids, storage};

const PREFIX: &str = "accord_client_";

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn check_name(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(Error::invalid(
            "client name must be 1–64 lowercase ASCII letters, digits, hyphens or underscores and start with a letter or digit",
        ))
    }
}

fn valid_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn invalid(path: &Path, problem: impl std::fmt::Display) -> Error {
    Error::invalid(format!("{}: {problem}", path.display()))
}

fn directory(path: &Path, create: bool, home: bool) -> Result<Option<Metadata>> {
    storage::check(path)?;
    if create {
        match DirBuilder::new().recursive(home).mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(invalid(path, e)),
        }
    }
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(invalid(path, e)),
    };
    let forbidden = if home { 0o022 } else { 0o077 };
    if !meta.is_dir() || meta.uid() != geteuid().as_raw() || meta.mode() & forbidden != 0 {
        return Err(Error::forbidden(format!(
            "unsafe client credential directory {}",
            path.display()
        )));
    }
    Ok(Some(meta))
}

struct Store {
    dir: PathBuf,
    home: Metadata,
}

impl Store {
    fn open(home: &Path, create: bool) -> Result<Option<Self>> {
        if home.as_os_str().is_empty() {
            return Err(Error::invalid("missing Accord home"));
        }
        // Strip trailing separators so the final component is inspected without following a link.
        let home: PathBuf = home.components().collect();
        let Some(meta) = directory(&home, create, true)? else {
            return Ok(None);
        };
        let dir = home.join("client-tokens");
        Ok(directory(&dir, create, false)?.map(|_| Self { dir, home: meta }))
    }

    // A copied verifier cannot authorize the same credential in a different Accord home.
    fn bound(&self, bearer: &str) -> String {
        format!(
            "accord-client-v1\n{}:{}\n{bearer}",
            self.home.dev(),
            self.home.ino()
        )
    }

    fn file(&self, name: &str) -> Result<Option<File>> {
        let path = self.dir.join(name);
        storage::check(&path)?;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(invalid(&path, e)),
        };
        let meta = file.metadata().map_err(|e| invalid(&path, e))?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != geteuid().as_raw()
            || meta.mode() & 0o777 != 0o600
        {
            return Err(Error::forbidden(format!(
                "unsafe client credential file {}",
                path.display()
            )));
        }
        Ok(Some(file))
    }

    fn verifier(&self, name: &str) -> Result<Option<String>> {
        let Some(file) = self.file(name)? else {
            return Ok(None);
        };
        let mut digest = String::new();
        file.take(65)
            .read_to_string(&mut digest)
            .map_err(|e| invalid(&self.dir.join(name), e))?;
        if !valid_hex(&digest) {
            return Err(invalid(&self.dir.join(name), "malformed client verifier"));
        }
        Ok(Some(digest))
    }
}

/// Create or rotate a named client credential. Only the returned value contains the bearer secret.
pub fn issue(home: &Path, name: &str) -> Result<String> {
    check_name(name)?;
    let store = Store::open(home, true)?
        .ok_or_else(|| Error::invalid("missing client credential directory"))?;
    store.file(name)?;
    let bearer = format!("{PREFIX}{name}.{}", ids::new_token());
    config::write_file_atomic(
        &store.dir.join(name),
        ids::token_hash(&store.bound(&bearer)).as_bytes(),
    )?;
    Ok(bearer)
}

/// Revoke a credential. Returns false when the name has no credential.
pub fn revoke(home: &Path, name: &str) -> Result<bool> {
    check_name(name)?;
    let Some(store) = Store::open(home, false)? else {
        return Ok(false);
    };
    if store.file(name)?.is_none() {
        return Ok(false);
    }
    let path = store.dir.join(name);
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(invalid(&path, e)),
    }
}

/// List names with valid private credential files, in lexical order.
pub fn list(home: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    if let Some(store) = Store::open(home, false)? {
        for entry in fs::read_dir(&store.dir).map_err(|e| invalid(&store.dir, e))? {
            let name = entry.map_err(|e| invalid(&store.dir, e))?.file_name();
            if let Some(name) = name.to_str()
                && valid_name(name)
                && store.verifier(name)?.is_some()
            {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    Ok(names)
}

/// Check the current private verifier on each request. Unknown, revoked or malformed credentials fail closed.
pub fn accepts(home: &Path, bearer: &str) -> bool {
    verified_name(home, bearer).is_some()
}

/// Returns the public credential name only after verifying its secret.
pub fn verified_name<'a>(home: &Path, bearer: &'a str) -> Option<&'a str> {
    let (name, secret) = bearer.strip_prefix(PREFIX)?.split_once('.')?;
    if !valid_name(name) || !valid_hex(secret) {
        return None;
    }
    let store = Store::open(home, false).ok()??;
    matches!(store.verifier(name), Ok(Some(hash)) if ids::token_matches(&store.bound(bearer), &hash)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn rotating_and_revoking_affect_only_the_named_client() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        assert!(list(&home).unwrap().is_empty());
        assert!(!revoke(&home, "absent").unwrap());
        assert!(!home.exists());
        let first = issue(&home, "ide").unwrap();
        let other = issue(&home, "editor-2").unwrap();
        let stored = fs::read_to_string(home.join("client-tokens/ide")).unwrap();
        assert!(valid_hex(&stored));
        assert!(!accepts(&home, &stored));
        assert!(accepts(&home, &first));
        let rotated = issue(&home, "ide").unwrap();
        assert!(!accepts(&home, &first));
        assert!(accepts(&home, &rotated));
        assert_eq!(list(&home).unwrap(), ["editor-2", "ide"]);
        assert!(revoke(&home, "ide").unwrap());
        assert!(!revoke(&home, "ide").unwrap());
        assert!(!accepts(&home, &rotated));
        assert!(accepts(&home, &other));
    }

    #[test]
    fn malformed_or_copied_credentials_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("one");
        for name in [
            "",
            ".",
            "..",
            "-name",
            "a/b",
            "../token",
            "A",
            "é",
            &"x".repeat(65),
        ] {
            assert!(issue(&home, name).is_err());
            assert!(revoke(&home, name).is_err());
        }
        assert!(!home.exists());
        let tok = issue(&home, "alpha").unwrap();
        assert!(!accepts(
            &home,
            &format!("{PREFIX}alpha.{}", "0".repeat(64))
        ));
        let other = temp.path().join("two");
        let _ = issue(&other, "alpha").unwrap();
        let path = home.join("client-tokens/alpha");
        fs::copy(&path, other.join("client-tokens/alpha")).unwrap();
        assert!(!accepts(&other, &tok));
        for bad in [
            "",
            "unknown",
            "accord_client_alpha.",
            "accord_client_../alpha.0",
            &format!("{tok}\n"),
        ] {
            assert!(!accepts(&home, bad));
        }
        fs::write(&path, "x".repeat(1000)).unwrap();
        assert!(!accepts(&home, &tok));
        assert!(list(&home).is_err());
        let repaired = issue(&home, "alpha").unwrap();
        assert!(accepts(&home, &repaired));
    }

    #[test]
    fn unsafe_modes_ownership_and_links_refuse_authentication_and_changes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let token = issue(&home, "agent").unwrap();
        let dir = home.join("client-tokens");
        let file = dir.join("agent");
        let refused = || {
            assert!(!accepts(&home, &token));
            assert!(revoke(&home, "agent").is_err());
            assert!(issue(&home, "agent").is_err());
        };
        for (p, bad, good) in [
            (&home, 0o777, 0o700),
            (&dir, 0o755, 0o700),
            (&file, 0o644, 0o600),
        ] {
            fs::set_permissions(p, fs::Permissions::from_mode(bad)).unwrap();
            refused();
            fs::set_permissions(p, fs::Permissions::from_mode(good)).unwrap();
        }
        if geteuid().is_root() {
            nix::unistd::chown(&file, Some(nix::unistd::Uid::from_raw(65534)), None).unwrap();
            refused();
            nix::unistd::chown(&file, Some(geteuid()), None).unwrap();
        } else {
            // A directory owned by another user is rejected even with safe write permissions.
            assert!(directory(Path::new("/"), false, true).is_err());
        }
        let backup = temp.path().join("original");
        fs::hard_link(&file, &backup).unwrap();
        refused();
        fs::remove_file(&file).unwrap();
        symlink(&backup, &file).unwrap();
        refused();
        assert!(backup.is_file());
        fs::remove_file(&file).unwrap();
        fs::rename(&backup, &file).unwrap();
        fs::rename(&dir, &backup).unwrap();
        symlink(&backup, &dir).unwrap();
        refused();
        let alias = temp.path().join("alias");
        symlink(&home, &alias).unwrap();
        assert!(list(&alias).is_err());
        assert!(list(&alias.join("")).is_err());
    }
}
