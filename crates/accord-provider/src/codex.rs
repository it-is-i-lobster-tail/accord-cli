//! Codex non-interactive mode. New session:
//!
//! ```text
//! codex exec --ignore-user-config --ignore-rules --color never -s <sandbox> --skip-git-repo-check -C <dir>
//!   -c sandbox_mode="<sandbox>" -c approval_policy="never"
//!   [-c sandbox_workspace_write.network_access=true|false] [-c web_search="live"]
//!   [-m M] [-c model_reasoning_effort="E"]
//!   -c mcp_servers.<name>.url="<url>"
//!   -c mcp_servers.<name>.bearer_token_env_var="ACCORD_MCP_TOKEN"
//!   -c mcp_servers.<name>.default_tools_approval_mode="approve"
//!   [resume <session-id>] --json -o <file> [cfg.args] [inv.extra_args] -
//! ```
//!
//! with the token in the child's environment as `ACCORD_MCP_TOKEN` (never in
//! argv) and the prompt on stdin.
//!
//! Verified against `codex exec --help` / `codex exec resume --help` of
//! codex-cli 0.177.4: exec, resume, --json, --color, -s/--sandbox
//! {read-only,workspace-write}, -C/--cd, --skip-git-repo-check, -m, -c,
//! -o/--output-last-message, "-" = prompt on stdin. `resume` itself takes
//! -c, -m, --json, -o, --skip-git-repo-check but has no -s/-C: they are given
//! before `resume` (clap accepts that; whether resume honours them is
//! UNVERIFIED, hence the redundant -c sandbox_mode and the process working
//! directory).
//!
//! Verified against codex-cli 0.177.4 without model calls:
//! - `-c mcp_servers.accord.url=…` + `-c mcp_servers.accord.bearer_token_env_var=…`
//!   is read as a streamable-HTTP server with bearer-token auth
//!   (`codex mcp get accord --json`, `codex mcp list`); `codex mcp add
//!   --url … --bearer-token-env-var …` writes exactly these keys.
//! - `mcp_servers.<name>.default_tools_approval_mode` exists and accepts
//!   `auto|prompt|writes|approve` (config load rejects other values).
//!   UNVERIFIED: that `approve` auto-approves every tool call of the server
//!   under approval_policy="never" (from the name only).
//! - sandbox_mode, approval_policy and sandbox_workspace_write.network_access
//!   change the model-visible permissions text as expected
//!   (`codex debug prompt-input`).
//! - web_search accepts `disabled|cached|indexed|live` (config load rejects
//!   other values). UNVERIFIED: that "live" enables live search for exec.
//! - model_reasoning_effort is named in `codex exec --help` (under
//!   --remote). UNVERIFIED: its accepted values (any string is accepted at
//!   load time).
//!
//! UNVERIFIED (event names exist in the binary; field layout from memory):
//! the JSONL stream — {"type":"thread.started","thread_id"},
//! {"type":"item.completed","item":{"type":"agent_message","text"}},
//! {"type":"turn.completed","usage":{"input_tokens","cached_input_tokens",
//! "output_tokens"}}, {"type":"turn.failed","error":{"message"}},
//! {"type":"error","message"}.
//!
//! Worker launches skip the owner's config.toml and execpolicy rules on
//! both new and resumed sessions. Disable automatic app, plugin, hook and
//! skill MCP installation features. CODEX_HOME still supplies login and
//! session storage. Explicit provider arguments are operator-controlled.
//!
//! Differences from Claude: Codex cannot choose the session ID of a new
//! session (`RunResult::session_id` is the thread_id it assigns;
//! `Invocation::session_id` is ignored unless resuming) and has no
//! per-command shell allowlist. Role restrictions are expressed through the
//! sandbox mode (read-only vs workspace-write confined to the work dir),
//! network off unless allow_network, and the shell policy prepended to the
//! prompt. Codex reports no USD cost: cost_usd stays 0. There is no
//! appended-system-prompt flag, so the system prompt is prefixed to the
//! prompt.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::process::{ProcEnd, ProcSpec, build_env, run_process, service_env};
use crate::{
    Access, Invocation, MCP_TOKEN_ENV, Provider, ProviderError, ProviderSpec, RunResult, redact,
    shell_rules_text, validate_mcp,
};

