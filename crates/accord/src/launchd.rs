//! `accord service`: `accordd` as a macOS user LaunchAgent. The plist renders on every platform; installing,
//! uninstalling and querying use `launchctl` and are macOS-only.

use std::path::{Path, PathBuf};

/// The LaunchAgent label.
pub const DEFAULT_LABEL: &str = "com.accord.accordd";

/// The PATH given to `accordd` so provider CLIs (claude, codex) installed by
/// Homebrew or npm are found.
pub const DEFAULT_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

/// The error for `launchctl` operations off macOS.
pub const UNSUPPORTED: &str = "launchd is only available on macOS; run `accordd` directly (or under your system's service manager)";

/// `~/Library/LaunchAgents/<label>.plist`.
pub fn plist_path(home: &Path, label: &str) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{label}.plist"))
}

/// `<data>/logs`.
pub fn log_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

/// Escapes text for XML character data and attribute values.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// The PATH for the agent: [`DEFAULT_PATH`] plus the directory of
/// `accordd` and `~/.local/bin`, without duplicates.
pub fn agent_path(accordd: &Path, home: Option<&Path>) -> String {
    let mut path = DEFAULT_PATH.to_owned();
    let mut extra: Vec<PathBuf> = Vec::new();
    if let Some(d) = accordd.parent() {
        extra.push(d.to_path_buf());
    }
    if let Some(h) = home {
        extra.push(h.join(".local").join("bin"));
    }
    for d in extra {
        let d = d.display().to_string();
        if d.is_empty() || d == "." {
            continue;
        }
        if !format!(":{path}:").contains(&format!(":{d}:")) {
            path.push(':');
            path.push_str(&d);
        }
    }
    path
}

/// Renders the LaunchAgent property list that runs `accordd` with
/// `ACCORD_HOME=data_dir`: RunAtLoad, KeepAlive, ProcessType Background, a
/// throttle interval, stdout/stderr appended to
/// `<data>/logs/accordd.{out,err}.log`, and a PATH that includes
/// `/opt/homebrew/bin` (see [`agent_path`]).
pub fn plist(label: &str, accordd: &Path, data_dir: &Path, home: Option<&Path>) -> String {
    let logs = log_dir(data_dir);
    let mut b = String::new();
    b.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    b.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
    b.push_str("<!-- Managed by accord service v1 -->\n");
    b.push_str("<plist version=\"1.0\">\n<dict>\n");
    let key = |b: &mut String, k: &str| b.push_str(&format!("\t<key>{}</key>\n", escape(k)));
    let string = |b: &mut String, k: &str, v: &str| {
        key(b, k);
        b.push_str(&format!("\t<string>{}</string>\n", escape(v)));
    };
    let boolean = |b: &mut String, k: &str, v: bool| {
        key(b, k);
        b.push_str(if v { "\t<true/>\n" } else { "\t<false/>\n" });
    };
    string(&mut b, "Label", label);
    key(&mut b, "ProgramArguments");
    b.push_str(&format!(
        "\t<array>\n\t\t<string>{}</string>\n\t</array>\n",
        escape(&accordd.display().to_string())
    ));
    key(&mut b, "EnvironmentVariables");
    b.push_str("\t<dict>\n");
    b.push_str(&format!(
        "\t\t<key>ACCORD_HOME</key>\n\t\t<string>{}</string>\n",
        escape(&data_dir.display().to_string())
    ));
    b.push_str(&format!(
        "\t\t<key>PATH</key>\n\t\t<string>{}</string>\n",
        escape(&agent_path(accordd, home))
    ));
    b.push_str("\t</dict>\n");
    string(&mut b, "WorkingDirectory", &data_dir.display().to_string());
    boolean(&mut b, "RunAtLoad", true);
    boolean(&mut b, "KeepAlive", true);
    string(&mut b, "ProcessType", "Background");
    key(&mut b, "ThrottleInterval");
    b.push_str("\t<integer>10</integer>\n");
    string(
        &mut b,
        "StandardOutPath",
        &logs.join("accordd.out.log").display().to_string(),
    );
    string(
        &mut b,
        "StandardErrorPath",
        &logs.join("accordd.err.log").display().to_string(),
    );
    b.push_str("</dict>\n</plist>\n");
    b
}

