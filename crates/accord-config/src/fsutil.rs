//! File-system helpers: private directories (0700) and files (0600),
//! atomic writes.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Suffix of the temporary files of [`write_atomic`] (ignored by git).
pub const TMP_SUFFIX: &str = ".accord-tmp";

pub fn io_error(path: &Path, e: &io::Error) -> accord_core::Error {
    accord_core::Error::internal(format!("configuration repository: {}: {e}", path.display()))
}

/// Creates `dir` and its missing parents with mode 0700.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Sets mode 0700 (directories) or 0600 (files).
pub fn make_private(path: &Path, is_dir: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, is_dir);
    Ok(())
}

/// Writes `contents` to `path` atomically: a 0600 temporary file in the
/// same directory, flushed, then renamed over `path`. Parent directories are
/// created with mode 0700.
pub fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent directory"))?;
    create_private_dir(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}{TMP_SUFFIX}"));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        make_private(&tmp, false)?;
        f.write_all(contents)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Removes a file; a missing file is not an error.
pub fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes a directory tree; a missing one is not an error.
pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes `dir` if it is empty (ignoring every error).
pub fn remove_dir_if_empty(dir: &Path) {
    let _ = fs::remove_dir(dir);
}

/// Makes every file (0600) and directory (0700) of the work tree private,
/// except inside `.git`. Used after git itself wrote files (rollback).
pub fn privatise_tree(root: &Path) -> io::Result<()> {
    make_private(root, true)?;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for ent in fs::read_dir(&dir)? {
            let ent = ent?;
            if dir == root && ent.file_name() == ".git" {
                continue;
            }
            let ft = ent.file_type()?;
            let p = ent.path();
            if ft.is_dir() {
                make_private(&p, true)?;
                stack.push(p);
            } else if ft.is_file() {
                make_private(&p, false)?;
            }
        }
    }
    Ok(())
}
