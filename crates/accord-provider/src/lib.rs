//! Launches worker CLIs (Claude Code, Codex, or a user-supplied script) as
//! non-interactive background processes that connect back to the Accord
//! service as MCP clients.
//!
//! Workers report by calling Accord's MCP tools with an attempt-scoped
//! bearer token ([`McpEndpoint`]); their final chat message is kept only for
//! logs ([`RunResult::final_message`]) and carries no authority.
//!
//! Every adapter shares the same process handling (see `process.rs`): a
//! scrubbed environment, its own process group that is killed as a whole on
//! cancellation or timeout (SIGTERM, then SIGKILL after a grace period, then
//! SIGKILL for any leftovers), raw output teed to [`Invocation::log_path`]
//! (0600) with the bearer token redacted before it is written, and bounded
//! in-memory capture. The bearer token is never put in argv.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
pub use tokio_util::sync::CancellationToken;

mod claude;
mod codex;
mod process;
mod script;

pub use process::{
    MAX_LOG_BYTES, WorkerOwnership, archive_worker_log, run_setup, worker_group_present,
    worker_ownership,
};
pub use script::ScriptEnvelope;

/// How to launch a provider CLI. Serde-compatible with Go's
/// `model.ProviderConfig` (`{kind, binary, args, env}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSpec {
    /// `claude` | `codex` | `script`.
    pub kind: String,
    /// Binary to run; defaults to `claude` / `codex`; required for `script`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub binary: String,
    /// Extra arguments, after the adapter's own and before
    /// [`Invocation::extra_args`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Added to the scrubbed environment (before [`Invocation::env`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// The MCP server a worker connects back to.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct McpEndpoint {
    /// Server name as the worker sees it (tools appear as `mcp__<name>__*`
    /// in Claude Code). Normally `"accord"`. Letters, digits, `_` and `-`.
    pub name: String,
    /// Streamable HTTP endpoint, e.g. `http://127.0.0.1:PORT/mcp`.
    pub url: String,
    /// Attempt-scoped bearer token. Never logged, never put in argv.
    pub bearer_token: String,
}

impl fmt::Debug for McpEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpEndpoint")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("bearer_token", &"[REDACTED]")
            .finish()
    }
}

/// Filesystem access a run gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    #[default]
    ReadOnly,
    WorkspaceWrite,
}

/// One worker run.
#[derive(Debug, Clone, Default)]
pub struct Invocation {
    /// Explicit session ID to create (when the CLI supports choosing it) or
    /// to resume.
    pub session_id: Option<String>,
    /// Resume `session_id` instead of starting fresh.
    pub resume: bool,
    pub work_dir: PathBuf,
    pub prompt: String,
    /// Appended system prompt where supported, else prefixed to the prompt.
    pub system_prompt: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub access: Access,
    /// Web access (researcher only).
    pub allow_network: bool,
    /// Allowed shell command prefixes, e.g. `"cargo test"`.
    pub allow_shell: Vec<String>,
    /// Denied prefixes; adapters additionally deny [`HARD_DENY_SHELL`].
    pub deny_shell: Vec<String>,
    /// Provider tools the plan adds (Claude Code: appended to the
    /// allowed tools; Codex, which has no per-tool allowlist: stated in the
    /// prompt).
    pub tools: Vec<String>,
    /// Tools the plan takes away (Claude Code: disallowed; Codex: stated in
    /// the prompt). Also used for Accord MCP tools the role may not call,
    /// as `mcp__<server>__<tool>`.
    pub tools_deny: Vec<String>,
    pub extra_args: Vec<String>,
    /// Added to the scrubbed environment; never serialized or logged.
    pub env: BTreeMap<String, String>,
    pub mcp: McpEndpoint,
    /// Raw stdout/stderr is teed here (0600, token redacted). Empty: no log.
    pub log_path: PathBuf,
    /// Zero means no timeout.
    pub timeout: Duration,
}

