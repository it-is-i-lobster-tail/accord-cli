//! First use of the default local service on macOS.
use super::{Cli, CliError, Result, config, launchd, user_home};
use launchd::DEFAULT_LABEL;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn default_data(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Accord")
}

fn disabled(home: &Path) -> PathBuf {
    default_data(home).join("autostart-disabled")
}

pub(super) fn set_disabled(home: &Path, label: &str, disable: bool) -> Result<()> {
    if label != DEFAULT_LABEL {
        return Ok(());
    }
    let path = disabled(home);
    if disable {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(default_data(home))?;
        config::write_file_atomic(&path, b"").map_err(|e| CliError::Other(e.message))?;
    } else if path.try_exists()? {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

// current_exe resolves Homebrew links into a versioned Cellar directory.
// Prefer opt only when it points at this exact sibling binary.
pub(super) fn stable_path(bin: PathBuf) -> PathBuf {
    if let Some(cellar) = bin.ancestors().nth(4).filter(|p| p.ends_with("Cellar"))
        && let Some(prefix) = cellar.parent()
    {
        let opt = prefix.join("opt/accord/libexec/accordd");
        if opt.canonicalize().as_ref().ok() == Some(&bin) {
            return opt;
        }
    }
    bin
}

pub(super) async fn ensure(cli: &Cli, data: &Path) -> Result<()> {
    let Some(home) = user_home() else {
        return Ok(());
    };
    if cli.url.is_some()
        || cli.token.is_some()
        || !home.is_absolute()
        || data != default_data(&home)
        || disabled(&home).try_exists()?
    {
        return Ok(());
    }
    let previous = match config::read_endpoint(data) {
        Ok(ep) => Some(ep.instance_key),
        Err(e) if e.code == accord_core::Code::NotFound => None,
        Err(e) => return Err(CliError::Other(e.message)),
    };
    // A foreground daemon may be running or still publishing its endpoint.
    let busy = match std::fs::File::open(config::lock_file(data)) {
        Ok(file) => match file.try_lock() {
            Ok(()) => false,
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if busy && previous.is_some() {
        return Ok(());
    }
    let plist = launchd::plist_path(&home, DEFAULT_LABEL);
    if !busy && !plist.try_exists()? {
        // Never persist a daemon picked up from an arbitrary PATH entry.
        let bin = stable_path(
            std::env::current_exe()?
                .canonicalize()?
                .with_file_name("accordd"),
        );
        if let Err(e) = launchd::mac::install(DEFAULT_LABEL, &bin, data, &home, false)
            && !plist.try_exists()?
        {
            return Err(CliError::NotRunning(format!(
                "could not install LaunchAgent: {e}"
            )));
        }
    }
    // Another CLI may have won the create-only install. Wait for the
    // daemon's atomic publication before dispatching any tool request.
    for _ in 0..100 {
        if let Ok(ep) = config::read_endpoint(data)
            && previous.as_ref() != Some(&ep.instance_key)
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(CliError::NotRunning(format!(
        "startup timed out, check `accord service status` and {}",
        launchd::log_dir(data).display()
    )))
}
