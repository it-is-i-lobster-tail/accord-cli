//! Accord's per-user systemd unit. Rendering does not contact a manager.
use std::path::Path;

fn name(label: &str) -> Result<String, String> {
    if label.len() > 247
        || !label
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("invalid systemd service label".into());
    }
    Ok(format!("{label}.service"))
}

fn argument(path: &Path) -> Result<String, String> {
    let value = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or("service paths must be absolute UTF-8 paths")?;
    if value.chars().any(char::is_control) {
        return Err("service paths cannot contain control characters".into());
    }
    Ok(value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%"))
}

/// Render a user service using systemd's argument and specifier quoting.
/// systemd rejects quote characters in the executable token itself. Passing
/// the absolute binary path to env supports such paths without using a shell.
pub fn unit(label: &str, binary: &Path, data: &Path) -> Result<String, String> {
    let unit = name(label)?;
    let bin = argument(binary)?;
    let data = argument(data)?;
    Ok(format!(
        "# Managed by accord service v1: {unit}\n[Unit]\nDescription=Accord daemon\n\n[Service]\nType=exec\nExecStart=:/usr/bin/env \"{bin}\"\nEnvironment=\"ACCORD_HOME={data}\"\nUMask=0077\nRestart=on-failure\nRestartSec=5s\n\n[Install]\nWantedBy=default.target\n"
    ))
}

#[cfg(any(target_os = "linux", test))]
mod manager {
    use super::{name, unit};
    use std::fs::{self, File};
    use std::io::{ErrorKind, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::{Path, PathBuf};

    type Run<'a> = dyn FnMut(&[&str]) -> Result<String, String> + 'a;
    const HINT: &str = "Run accordd in the foreground when a systemd user manager is unavailable.";

    #[cfg(target_os = "linux")]
    fn control(args: &[&str]) -> Result<String, String> {
        let out = std::process::Command::new("systemctl")
            .args(["--user", "--no-pager", "--no-ask-password"])
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("systemctl --user: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success()
            || (args.first() == Some(&"show") && stdout.lines().any(|l| l == "LoadState=not-found"))
        {
            Ok(stdout)
        } else {
            Err(format!(
                "systemctl --user {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    fn probe(run: &mut Run<'_>) -> Result<(), String> {
        run(&["show", "--property=Version", "--value"])
            .map(|_| ())
            .map_err(|e| format!("User service manager unavailable: {e}. {HINT}"))
    }

    fn inspect(run: &mut Run<'_>, unit: &str) -> Result<String, String> {
        run(&[
            "show",
            "--property=LoadState,ActiveState,UnitFileState,FragmentPath,DropInPaths",
            "--",
            unit,
        ])
    }

    fn property<'a>(status: &'a str, name: &str) -> Option<&'a str> {
        status
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
    }

    // Check each directory before descending. Created directories are scoped
    // to the user's unit search path and can be removed if installation fails.
    fn directory(
        path: &Path,
        uid: u32,
        create: bool,
        created: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() && m.uid() == uid && m.mode() & 0o022 == 0 => Ok(()),
            Ok(_) => Err(format!("unsafe user service directory {}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound && create => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(path)
                    .map_err(|e| e.to_string())?;
                created.push(path.to_owned());
                Ok(())
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn owned(path: &Path, unit: &str, uid: u32) -> Result<Option<String>, String> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
            Ok(m) if !m.is_file() || m.uid() != uid || m.mode() & 0o077 != 0 || m.nlink() != 1 => {
                return Err(format!("unsafe user service file {}", path.display()));
            }
            _ => {}
        }
        let bytes = fs::read_to_string(path).map_err(|e| e.to_string())?;
        if bytes.lines().next() != Some(&format!("# Managed by accord service v1: {unit}")) {
            return Err(format!("refusing to modify unmanaged {}", path.display()));
        }
        Ok(Some(bytes))
    }

    fn write(path: &Path, text: &str, create: bool) -> Result<(), String> {
        let mut tmp =
            tempfile::NamedTempFile::new_in(path.parent().ok_or("unit path has no directory")?)
                .map_err(|e| e.to_string())?;
        tmp.write_all(text.as_bytes())
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        if create {
            tmp.persist_noclobber(path)
        } else {
            tmp.persist(path)
        }
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn validate_origin(status: &str, path: &Path, installed: bool) -> Result<(), String> {
        let load = property(status, "LoadState").ok_or("systemctl omitted the unit load state")?;
        let fragment = property(status, "FragmentPath").unwrap_or("");
        if (load != "not-found" && (!installed || Some(fragment) != path.to_str()))
            || !property(status, "DropInPaths").unwrap_or("").is_empty()
        {
            return Err(format!(
                "refusing to modify a service managed elsewhere: {}",
                path.display()
            ));
        }
        Ok(())
    }

    fn change(
        config: &Path,
        uid: u32,
        label: &str,
        new: Option<&str>,
        run: &mut Run<'_>,
    ) -> Result<PathBuf, String> {
        let unit = name(label)?;
        probe(run)?;
        let user = config.join("systemd/user");
        let path = user.join(&unit);
        let mut created = Vec::new();
        let result = (|| {
            for dir in [config, &config.join("systemd"), &user] {
                directory(dir, uid, new.is_some(), &mut created)?;
            }
            let lock = if user.exists() {
                let f = File::open(&user).map_err(|e| e.to_string())?;
                f.try_lock()
                    .map_err(|e| format!("user service directory is busy: {e}"))?;
                Some(f)
            } else {
                None
            };
            let old = owned(&path, &unit, uid)?;
            let status = inspect(run, &unit)?;
            validate_origin(&status, &path, old.is_some())?;
            if new.is_none() && old.is_none() {
                return Ok(path.clone());
            }
            let enabled = match property(&status, "UnitFileState").unwrap_or("") {
                "enabled" => true,
                "disabled" | "" => false,
                other => return Err(format!("unsupported unit enablement state {other:?}")),
            };
            let active = matches!(
                property(&status, "ActiveState"),
                Some("active" | "activating" | "reloading")
            );
            if new.is_some() && new == old.as_deref() && enabled && active {
                return Ok(path.clone());
            }
            let mut changed_enablement = false;
            let mut changed_activity = false;
            let apply = (|| {
                if let Some(text) = new {
                    write(&path, text, old.is_none())?;
                } else {
                    if active {
                        changed_activity = true;
                        run(&["stop", "--", &unit])?;
                    }
                    if enabled {
                        changed_enablement = true;
                        run(&["disable", "--", &unit])?;
                    }
                    if owned(&path, &unit, uid)? != old {
                        return Err("unit changed during uninstall".into());
                    }
                    fs::remove_file(&path).map_err(|e| e.to_string())?;
                }
                run(&["daemon-reload"])?;
                if new.is_some() {
                    let loaded = inspect(run, &unit)?;
                    validate_origin(&loaded, &path, true)?;
                    if property(&loaded, "LoadState") != Some("loaded") {
                        return Err("user service manager could not load the installed unit".into());
                    }
                    if !enabled {
                        changed_enablement = true;
                        run(&["enable", "--", &unit])?;
                    }
                    changed_activity = true;
                    run(&["restart", "--", &unit])?;
                }
                Ok::<(), String>(())
            })();
            if let Err(error) = apply {
                let restore = (|| {
                    let current = owned(&path, &unit, uid)?;
                    if current.as_deref() != new && current != old {
                        return Err("unit changed during operation".into());
                    }
                    let mut errors = Vec::new();
                    let mut undo = |args: &[&str]| {
                        if let Err(e) = run(args) {
                            errors.push(e);
                        }
                    };
                    if changed_activity && !active {
                        undo(&["stop", "--", &unit]);
                    }
                    if changed_enablement && !enabled {
                        undo(&["disable", "--", &unit]);
                    }
                    if let Some(text) = &old {
                        write(&path, text, current.is_none())?;
                    } else if current.is_some() {
                        fs::remove_file(&path).map_err(|e| e.to_string())?;
                    }
                    undo(&["daemon-reload"]);
                    if changed_enablement && enabled {
                        undo(&["enable", "--", &unit]);
                    }
                    if changed_activity && active {
                        undo(&["restart", "--", &unit]);
                    }
                    if errors.is_empty() {
                        Ok(())
                    } else {
                        Err(errors.join(". "))
                    }
                })();
                return Err(match restore {
                    Ok(()) => error,
                    Err(e) => format!("{error}. Rollback failed: {e}"),
                });
            }
            drop(lock);
            Ok(path.clone())
        })();
        if result.is_err() {
            for dir in created.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
        }
        result
    }

    #[cfg(target_os = "linux")]
    fn config_path(home: &Path) -> Result<PathBuf, String> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let parent = base.parent().ok_or("invalid user configuration path")?;
        if parent.canonicalize().map_err(|e| e.to_string())? != parent {
            return Err(format!(
                "user configuration path traverses a symlink: {}",
                base.display()
            ));
        }
        Ok(base)
    }

    #[cfg(target_os = "linux")]
    fn uid() -> Result<u32, String> {
        fs::metadata("/proc/self")
            .map(|m| m.uid())
            .map_err(|e| e.to_string())
    }

    /// Install and start the private unit using the current user manager.
    #[cfg(target_os = "linux")]
    pub fn install(
        label: &str,
        binary: &Path,
        data: &Path,
        home: &Path,
    ) -> Result<PathBuf, String> {
        let text = unit(label, binary, data)?;
        accord_core::storage::require_executable(binary)
            .map_err(|e| format!("accordd binary: {e}"))?;
        accord_core::storage::check(data).map_err(|e| e.message)?;
        change(
            &config_path(home)?,
            uid()?,
            label,
            Some(&text),
            &mut control,
        )
    }

    /// Disable and remove the managed unit from the current user manager.
    #[cfg(target_os = "linux")]
    pub fn uninstall(label: &str, home: &Path) -> Result<(), String> {
        change(&config_path(home)?, uid()?, label, None, &mut control).map(|_| ())
    }

    /// Return the unit status from the current user manager.
    #[cfg(target_os = "linux")]
    pub fn status(label: &str) -> Result<String, String> {
        let unit = name(label)?;
        probe(&mut control)?;
        inspect(&mut control, &unit)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn install_failure_and_missing_manager_leave_no_unit() {
            let home = tempfile::tempdir().unwrap();
            let cfg = home.path().join(".config");
            let uid = home.path().metadata().unwrap().uid();
            let unavailable = change(&cfg, uid, "test", Some("x"), &mut |_| Err("no bus".into()));
            assert!(unavailable.unwrap_err().contains("foreground"));
            assert!(!cfg.exists());
            let text = unit("test", Path::new("/bin/test"), home.path()).unwrap();
            let path = cfg.join("systemd/user/test.service");
            let mut run = |args: &[&str]| match args[0] {
                "show" if path.exists() => Ok(format!(
                    "LoadState=loaded\nFragmentPath={}\n",
                    path.display()
                )),
                "show" => Ok("LoadState=not-found\n".to_owned()),
                "restart" => Err("start failed".into()),
                _ => Ok(String::new()),
            };
            assert_eq!(
                change(&cfg, uid, "test", Some(&text), &mut run).unwrap_err(),
                "start failed"
            );
            assert!(!cfg.exists());
        }

        #[test]
        fn restore_active_unit_and_uninstall_idempotently() {
            let home = tempfile::tempdir().unwrap();
            let cfg = home.path().join(".config");
            let uid = home.path().metadata().unwrap().uid();
            let path = cfg.join("systemd/user/example.service");
            let original = unit("example", Path::new("/bin/accordd"), home.path()).unwrap();
            let update = unit("example", Path::new("/opt/accordd"), home.path()).unwrap();
            let mut active = false;
            let mut enabled = false;
            let mut run = |args: &[&str]| {
                match args[0] {
                    "show" if path.exists() => {
                        return Ok(format!(
                            "LoadState=loaded\nFragmentPath={}\nActiveState={}\nUnitFileState={}\n",
                            path.display(),
                            if active { "active" } else { "inactive" },
                            if enabled { "enabled" } else { "disabled" }
                        ));
                    }
                    "show" => return Ok("LoadState=not-found\n".into()),
                    "enable" => enabled = true,
                    "disable" => enabled = false,
                    "restart" if fs::read_to_string(&path).unwrap() == update => {
                        return Err("start failed".into());
                    }
                    "restart" => active = true,
                    "stop" => active = false,
                    "daemon-reload" => {}
                    _ => panic!("unexpected controller operation: {args:?}"),
                }
                Ok(String::new())
            };
            change(&cfg, uid, "example", Some(&original), &mut run).unwrap();
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(
                change(&cfg, uid, "example", Some(&update), &mut run).unwrap_err(),
                "start failed"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            change(&cfg, uid, "example", None, &mut run).unwrap();
            change(&cfg, uid, "example", None, &mut run).unwrap();
            assert!(!path.exists());
            assert!(!enabled && !active);
        }

        #[test]
        fn refuses_unmanaged_units_and_symlinks() {
            let home = tempfile::tempdir().unwrap();
            let cfg = home.path().join(".config");
            let uid = home.path().metadata().unwrap().uid();
            let dir = cfg.join("systemd/user");
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("example.service");
            let mut run = |args: &[&str]| {
                assert_eq!(args[0], "show");
                Ok("LoadState=not-found".into())
            };
            let other = home.path().join("other");
            write(&other, "not ours", true).unwrap();
            std::os::unix::fs::symlink(&other, &path).unwrap();
            assert!(change(&cfg, uid, "example", None, &mut run).is_err());
            fs::remove_file(&path).unwrap();
            fs::rename(&other, &path).unwrap();
            assert!(change(&cfg, uid, "example", Some("new"), &mut run).is_err());
            assert_eq!(fs::read_to_string(path).unwrap(), "not ours");
        }
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;

    #[test]
    fn literal_paths_and_safe_unit_name() {
        let text = unit(
            "local.test",
            Path::new("/opt/one \"%n\"/$bin"),
            Path::new("/data/space \\ %h"),
        )
        .unwrap();
        assert!(text.contains(r#"ExecStart=:/usr/bin/env "/opt/one \"%%n\"/$bin""#));
        assert!(text.contains(r#"Environment="ACCORD_HOME=/data/space \\ %%h""#));
        for bad in ["../unit", "--system", "", "other/service", "template@x"] {
            assert!(unit(bad, Path::new("/bin/test"), Path::new("/tmp/data")).is_err());
        }
        assert!(unit("x", Path::new("/a\nb"), Path::new("/tmp/data")).is_err());
    }
}

#[cfg(target_os = "linux")]
pub use manager::{install, status, uninstall};