/// Outcome of one run (also carried, partially filled, by errors of runs
/// whose process actually started).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RunResult {
    pub session_id: Option<String>,
    /// Final assistant message text, for logs only (token redacted).
    pub final_message: String,
    pub cost_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(with = "duration_ms", rename = "duration_ms")]
    pub duration: Duration,
    /// Process exit code; -1 if killed by a signal or unknown.
    pub exit_code: i32,
}

mod duration_ms {
    use serde::Serializer;
    use std::time::Duration;
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// Errors of [`Provider::run`] and [`new_provider`].
///
/// Variants for runs whose process started carry `partial`: whatever could be
/// parsed (session ID, cost, tokens, exit code), so callers can record cost
/// and session even on failure.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// The run exceeded [`Invocation::timeout`]; its process group was killed.
    #[error("provider: run timed out after {after:?}")]
    Timeout {
        after: Duration,
        partial: Option<Box<RunResult>>,
    },
    /// The CLI binary could not be found or executed.
    #[error("provider: binary not found: {binary}: {reason}")]
    BinaryMissing { binary: String, reason: String },
    /// The CLI exited non-zero, or exited zero but reported an error in its
    /// own output (`code` is then the real exit code, possibly 0, and
    /// `message` carries the CLI's error text).
    #[error("{}", exit_display(*code, message, stderr_tail))]
    Exit {
        code: i32,
        stderr_tail: String,
        message: String,
        partial: Option<Box<RunResult>>,
    },
    /// The cancellation token fired; the process group was killed.
    #[error("provider: run cancelled")]
    Cancelled { partial: Option<Box<RunResult>> },
    /// A local I/O error (log file, temp files, spawn, wait).
    #[error("provider: {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    /// Invalid provider configuration or invocation.
    #[error("provider: {0}")]
    Config(String),
}

