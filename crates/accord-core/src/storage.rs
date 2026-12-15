//! Storage policy is independent of repository authorization.
//! Inspect the mounted filesystem so aliases, bind mounts and changes to
//! the WSL automount root are handled just like a path under /mnt/c.

use std::path::Path;

/// Validate shared home paths before starting a daemon or opening an
/// offline checkpoint. A child can be on a separate mount from its parent.
pub fn check_home(home: &Path) -> crate::Result<()> {
    use crate::config;
    check(home)?;
    for name in [
        "logs",
        "worktrees",
        "backups",
        "config",
        "artifacts",
        "trust",
        config::DB_FILE,
        config::CONFIG_FILE,
        config::UI_PORT_FILE,
        config::USER_TOKEN_FILE,
        config::LOCK_FILE,
        config::ENDPOINT_FILE,
        config::RESTORE_MARKER,
    ] {
        let path = home.join(name);
        check(&path)?;
        if path.is_symlink() {
            return Err(crate::Error::invalid(format!(
                "{} must not be a symlink",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Check an existing path or the parent where Accord will create it.
/// On WSL, require a supported local Linux filesystem for managed state
/// and repositories. This check never invokes Git or writes to the target.
pub fn check(path: &Path) -> crate::Result<()> {
    #[cfg(target_os = "linux")]
    if linux::is_wsl()? {
        return linux::check_mount(path);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
    Ok(())
}

/// Check that the invoking user can execute this regular file, following
/// package manager links to the same target that launching it would use.
#[cfg(unix)]
pub fn require_executable(path: &Path) -> std::io::Result<()> {
    use nix::unistd::{AccessFlags, access};
    if !path.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "expected an executable file",
        ));
    }
    access(path, AccessFlags::X_OK).map_err(std::io::Error::from)
}

/// Bytes available to the current user on the filesystem containing this
/// path, or its nearest existing ancestor. This diagnostic never creates a
/// home and returns no paths or operating-system details.
#[cfg(unix)]
pub fn available_bytes(path: &Path) -> Option<u64> {
    let existing = existing_parent(path).ok()?;
    let stat = nix::sys::statvfs::statvfs(&existing).ok()?;
    let bytes = u128::from(stat.blocks_available()) * u128::from(stat.fragment_size());
    u64::try_from(bytes).ok()
}

#[cfg(unix)]
fn existing_parent(path: &Path) -> std::io::Result<std::path::PathBuf> {
    let mut parent = std::path::absolute(path)?;
    loop {
        match parent.symlink_metadata() {
            // Canonicalize separately so a dangling symlink cannot be
            // mistaken for a not-yet-created child on a safe parent.
            Ok(_) => return parent.canonicalize(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && parent.file_name().is_some() => {
                parent.pop();
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Path, existing_parent};
    use crate::{Error, Result};
    use nix::sys::statfs::{BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, FsType, XFS_SUPER_MAGIC, statfs};

    pub(super) fn is_wsl() -> Result<bool> {
        let kernel = nix::sys::utsname::uname()
            .map_err(|e| Error::internal(format!("identify Linux kernel: {e}")))?;
        Ok(wsl_release(&kernel.release().to_string_lossy())
            || std::env::var_os("WSL_INTEROP").is_some()
            || std::env::var_os("WSL_DISTRO_NAME").is_some())
    }

    fn wsl_release(release: &str) -> bool {
        let name = release.to_ascii_lowercase();
        name.contains("microsoft") || name.contains("wsl")
    }

    fn supported(fs: FsType) -> bool {
        matches!(fs, EXT4_SUPER_MAGIC | BTRFS_SUPER_MAGIC | XFS_SUPER_MAGIC)
    }

    pub(super) fn check_mount(path: &Path) -> Result<()> {
        let parent = existing_parent(path)
            .map_err(|e| Error::invalid(format!("resolve WSL path {}: {e}", path.display())))?;
        let fs = statfs(&parent)
            .map_err(|e| Error::invalid(format!("inspect WSL mount {}: {e}", parent.display())))?;
        if !supported(fs.filesystem_type()) {
            return Err(Error::forbidden(format!(
                "{} is outside supported WSL Linux storage. Use a directory on the distribution's Linux filesystem, such as your Linux home.",
                path.display()
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;

        #[test]
        fn recognize_wsl_and_reject_foreign_or_unknown_mounts() {
            assert!(wsl_release("6.6.87.2-microsoft-standard-WSL2"));
            assert!(wsl_release("5.15-Microsoft"));
            assert!(!wsl_release("6.8.0-51-generic"));
            assert!(supported(EXT4_SUPER_MAGIC));
            assert!(!supported(FsType(0x01021997))); // 9P
            assert!(!supported(FsType(0x5346544e))); // NTFS
            assert!(!supported(FsType(0)));
        }

        #[test]
        fn resolve_links_before_testing_the_mount_for_a_new_home() {
            let temp = tempfile::tempdir().unwrap();
            let target = temp.path().join("source with spaces");
            std::fs::create_dir(&target).unwrap();
            let alias = temp.path().join("alias");
            symlink(&target, &alias).unwrap();
            assert_eq!(
                existing_parent(&alias.join("new/home")).unwrap(),
                target.canonicalize().unwrap()
            );
            assert!(!target.join("new").exists());
            symlink("absent", temp.path().join("broken")).unwrap();
            assert!(existing_parent(&temp.path().join("broken/new")).is_err());
        }
    }
}

#[cfg(all(test, unix))]
mod executable_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn executable_links_and_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("daemon");
        let link = temp.path().join("adjacent-daemon");
        std::fs::write(&bin, "test binary").unwrap();
        symlink(&bin, &link).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(require_executable(&bin).is_ok());
        assert!(require_executable(&link).is_ok());
        assert!(require_executable(temp.path()).is_err());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(require_executable(&link).is_err());
        std::fs::remove_file(&bin).unwrap();
        assert!(require_executable(&link).is_err());
    }
}
