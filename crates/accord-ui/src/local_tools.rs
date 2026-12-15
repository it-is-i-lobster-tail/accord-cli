//! Read-only tool diagnostics. No child output is logged or returned verbatim.
use accord_core::{storage, tools::executable};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

#[derive(Default, Deserialize, Serialize)]
pub struct Hermes {
    login: Option<bool>,
    providers: BTreeMap<String, Vec<String>>,
}

#[derive(Default, Serialize)]
pub struct Report {
    claude: Option<bool>,
    codex: Option<bool>,
    hermes: Hermes,
}

async fn run(bin: &Path, args: &[&str], stderr: bool) -> Option<(i32, Vec<u8>)> {
    let mut child = Command::new(bin)
        .args(args)
        .current_dir("/")
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .stdin(Stdio::null())
        .stdout(if stderr {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    const LIMIT: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    if stderr {
        child
            .stderr
            .take()?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
    } else {
        child
            .stdout
            .take()?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
    }
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    Some((child.wait().await.ok()?.code()?, bytes))
}

fn parse_login(name: &str, code: i32, bytes: &[u8]) -> Option<bool> {
    match name {
        "claude" if matches!(code, 0 | 1) => {
            serde_json::from_slice::<serde_json::Value>(bytes).ok()?["loggedIn"].as_bool()
        }
        "codex" => std::str::from_utf8(bytes).ok()?.lines().find_map(|line| {
            let line = line.trim();
            if code == 0
                && (line == "Logged in"
                    || line.starts_with("Logged in using ")
                    || line.starts_with("Logged in with "))
            {
                Some(true)
            } else if code == 1 && line == "Not logged in" {
                Some(false)
            } else {
                None
            }
        }),
        _ => None,
    }
}

async fn login(name: &str, args: &[&str]) -> Option<bool> {
    let (code, bytes) = timeout(
        Duration::from_secs(8),
        run(&executable(name)?, args, name == "codex"),
    )
    .await
    .ok()??;
    parse_login(name, code, &bytes)
}

// Support pipx/venv, source checkouts and Hermes's managed installer.
// Never search the current project or run a system Python with project imports.
fn hermes_python(bin: &Path) -> Option<PathBuf> {
    let home = std::env::home_dir()?.join(".hermes");
    let mut candidates = vec![
        bin.canonicalize().ok()?.parent()?.join("python"),
        home.join("hermes-agent/venv/bin/python"),
        home.join("hermes-agent/.venv/bin/python"),
    ];
    if let Ok(entries) = std::fs::read_dir(home.join("installs")) {
        for entry in entries.flatten().take(16) {
            let root = entry.path();
            let Ok(bytes) = std::fs::read(root.join("facts.json")) else {
                continue;
            };
            let Ok(facts) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            if let Some(path) = facts["packages"]["venv"]["environment"].as_str() {
                let env = Path::new(path);
                if env.parent().and_then(Path::parent) == Some(root.join("environments").as_path())
                    && env.ends_with("venv")
                {
                    candidates.push(env.join("bin/python"));
                }
            }
        }
    }
    candidates.into_iter().find(|p| {
        p.parent()
            .and_then(Path::parent)
            .is_some_and(|dir| dir.join("pyvenv.cfg").is_file())
            && storage::require_executable(p).is_ok()
    })
}

fn catalog(bytes: &[u8]) -> Option<Hermes> {
    let mut report: Hermes = serde_json::from_slice(
        bytes
            .split(|b| *b == b'\n')
            .rfind(|line| !line.is_empty())?,
    )
    .ok()?;
    report.providers.retain(|id, models| {
        models.retain(|m| {
            !m.is_empty()
                && m.len() <= 160
                && !m.contains("://")
                && m.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-/:+".contains(&b))
        });
        !id.is_empty()
            && id.len() <= 64
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    });
    Some(report)
}

async fn hermes() -> Option<Hermes> {
    let bin = executable("hermes")?;
    if let Some(python) = hermes_python(&bin)
        && let Some((0, bytes)) = run(
            &python,
            &["-I", "-B", "-c", include_str!("hermes_models.py")],
            false,
        )
        .await
        && let Some(report) = catalog(&bytes)
    {
        return Some(report);
    }
    // Other packaging layouts may only expose the CLI.
    let (0, bytes) = run(&bin, &["auth", "list"], false).await? else {
        return None;
    };
    let mut report = Hermes::default();
    for id in std::str::from_utf8(&bytes)
        .ok()?
        .lines()
        .filter_map(|line| {
            let (id, n) = line.strip_suffix(" credentials):")?.split_once(" (")?;
            (n.parse::<usize>().ok()? > 0
                && id.starts_with(|c: char| c.is_ascii_alphabetic())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
            .then_some(id)
        })
        .take(8)
    {
        if let Some((0, output)) = run(&bin, &["auth", "status", id], false).await {
            let text = String::from_utf8_lossy(&output);
            if text.lines().any(|line| line == format!("{id}: logged in")) {
                report.login = Some(true);
                report.providers.insert(id.to_string(), vec![]);
            } else if text
                .lines()
                .any(|l| l.starts_with(&format!("{id}: logged out")))
            {
                report.login.get_or_insert(false);
            }
        }
    }
    Some(report)
}

pub async fn inspect() -> Report {
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_guard) = BUSY.try_lock() else {
        return Report::default();
    };
    let (claude, codex, hermes) = tokio::join!(
        login("claude", &["auth", "status", "--json"]),
        login("codex", &["login", "status"]),
        timeout(Duration::from_secs(20), hermes())
    );
    Report {
        claude,
        codex,
        hermes: hermes.ok().flatten().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_checks_preserve_unknown_and_discard_identity() {
        assert_eq!(
            parse_login("claude", 0, br#"{"loggedIn":true,"email":"private"}"#),
            Some(true)
        );
        assert_eq!(
            parse_login("claude", 1, br#"{"loggedIn":false}"#),
            Some(false)
        );
        assert_eq!(parse_login("claude", 1, b"keychain unavailable"), None);
        assert_eq!(
            parse_login("codex", 0, b"warning\nLogged in using ChatGPT\n"),
            Some(true)
        );
        assert_eq!(
            parse_login("codex", 0, b"Logged in using an API key - private"),
            Some(true)
        );
        assert_eq!(parse_login("codex", 1, b"Not logged in\n"), Some(false));
        assert_eq!(parse_login("codex", 1, b"failed to read settings"), None);
    }

    #[test]
    fn catalog_only_includes_provider_and_model_ids() {
        let report=catalog(br#"{"login":true,"email":"secret","providers":{"anthropic":["model-1","https://private","not an id"],"custom:https://private":["model"]}}"#).unwrap();
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::json!({"login":true,"providers":{"anthropic":["model-1"]}})
        );
        assert!(catalog(b"error").is_none());
    }
}