pub(crate) struct CodexProvider {
    name: String,
    cfg: ProviderSpec,
}

impl CodexProvider {
    pub fn new(name: &str, cfg: ProviderSpec) -> Self {
        CodexProvider {
            name: name.to_string(),
            cfg,
        }
    }
}

fn sandbox(a: Access) -> &'static str {
    match a {
        Access::WorkspaceWrite => "workspace-write",
        Access::ReadOnly => "read-only",
    }
}

/// A TOML basic string (`-c` values are parsed as TOML).
fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Builds argv (without the binary). `last_msg` is the -o path.
pub(crate) fn codex_args(cfg: &ProviderSpec, inv: &Invocation, last_msg: &str) -> Vec<String> {
    let sb = sandbox(inv.access);
    let mut a: Vec<String> = [
        "exec",
        "--ignore-user-config",
        "--ignore-rules",
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "hooks",
        "--disable",
        "skill_mcp_dependency_install",
        "--color",
        "never",
        "-s",
        sb,
        "--skip-git-repo-check",
    ]
    .map(String::from)
    .to_vec();
    if !inv.work_dir.as_os_str().is_empty() {
        a.push("-C".into());
        a.push(inv.work_dir.to_string_lossy().into_owned());
    }
    let mut c = |kv: String| {
        a.push("-c".into());
        a.push(kv);
    };
    c(format!("sandbox_mode={}", toml_string(sb)));
    c(format!("approval_policy={}", toml_string("never")));
    if inv.access == Access::WorkspaceWrite {
        c(format!(
            "sandbox_workspace_write.network_access={}",
            inv.allow_network
        ));
    }
    let web_search = if inv.allow_network {
        "live"
    } else {
        "disabled"
    };
    c(format!("web_search={}", toml_string(web_search)));
    if let Some(e) = inv.effort.as_deref().filter(|s| !s.is_empty()) {
        c(format!("model_reasoning_effort={}", toml_string(e)));
    }
    let srv = format!("mcp_servers.{}", inv.mcp.name);
    c(format!("{srv}.url={}", toml_string(&inv.mcp.url)));
    c(format!(
        "{srv}.bearer_token_env_var={}",
        toml_string(MCP_TOKEN_ENV)
    ));
    c(format!(
        "{srv}.default_tools_approval_mode={}",
        toml_string("approve")
    ));
    if let Some(m) = inv.model.as_deref().filter(|s| !s.is_empty()) {
        a.extend(["-m".into(), m.into()]);
    }
    if inv.resume
        && let Some(sid) = inv.session_id.as_deref().filter(|s| !s.is_empty())
    {
        a.extend(["resume".into(), sid.into()]);
    }
    a.extend(["--json".into(), "-o".into(), last_msg.into()]);
    a.extend(cfg.args.iter().cloned());
    a.extend(inv.extra_args.iter().cloned());
    a.push("-".into());
    a
}