fn validate_label(label: &str) -> Result<(), String> {
    if label.len() > 249
        || !label
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("invalid LaunchAgent label".into());
    }
    Ok(())
}

#[cfg(any(test, target_os = "macos"))]
fn owned_plist(home: &Path, label: &str) -> Result<Option<String>, String> {
    validate_label(label)?;
    let p = plist_path(home, label);
    for dir in [home.join("Library"), home.join("Library/LaunchAgents")] {
        match dir.symlink_metadata() {
            Ok(m) if !m.is_dir() => {
                return Err(format!("unsafe LaunchAgent directory {}", dir.display()));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
    }
    match p.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(m) if !m.is_file() => return Err("expected regular LaunchAgent file".into()),
        _ => {}
    }
    let xml = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
    if !xml.contains("<!-- Managed by accord service v1 -->")
        || !xml.contains(&format!("<key>Label</key>\n\t<string>{label}</string>"))
        || !xml.contains("<key>ACCORD_HOME</key>")
    {
        return Err(format!("refusing to modify unmanaged {}", p.display()));
    }
    Ok(Some(xml))
}

/// Create-only on first install. Roll back only bytes that we just wrote.
#[cfg(any(target_os = "macos", test))]
fn install_file(
    path: &Path,
    xml: &str,
    old: Option<&str>,
    loaded: bool,
    mut load: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    use std::io::Write;
    let write = |data: &str| {
        accord_core::config::write_file_atomic(path, data.as_bytes()).map_err(|e| e.message)
    };
    if let Some(previous) = old {
        if std::fs::read_to_string(path).as_deref().ok() != Some(previous) {
            return Err("LaunchAgent changed during install".into());
        }
        if let Err(err) = write(xml) {
            if loaded {
                load()?;
            }
            return Err(err);
        }
    } else {
        let parent = path.parent().ok_or("missing LaunchAgents directory")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        temp.write_all(xml.as_bytes())
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        temp.persist_noclobber(path).map_err(|e| e.to_string())?;
    }
    if let Err(err) = load() {
        if !path.symlink_metadata().is_ok_and(|m| m.is_file())
            || std::fs::read_to_string(path).as_deref().ok() != Some(xml)
        {
            return Err(format!(
                "{err}. The plist changed during bootstrap, so rollback was skipped"
            ));
        }
        let restore = match old {
            Some(previous) => write(previous).and_then(|()| if loaded { load() } else { Ok(()) }),
            None => std::fs::remove_file(path).map_err(|e| e.to_string()),
        };
        return Err(match restore {
            Ok(()) => err,
            Err(other) => format!("{err}. Rollback failed: {other}"),
        });
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) mod mac {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn uid() -> Result<String, String> {
        let out = Command::new("id")
            .arg("-u")
            .output()
            .map_err(|e| format!("id -u: {e}"))?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !out.status.success() || s.is_empty() {
            return Err("cannot determine the user ID (id -u failed)".into());
        }
        Ok(s)
    }

    fn domain() -> Result<String, String> {
        Ok(format!("gui/{}", uid()?))
    }

    fn launchctl(args: &[&str]) -> Result<String, String> {
        let out = Command::new("launchctl")
            .args(args)
            .output()
            .map_err(|e| format!("launchctl: {e}"))?;
        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
        s.push_str(&String::from_utf8_lossy(&out.stderr));
        let s = s.trim().to_owned();
        if out.status.success() {
            Ok(s)
        } else {
            Err(format!("launchctl {}: {s}", args.join(" ")))
        }
    }

    pub fn install(
        label: &str,
        accordd: &Path,
        data_dir: &Path,
        home: &Path,
        replace: bool,
    ) -> Result<PathBuf, String> {
        if !accordd.is_absolute() {
            return Err(format!(
                "accordd path must be absolute: {}",
                accordd.display()
            ));
        }
        accord_core::storage::require_executable(accordd)
            .map_err(|e| format!("accordd binary: {e}"))?;
        let old = super::owned_plist(home, label)?;
        if !replace && old.is_some() {
            return Ok(super::plist_path(home, label));
        }
        let dom = domain()?;
        let target = format!("{dom}/{label}");
        let loaded = is_loaded(&target)?;
        if loaded && old.is_none() {
            return Err("LaunchAgent label already in use".into());
        }
        let p = super::plist_path(home, label);
        std::fs::create_dir_all(super::log_dir(data_dir)).map_err(|e| e.to_string())?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        let xml = super::plist(label, accordd, data_dir, Some(home));
        let path = p.display().to_string();
        if loaded {
            launchctl(&["bootout", &target])?;
        }
        super::install_file(&p, &xml, old.as_deref(), loaded, || {
            launchctl(&["bootstrap", &dom, &path]).map(|_| ())
        })?;
        Ok(p)
    }

    pub fn uninstall(label: &str, home: &Path) -> Result<(), String> {
        let p = super::plist_path(home, label);
        if super::owned_plist(home, label)?.is_none() {
            return Ok(());
        }
        let target = format!("{}/{label}", domain()?);
        if is_loaded(&target)? {
            launchctl(&["bootout", &target])?;
        }
        std::fs::remove_file(&p).map_err(|e| e.to_string())
    }

    fn is_loaded(target: &str) -> Result<bool, String> {
        match launchctl(&["print", target]) {
            Ok(_) => Ok(true),
            Err(e) if e.contains("No such process") || e.contains("Could not find service") => {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub fn status(label: &str) -> Result<String, String> {
        launchctl(&["print", &format!("{}/{label}", domain()?)])
    }
}

/// Writes the plist and (re)loads the agent with `launchctl bootstrap`.
/// Returns the plist path.
pub fn install(
    label: &str,
    accordd: &Path,
    data_dir: &Path,
    home: &Path,
) -> Result<PathBuf, String> {
    validate_label(label)?;
    #[cfg(target_os = "macos")]
    {
        mac::install(label, accordd, data_dir, home, true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (label, accordd, data_dir, home);
        Err(UNSUPPORTED.into())
    }
}

/// Unloads the agent (`launchctl bootout`) and removes the plist.
pub fn uninstall(label: &str, home: &Path) -> Result<(), String> {
    validate_label(label)?;
    #[cfg(target_os = "macos")]
    {
        mac::uninstall(label, home)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (label, home);
        Err(UNSUPPORTED.into())
    }
}

/// `launchctl print gui/<uid>/<label>`.
pub fn status(label: &str) -> Result<String, String> {
    validate_label(label)?;
    #[cfg(target_os = "macos")]
    {
        mac::status(label)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = label;
        Err(UNSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of the element following `<key>k</key>` at the top level.
    fn value_after(xml: &str, k: &str) -> String {
        let needle = format!("\t<key>{k}</key>\n");
        let i = xml
            .find(&needle)
            .map(|i| i + needle.len())
            .unwrap_or_else(|| panic!("no key {k}"));
        xml[i..]
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    /// Every `&` starts a known entity.
    fn entities_ok(xml: &str) -> bool {
        xml.match_indices('&').all(|(i, _)| {
            ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"]
                .iter()
                .any(|e| xml[i..].starts_with(e))
        })
    }

    #[test]
    fn plist_contents_and_escaping() {
        let data = Path::new("/Users/a&b/Library/Application Support/Accord <x>");
        let home = Path::new("/Users/a&b");
        let xml = plist(
            DEFAULT_LABEL,
            Path::new("/opt/accord/bin/accordd"),
            data,
            Some(home),
        );
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist"));
        assert!(xml.ends_with("</dict>\n</plist>\n"));
        assert_eq!(
            value_after(&xml, "Label"),
            "<string>com.accord.accordd</string>"
        );
        assert_eq!(value_after(&xml, "RunAtLoad"), "<true/>");
        assert_eq!(value_after(&xml, "KeepAlive"), "<true/>");
        assert_eq!(
            value_after(&xml, "ProcessType"),
            "<string>Background</string>"
        );
        assert_eq!(
            value_after(&xml, "ThrottleInterval"),
            "<integer>10</integer>"
        );
        assert!(xml.contains("\t\t<string>/opt/accord/bin/accordd</string>\n"));
        assert!(xml.contains(
            "\t\t<key>ACCORD_HOME</key>\n\t\t<string>/Users/a&amp;b/Library/Application Support/Accord &lt;x&gt;</string>\n"
        ));
        assert_eq!(
            value_after(&xml, "StandardOutPath"),
            "<string>/Users/a&amp;b/Library/Application Support/Accord &lt;x&gt;/logs/accordd.out.log</string>"
        );
        assert!(value_after(&xml, "StandardErrorPath").ends_with("/logs/accordd.err.log</string>"));
        assert!(!xml.contains("a&b"), "raw ampersand");
        assert!(!xml.contains("<x>"), "raw angle brackets");
        assert!(entities_ok(&xml));
        // Balanced dict/array/plist tags.
        for t in ["dict", "array", "plist"] {
            assert_eq!(
                xml.matches(&format!("<{t}")).count(),
                xml.matches(&format!("</{t}>")).count(),
                "{t}"
            );
        }
        let path = xml
            .split("<key>PATH</key>\n\t\t<string>")
            .nth(1)
            .and_then(|s| s.split("</string>").next())
            .unwrap_or_default()
            .to_owned();
        assert!(
            path.starts_with("/opt/homebrew/bin:/usr/local/bin:"),
            "{path}"
        );
        assert!(path.contains(":/opt/accord/bin"), "{path}");
        assert!(path.contains(":/Users/a&amp;b/.local/bin"), "{path}");
    }

    #[test]
    fn escape_all_specials() {
        assert_eq!(
            escape(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&apos;&amp;&apos;&lt;/a&gt;"
        );
    }

    #[test]
    fn path_has_no_duplicates() {
        let p = agent_path(Path::new("/usr/local/bin/accordd"), None);
        assert_eq!(p, DEFAULT_PATH);
    }

    #[test]
    fn failed_bootstrap_restores_prior_agent_and_never_clobbers_a_collision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.plist");
        std::fs::write(&path, "old").unwrap();
        assert!(
            install_file(&path, "new", None, false, || panic!(
                "must refuse collision"
            ))
            .is_err()
        );
        let mut attempts = 0;
        let error = install_file(&path, "new", Some("old"), true, || {
            attempts += 1;
            if attempts == 1 {
                return Err("load failed".into());
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error, "load failed");
        assert_eq!(attempts, 2);
        let fresh = dir.path().join("fresh.plist");
        assert!(install_file(&fresh, "new", None, false, || Err("load failed".into())).is_err());
        assert!(!fresh.exists());
    }

    #[test]
    fn ownership_is_required_before_modification() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        for label in ["", "../other", "/usr", "a/b", "-bad", "a b"] {
            assert!(owned_plist(home, label).is_err());
        }
        let p = plist_path(home, "x");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "unrelated").unwrap();
        assert!(owned_plist(home, "x").is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "unrelated");
        std::fs::write(&p, plist("x", Path::new("/bin/accordd"), home, Some(home))).unwrap();
        assert!(owned_plist(home, "x").unwrap().is_some());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&p, plist_path(home, "y")).unwrap();
            assert!(owned_plist(home, "y").is_err());
        }
    }

    #[test]
    fn plist_path_is_in_launch_agents() {
        assert_eq!(
            plist_path(Path::new("/Users/me"), DEFAULT_LABEL),
            PathBuf::from("/Users/me/Library/LaunchAgents/com.accord.accordd.plist")
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn launchctl_is_unsupported_elsewhere() {
        assert_eq!(status(DEFAULT_LABEL).unwrap_err(), UNSUPPORTED);
        assert_eq!(
            uninstall(DEFAULT_LABEL, Path::new("/tmp")).unwrap_err(),
            UNSUPPORTED
        );
    }
}
