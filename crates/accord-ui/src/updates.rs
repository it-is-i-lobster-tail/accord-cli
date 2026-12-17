//! Best-effort release check shared by all editor tabs.
use std::time::{Duration, Instant};

use semver::Version;
use serde::Deserialize;
use tokio::{process::Command, sync::Mutex};

#[derive(Default)]
pub(crate) struct Updates(Mutex<Option<(Instant, Option<String>)>>);

impl Updates {
    pub(crate) async fn available(&self) -> Option<String> {
        let mut cache = self.0.lock().await;
        if let Some((checked, result)) = &*cache
            && checked.elapsed() < Duration::from_secs(3600)
        {
            return result.clone();
        }
        let result = check().await;
        *cache = Some((Instant::now(), result.clone()));
        result
    }
}

async fn check() -> Option<String> {
    let current = option_env!("ACCORD_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    // GitHub's /latest excludes the prereleases distributed via Homebrew.
    let output = Command::new("curl")
        .kill_on_drop(true)
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--max-time",
            "5",
            "--max-filesize",
            "1048576",
            "https://api.github.com/repos/it-is-i-lobster-tail/accord-cli/releases",
        ])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    newer_release(current, &output.stdout)
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
}

fn newer_release(current: &str, body: &[u8]) -> Option<String> {
    let current = Version::parse(current).ok()?;
    let releases: Vec<Release> = serde_json::from_slice(body).ok()?;
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Version::parse(r.tag_name.strip_prefix('v')?).ok())
        .filter(|v| {
            (v.pre.is_empty() || !current.pre.is_empty()) && v.cmp_precedence(&current).is_gt()
        })
        .max_by(Version::cmp_precedence)
        .map(|v| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_installed_channel_and_compares_numeric_versions() {
        let releases = br#"[
            {"tag_name":"v1.0.0","draft":true},
            {"tag_name":"invalid","draft":false},
            {"tag_name":"v0.1.0-beta.9","draft":false},
            {"tag_name":"v0.1.0-beta.10","draft":false},
            {"tag_name":"v0.0.9","draft":false}
        ]"#;
        assert_eq!(
            newer_release("0.1.0-beta.9", releases).as_deref(),
            Some("0.1.0-beta.10")
        );
        assert_eq!(newer_release("0.1.0-beta.10", releases), None);
        assert_eq!(newer_release("0.0.8", releases).as_deref(), Some("0.0.9"));
        assert_eq!(newer_release("0.0.9", releases), None);
        assert_eq!(newer_release("0.1.0", releases), None);
        assert_eq!(newer_release("0.1.0", b"offline"), None);
    }
}