impl ProviderError {
    /// The partial result of a run whose process started, if any.
    pub fn partial(&self) -> Option<&RunResult> {
        match self {
            ProviderError::Timeout { partial, .. }
            | ProviderError::Exit { partial, .. }
            | ProviderError::Cancelled { partial } => partial.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> ProviderError {
        let context = context.into();
        move |source| ProviderError::Io { context, source }
    }
}

/// Clarify parser errors from older CLIs that cannot isolate worker launches.
fn isolation_flag_hint(stderr: &str, adapter: &str, options: &[&str]) -> Option<String> {
    let unsupported = [
        "unexpected argument",
        "unknown option",
        "unknown feature",
        "unrecognized option",
    ]
    .iter()
    .any(|part| stderr.to_ascii_lowercase().contains(part));
    (unsupported && options.iter().any(|option| stderr.contains(option))).then(|| {
        format!(
            "Update {adapter} to a version that supports Accord's isolated worker configuration"
        )
    })
}

fn exit_display(code: i32, message: &str, stderr: &str) -> String {
    let mut s = format!("provider: exit code {code}");
    if !message.is_empty() {
        s.push_str(": ");
        s.push_str(&one_line(message, 300));
    }
    if !stderr.is_empty() {
        s.push_str(" (stderr: ");
        s.push_str(&one_line(stderr, 300));
        s.push(')');
    }
    s
}

fn one_line(s: &str, max: usize) -> String {
    let s = s.replace('\n', " | ");
    let s = s.trim();
    if s.len() > max {
        let mut start = s.len() - max;
        while !s.is_char_boundary(start) {
            start += 1;
        }
        format!("…{}", &s[start..])
    } else {
        s.to_string()
    }
}

/// Launches one non-interactive worker CLI run.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    /// Runs the CLI and waits until it exits, times out, or `cancel` fires
    /// (then the whole process group is killed).
    async fn run(
        &self,
        inv: Invocation,
        cancel: CancellationToken,
    ) -> Result<RunResult, ProviderError>;
}

/// Shell command prefixes every adapter denies regardless of the
/// invocation: no persona may push, publish or deploy.
pub const HARD_DENY_SHELL: &[&str] = &[
    "git push",
    "git remote add",
    "git remote set-url",
    "gh pr create",
    "gh pr merge",
    "gh release",
    "gh repo",
    "npm publish",
    "yarn publish",
    "pnpm publish",
    "cargo publish",
    "gem push",
    "twine upload",
    "poetry publish",
    "docker push",
];

/// Environment variable through which codex and script workers receive the
/// bearer token.
pub const MCP_TOKEN_ENV: &str = "ACCORD_MCP_TOKEN";
/// Environment variable through which script workers receive the MCP URL.
pub const MCP_URL_ENV: &str = "ACCORD_MCP_URL";

/// Builds the provider named `name` from its configuration, by `cfg.kind`.
pub fn new_provider(name: &str, cfg: &ProviderSpec) -> Result<Arc<dyn Provider>, ProviderError> {
    let mut cfg = cfg.clone();
    match cfg.kind.as_str() {
        "claude" => {
            if cfg.binary.is_empty() {
                cfg.binary = "claude".into();
            }
            Ok(Arc::new(claude::ClaudeProvider::new(name, cfg)))
        }
        "codex" => {
            if cfg.binary.is_empty() {
                cfg.binary = "codex".into();
            }
            Ok(Arc::new(codex::CodexProvider::new(name, cfg)))
        }
        "script" => {
            if cfg.binary.is_empty() {
                return Err(ProviderError::Config(format!(
                    "provider {name:?}: script provider needs a binary"
                )));
            }
            Ok(Arc::new(script::ScriptProvider::new(name, cfg)))
        }
        other => Err(ProviderError::Config(format!(
            "provider {name:?}: unknown kind {other:?} (want claude, codex or script)"
        ))),
    }
}

/// Replaces every non-empty secret in `s` with `[REDACTED]`.
pub fn redact(s: &str, secrets: &[&str]) -> String {
    let mut out = s.to_string();
    for sec in secrets {
        if !sec.is_empty() {
            out = out.replace(sec, "[REDACTED]");
        }
    }
    out
}

pub(crate) fn validate_mcp(m: &McpEndpoint) -> Result<(), ProviderError> {
    if m.name.is_empty()
        || !m
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(ProviderError::Config(format!(
            "invalid MCP server name {:?}",
            m.name
        )));
    }
    if !(m.url.starts_with("http://") || m.url.starts_with("https://")) {
        return Err(ProviderError::Config(format!(
            "invalid MCP server url {:?}",
            m.url
        )));
    }
    Ok(())
}

/// `inv.deny_shell` plus [`HARD_DENY_SHELL`], trimmed and deduplicated.
pub(crate) fn deny_prefixes(inv: &Invocation) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in inv
        .deny_shell
        .iter()
        .map(String::as_str)
        .chain(HARD_DENY_SHELL.iter().copied())
    {
        let p = p.trim();
        if !p.is_empty() && !out.iter().any(|o| o == p) {
            out.push(p.to_string());
        }
    }
    out
}

/// The shell policy as prompt text, for CLIs that cannot enforce a
/// per-command allowlist (codex) and as a reminder for all.
pub(crate) fn shell_rules_text(inv: &Invocation) -> String {
    let ro = inv.access == Access::ReadOnly;
    let mut b =
        String::from("Shell command policy (enforced by Accord; violations fail the run):\n");
    if ro {
        b.push_str(
            "- The filesystem is read-only for you: do not create, modify or delete files.\n",
        );
    }
    if !inv.allow_shell.is_empty() {
        b.push_str(&format!(
            "- You may run only these commands (prefixes): {}\n",
            inv.allow_shell.join("; ")
        ));
        if ro {
            b.push_str(
                "- plus read-only inspection commands (ls, cat, grep, git status/log/diff/show).\n",
            );
        }
    } else if ro {
        b.push_str(
            "- Only read-only inspection commands (ls, cat, grep, git status/log/diff/show).\n",
        );
    }
    b.push_str(&format!("- Never run: {}\n", deny_prefixes(inv).join("; ")));
    if !inv.allow_network {
        b.push_str("- No network access.\n");
    }
    b
}

