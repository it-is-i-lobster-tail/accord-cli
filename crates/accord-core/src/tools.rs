//! Inspect executable files without spawning tools or reading credentials.
use crate::storage;
use std::path::Path;

/// Check an absolute path or search absolute entries in this process's PATH.
pub fn available(name: &str) -> bool {
    executable(name).is_some()
}

/// Resolve the exact executable checked, ignoring relative PATH entries.
pub fn executable(name: &str) -> Option<std::path::PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return storage::require_executable(path)
            .ok()
            .map(|_| path.to_owned());
    }
    if path.components().count() != 1 {
        return None;
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| storage::require_executable(candidate).is_ok())
}

/// Only known command names and presence flags leave the process.
pub fn local_tools() -> std::collections::BTreeMap<&'static str, bool> {
    ["claude", "codex", "hermes"]
        .map(|name| (name, available(name)))
        .into()
}
