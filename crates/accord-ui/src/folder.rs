//! Ask the desktop user for one folder. The editor cannot enumerate paths
//! or supply arguments to the native dialog.
use crate::BackendError;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, sync::Mutex, time::timeout};

static DIALOG: Mutex<()> = Mutex::const_new(());

pub fn available() -> bool {
    cfg!(target_os = "macos")
        || (cfg!(target_os = "linux")
            && Path::new("/usr/bin/zenity").is_file()
            && (std::env::var_os("DISPLAY").is_some()
                || std::env::var_os("WAYLAND_DISPLAY").is_some()))
}

fn unavailable() -> BackendError {
    BackendError::Internal(
        "Could not open the folder picker. Enter the absolute path manually.".into(),
    )
}

fn selection(bytes: &[u8]) -> Result<Option<&str>, BackendError> {
    let output = std::str::from_utf8(bytes).map_err(|_| unavailable())?;
    let path = output.strip_suffix('\n').unwrap_or(output);
    if path.is_empty() {
        return Ok(None);
    }
    if !Path::new(path).is_absolute() || path.contains(['\r', '\n', '\0']) {
        return Err(BackendError::BadRequest(
            "Choose a folder with a single-line absolute path.".into(),
        ));
    }
    Ok(Some(if path == "/" {
        path
    } else {
        path.trim_end_matches('/')
    }))
}

pub async fn choose() -> Result<Option<String>, BackendError> {
    if !available() {
        return Err(unavailable());
    }
    let _guard = DIALOG
        .try_lock()
        .map_err(|_| BackendError::Conflict("A folder picker is already open.".into()))?;
    let mut cmd = if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/osascript");
        command.arg("-e").arg(r#"try
    activate
    return POSIX path of (choose folder with prompt "Choose a repository folder for Accord" default location (path to home folder))
on error number -128
    return ""
end try"#);
        command
    } else {
        let mut command = Command::new("/usr/bin/zenity");
        command.args([
            "--file-selection",
            "--directory",
            "--title=Choose a repository folder for Accord",
        ]);
        command
    };
    let output = timeout(
        Duration::from_secs(180),
        cmd.stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| BackendError::BadRequest("Folder selection timed out. Try again.".into()))?
    .map_err(|_| unavailable())?;
    if cfg!(target_os = "linux") && output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(unavailable());
    }
    Ok(selection(&output.stdout)?.map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_folder_names_and_cancellation() {
        assert_eq!(selection(b"\n").unwrap(), None);
        assert_eq!(selection(b"/\n").unwrap(), Some("/"));
        assert_eq!(
            selection("/Users/me/My repo #1/日本語/\n".as_bytes()).unwrap(),
            Some("/Users/me/My repo #1/日本語")
        );
        assert_eq!(selection(b"/tmp/a \n").unwrap(), Some("/tmp/a "));
        assert!(selection(b"relative\n").is_err());
        assert!(selection(b"/a\n/b\n").is_err());
        assert!(selection(b"/bad\xff").is_err());
    }
}