/// Plan tool grants consistent with the invocation's network policy.
fn granted_tools(inv: &Invocation) -> impl Iterator<Item = &str> {
    inv.tools.iter().map(|tool| tool.trim()).filter(|tool| {
        let name = tool.split('(').next().unwrap_or(tool);
        inv.allow_network || !matches!(name, "WebSearch" | "WebFetch")
    })
}

/// The plan's tool additions and denials as prompt text (for providers
/// without a per-tool allowlist); empty when there are none.
pub(crate) fn tool_policy_text(inv: &Invocation) -> String {
    let mut b = String::new();
    let granted: Vec<_> = granted_tools(inv).collect();
    if !granted.is_empty() {
        b.push_str(&format!(
            "- The plan grants you these tools: {}\n",
            granted.join("; ")
        ));
    }
    if !inv.tools_deny.is_empty() {
        b.push_str(&format!(
            "- Do not use these tools: {}\n",
            inv.tools_deny.join("; ")
        ));
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_replaces_all() {
        let got = redact(
            "token abc123 and abc123 again; key=zz",
            &["abc123", "", "zz"],
        );
        assert_eq!(got, "token [REDACTED] and [REDACTED] again; key=[REDACTED]");
    }

    #[test]
    fn new_provider_kinds() {
        let spec = |kind: &str| ProviderSpec {
            kind: kind.into(),
            ..ProviderSpec::default()
        };
        assert!(matches!(
            new_provider("x", &spec("bogus")),
            Err(ProviderError::Config(_))
        ));
        assert!(new_provider("x", &spec("script")).is_err());
        assert_eq!(new_provider("cl", &spec("claude")).unwrap().name(), "cl");
        assert_eq!(new_provider("cx", &spec("codex")).unwrap().name(), "cx");
    }

    #[test]
    fn spec_serde_matches_go() {
        let s: ProviderSpec = serde_json::from_str(
            r#"{"kind":"claude","binary":"/x/claude","args":["--a"],"env":{"K":"V"}}"#,
        )
        .unwrap();
        assert_eq!(s.binary, "/x/claude");
        assert_eq!(s.env.get("K").map(String::as_str), Some("V"));
        let s: ProviderSpec = serde_json::from_str(r#"{"kind":"codex"}"#).unwrap();
        assert_eq!(serde_json::to_string(&s).unwrap(), r#"{"kind":"codex"}"#);
    }

    #[test]
    fn endpoint_debug_hides_token() {
        let m = McpEndpoint {
            name: "accord".into(),
            url: "http://127.0.0.1:1/mcp".into(),
            bearer_token: "tok-secret".into(),
        };
        assert!(!format!("{m:?}").contains("tok-secret"));
        let inv = Invocation {
            mcp: m,
            ..Invocation::default()
        };
        assert!(!format!("{inv:?}").contains("tok-secret"));
    }

    #[test]
    fn exit_error_display() {
        let e = ProviderError::Exit {
            code: 2,
            stderr_tail: "line1\nline2".into(),
            message: "bad".into(),
            partial: None,
        };
        assert_eq!(
            e.to_string(),
            "provider: exit code 2: bad (stderr: line1 | line2)"
        );
    }

    #[test]
    fn shell_rules() {
        let inv = Invocation {
            deny_shell: vec!["rm -rf".into(), "git push".into()],
            ..Invocation::default()
        };
        let d = deny_prefixes(&inv);
        assert_eq!(d[0], "rm -rf");
        assert_eq!(d.iter().filter(|p| *p == "git push").count(), 1);
        let t = shell_rules_text(&inv);
        assert!(t.contains("read-only") && t.contains("No network") && t.contains("docker push"));
    }
}