pub(crate) fn codex_prompt(inv: &Invocation) -> String {
    let mut b = String::new();
    let s = inv.system_prompt.trim();
    if !s.is_empty() {
        b.push_str(s);
        b.push_str("\n\n");
    }
    b.push_str(&shell_rules_text(inv));
    b.push_str(&crate::tool_policy_text(inv));
    b.push_str("\n---\n\n");
    b.push_str(&inv.prompt);
    b
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CodexEvent {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    message: String,
    item: Option<CodexItem>,
    usage: Option<CodexUsage>,
    error: Option<CodexErr>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CodexItem {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CodexUsage {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CodexErr {
    message: String,
}

/// State accumulated from the JSONL events.
#[derive(Debug, Default)]
pub(crate) struct CodexStream {
    pub thread_id: String,
    pub last_message: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub err_msg: String,
    pub turn_failed: bool,
}

impl CodexStream {
    fn attach(spec: &mut ProcSpec) -> Arc<Mutex<Self>> {
        let stream = Arc::new(Mutex::new(Self::default()));
        let sink = stream.clone();
        spec.capture_stdout = false;
        spec.on_line = Some(Box::new(move |b| {
            sink.lock().unwrap_or_else(|e| e.into_inner()).line(b)
        }));
        stream
    }

    pub fn line(&mut self, b: &[u8]) {
        let b = b.trim_ascii();
        if !b.starts_with(b"{") {
            return;
        }
        let Ok(ev) = serde_json::from_slice::<CodexEvent>(b) else {
            return;
        };
        match ev.kind.as_str() {
            "thread.started" if !ev.thread_id.is_empty() => self.thread_id = ev.thread_id,
            "item.completed" => {
                if let Some(item) = ev.item.filter(|i| i.kind == "agent_message") {
                    self.last_message = item.text;
                }
            }
            "turn.completed" => {
                if let Some(u) = ev.usage {
                    // input_tokens already includes cached_input_tokens in
                    // Codex's accounting; cached is informational.
                    self.input_tokens += u.input_tokens;
                    self.output_tokens += u.output_tokens;
                }
            }
            "turn.failed" => {
                self.turn_failed = true;
                if let Some(e) = ev.error.filter(|e| !e.message.is_empty()) {
                    self.err_msg = e.message;
                }
            }
            "error" if !ev.message.is_empty() => self.err_msg = ev.message,
            _ => {}
        }
    }
}

#[async_trait::async_trait]
impl Provider for CodexProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn run(
        &self,
        inv: Invocation,
        cancel: CancellationToken,
    ) -> Result<RunResult, ProviderError> {
        validate_mcp(&inv.mcp)?;
        let tmp = tempfile::Builder::new()
            .prefix("accord-codex-")
            .tempdir()
            .map_err(ProviderError::io("temp dir"))?;
        let last_msg = tmp.path().join("last-message.txt");
        let last_msg_s = last_msg
            .to_str()
            .ok_or_else(|| ProviderError::Config("temp path is not UTF-8".into()))?;
        let token = inv.mcp.bearer_token.clone();
        let token_env = BTreeMap::from([(MCP_TOKEN_ENV.to_string(), token.clone())]);
        let env = build_env(
            &self.cfg.kind,
            service_env(),
            &[&self.cfg.env, &inv.env, &token_env],
        );

        let mut spec = ProcSpec::new(
            &self.cfg.binary,
            codex_args(&self.cfg, &inv, last_msg_s),
            &inv.work_dir,
            env,
        );
        spec.stdin = codex_prompt(&inv).into_bytes();
        spec.log_path = inv.log_path.clone();
        spec.timeout = inv.timeout;
        spec.secrets = vec![token.clone()];
        let stream = CodexStream::attach(&mut spec);
        let (pr, end) = run_process(spec, &cancel).await?;

        let st = std::mem::take(&mut *stream.lock().unwrap_or_else(|e| e.into_inner()));
        let mut final_message = st.last_message;
        if let Ok(b) = std::fs::read_to_string(&last_msg)
            && !b.trim().is_empty()
        {
            final_message = b;
        }
        let mut res = RunResult {
            session_id: Some(st.thread_id).filter(|s| !s.is_empty()),
            final_message: redact(&final_message, &[&token]),
            input_tokens: st.input_tokens,
            output_tokens: st.output_tokens,
            duration: pr.duration,
            exit_code: pr.exit_code,
            ..RunResult::default()
        };
        if res.session_id.is_none() && inv.resume {
            res.session_id = inv.session_id.clone().filter(|s| !s.is_empty());
        }
        let partial = Some(Box::new(res.clone()));
        match end {
            ProcEnd::Cancelled => Err(ProviderError::Cancelled { partial }),
            ProcEnd::TimedOut => Err(ProviderError::Timeout {
                after: inv.timeout,
                partial,
            }),
            ProcEnd::Exited if pr.exit_code != 0 || st.turn_failed => {
                let stderr_tail = redact(&pr.stderr_tail(), &[&token]);
                let message = crate::isolation_flag_hint(
                    &stderr_tail,
                    "Codex CLI",
                    &[
                        "--ignore-user-config",
                        "--ignore-rules",
                        "--disable",
                        "apps",
                        "plugins",
                        "hooks",
                        "skill_mcp_dependency_install",
                    ],
                )
                .unwrap_or_else(|| redact(&st.err_msg, &[&token]));
                Err(ProviderError::Exit {
                    code: pr.exit_code,
                    stderr_tail,
                    message,
                    partial,
                })
            }
            ProcEnd::Exited => Ok(res),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_strings() {
        assert_eq!(toml_string("a\"b\\c\n"), r#""a\"b\\c\n""#);
        assert_eq!(
            toml_string("http://127.0.0.1:1/mcp"),
            r#""http://127.0.0.1:1/mcp""#
        );
    }

    #[test]
    fn stream_parsing() {
        let mut s = CodexStream::default();
        for l in [
            r#"{"type":"thread.started","thread_id":"thread-123"}"#,
            r#"not json"#,
            r#"{"type":"item.completed","item":{"id":"i0","type":"reasoning","text":"thinking"}}"#,
            r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"hello"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":50}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":2}}"#,
            r#"{"type":"error","message":"reconnecting"}"#,
        ] {
            s.line(l.as_bytes());
        }
        assert_eq!(s.thread_id, "thread-123");
        assert_eq!(s.last_message, "hello");
        assert_eq!((s.input_tokens, s.output_tokens), (1001, 52));
        assert_eq!(s.err_msg, "reconnecting");
        assert!(!s.turn_failed);
        s.line(br#"{"type":"turn.failed","error":{"message":"rate limited"}}"#);
        assert!(s.turn_failed);
        assert_eq!(s.err_msg, "rate limited");
    }

    #[tokio::test]
    async fn large_stream_reaches_the_parser_without_buffered_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
            printf '%s\n' '{"type":"thread.started","thread_id":"session"}'
            /bin/dd if=/dev/zero bs=65536 count=1040 2>/dev/null || exit 1
            printf '\n%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"last"}}'
            printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":12,"output_tokens":5}}'
            printf '%s' '{"type":"turn.failed","error":{"message":"stream error"}}'
            printf 'diagnostic' >&2
        "#;
        let mut spec = ProcSpec::new(
            "/bin/sh",
            vec!["-c".into(), script.into()],
            dir.path(),
            BTreeMap::new(),
        );
        let log = dir.path().join("stream.log");
        spec.log_path = log.clone();
        let stream = CodexStream::attach(&mut spec);
        let (result, end) = run_process(spec, &CancellationToken::new()).await.unwrap();
        assert_eq!(end, ProcEnd::Exited);
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout.capacity(), 0);
        assert!(!result.truncated);
        assert_eq!(result.stderr_tail(), "diagnostic");
        let s = stream.lock().unwrap();
        assert_eq!(s.thread_id, "session");
        assert_eq!(s.last_message, "last");
        assert_eq!((s.input_tokens, s.output_tokens), (12, 5));
        assert!(s.turn_failed);
        assert_eq!(s.err_msg, "stream error");
        let bytes = std::fs::read_to_string(log).unwrap();
        assert!(bytes.len() <= crate::process::MAX_LOG_BYTES);
        assert!(bytes.contains("bytes omitted by Accord"));
        assert!(bytes.contains("stream error"));
    }
}
