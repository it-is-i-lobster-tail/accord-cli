//! `accord service`: `accordd` as a macOS user LaunchAgent (port of
//! `internal/launchd`). The plist renders on every platform; installing,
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

#[cfg(target_os = "macos")]
mod mac {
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
    ) -> Result<PathBuf, String> {
        if !accordd.is_absolute() {
            return Err(format!(
                "accordd path must be absolute: {}",
                accordd.display()
            ));
        }
        std::fs::metadata(accordd).map_err(|e| format!("accordd binary: {e}"))?;
        let p = super::plist_path(home, label);
        std::fs::create_dir_all(super::log_dir(data_dir)).map_err(|e| e.to_string())?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, super::plist(label, accordd, data_dir, Some(home)))
            .map_err(|e| format!("{}: {e}", p.display()))?;
        let dom = domain()?;
        let _ = launchctl(&["bootout", &format!("{dom}/{label}")]);
        launchctl(&["bootstrap", &dom, &p.display().to_string()])?;
        Ok(p)
    }

    pub fn uninstall(label: &str, home: &Path) -> Result<(), String> {
        let p = super::plist_path(home, label);
        let res = launchctl(&["bootout", &format!("{}/{label}", domain()?)]);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
        match res {
            Ok(_) => Ok(()),
            Err(e) if e.contains("No such process") || e.contains("Could not find") => Ok(()),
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
    #[cfg(target_os = "macos")]
    {
        mac::install(label, accordd, data_dir, home)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (label, accordd, data_dir, home);
        Err(UNSUPPORTED.into())
    }
}

/// Unloads the agent (`launchctl bootout`) and removes the plist.
pub fn uninstall(label: &str, home: &Path) -> Result<(), String> {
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
