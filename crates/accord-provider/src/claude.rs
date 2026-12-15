//! Claude Code print mode:
//!
//! ```text
//! claude -p --output-format json (--session-id U | --resume U)
//!   [--model M] [--effort E] --append-system-prompt-file <private 0600 file>
//!   --system-prompt-snapshot off
//!   --permission-mode dontAsk --permission-prompts none
//!   --setting-sources "" --settings '{"disableAllHooks":true}'
//!   --mcp-config <private 0600 file> --strict-mcp-config
//!   --allowedTools T... --disallowedTools T... [cfg.args] [inv.extra_args]
//! ```
//!
//! with the user prompt on stdin. In Claude Code 2.1.346 the options
//! `--mcp-config <configs...>`,
//! `--allowedTools <tools...>` and `--disallowedTools <tools...>` are
//! variadic (so each is followed by another option and never swallows a
//! later argument).
//!
//! Verified end to end against 2.1.346 with a fake Anthropic API
//! (`ANTHROPIC_BASE_URL`) and a fake MCP server, no model calls:
//! - the `--mcp-config` file format
//!   `{"mcpServers":{"accord":{"type":"http","url":…,"headers":{"Authorization":"Bearer …"}}}}`
//!   — the header is sent on every MCP request;
//! - `--strict-mcp-config` loads only that server;
//! - under `--permission-mode dontAsk`, an `mcp__accord__<tool>` call is
//!   denied unless allowed, and both `mcp__accord__*` and `mcp__accord`
//!   allow every tool of the server (we pass `mcp__accord__*`);
//! - MCP tools are deferred behind `ToolSearch` by default; with
//!   `ENABLE_TOOL_SEARCH=false` they are offered to the model directly, so
//!   the child gets that variable (overridable via the provider/invocation
//!   env);
//! - the JSON result object fields used below (`type`, `subtype`,
//!   `is_error`, `result`, `session_id`, `total_cost_usd`, `usage.*`).
//!
//! Permissions: `dontAsk` + "nobody answers prompts" means any tool use not
//! pre-approved by `--allowedTools` is denied, and `--disallowedTools` wins
//! over everything. Bash rules use the prefix form `Bash(<prefix>:*)`.
//!
//! The bearer token is written only to the MCP config file, in a fresh 0700
//! temp directory, mode 0600, deleted when the run ends: it never appears in
//! argv (visible to other users via `ps`) or the child's environment.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::process::{ProcEnd, ProcSpec, build_env, run_process, service_env};
use crate::{
    Access, Invocation, Provider, ProviderError, ProviderSpec, RunResult, deny_prefixes, redact,
    shell_rules_text, validate_mcp,
};

pub(crate) struct ClaudeProvider {
    name: String,
    cfg: ProviderSpec,
}

impl ClaudeProvider {
    pub fn new(name: &str, cfg: ProviderSpec) -> Self {
        ClaudeProvider {
            name: name.to_string(),
            cfg,
        }
    }
}

/// Shell prefixes a read-only persona may always run. (No `find`: it can
/// `-delete` / `-exec`.)
const READ_ONLY_BASH: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "grep",
    "rg",
    "pwd",
    "tree",
    "file",
    "stat",
    "diff",
    "git status",
    "git log",
    "git diff",
    "git show",
    "git ls-files",
    "git rev-parse",
    "git blame",
    "git grep",
    "git cat-file",
];

fn bash_rule(prefix: &str) -> String {
    format!("Bash({prefix}:*)")
}

/// The MCP config JSON for `--mcp-config` (contains the token).
pub(crate) fn mcp_config_json(inv: &Invocation) -> serde_json::Value {
    let mut servers = serde_json::Map::new();
    servers.insert(
        inv.mcp.name.clone(),
        json!({
            "type": "http",
            "url": inv.mcp.url,
            "headers": { "Authorization": format!("Bearer {}", inv.mcp.bearer_token) },
        }),
    );
    json!({ "mcpServers": servers })
}

/// Builds argv (without the binary). `mcp_config` is the config file path.
fn claude_args(
    cfg: &ProviderSpec,
    inv: &Invocation,
    mcp_config: &str,
    system_file: &str,
) -> Vec<String> {
    let mut a: Vec<String> = ["-p", "--output-format", "json"].map(String::from).to_vec();
    if let Some(sid) = inv.session_id.as_deref().filter(|s| !s.is_empty()) {
        a.push(
            if inv.resume {
                "--resume"
            } else {
                "--session-id"
            }
            .into(),
        );
        a.push(sid.into());
    }
    if let Some(m) = inv.model.as_deref().filter(|s| !s.is_empty()) {
        a.extend(["--model".into(), m.into()]);
    }
    if let Some(e) = inv.effort.as_deref().filter(|s| !s.is_empty()) {
        a.extend(["--effort".into(), e.into()]);
    }
    // Rebuild on resume so an older session cannot pin obsolete instructions.
    a.extend(
        [
            "--append-system-prompt-file",
            system_file,
            "--system-prompt-snapshot",
            "off",
            "--setting-sources",
            "",
            "--settings",
            r#"{"disableAllHooks":true}"#,
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
            "--mcp-config",
            mcp_config,
            "--strict-mcp-config",
        ]
        .map(String::from),
    );
    let (allowed, denied) = tool_rules(inv);
    // Variadic options: each is followed by another option, so they never
    // swallow later arguments (the prompt goes on stdin, never as argv).
    a.push("--allowedTools".into());
    a.extend(allowed);
    a.push("--disallowedTools".into());
    a.extend(denied);
    a.extend(cfg.args.iter().cloned());
    a.extend(inv.extra_args.iter().cloned());
    a
}

fn system_prompt(inv: &Invocation) -> String {
    let mut parts = Vec::new();
    let s = inv.system_prompt.trim();
    if !s.is_empty() {
        parts.push(s.to_string());
    }
    parts.push(shell_rules_text(inv));
    parts.join("\n\n")
}

/// Maps access / allow_shell / deny_shell / allow_network to Claude Code
/// permission rules.
pub(crate) fn tool_rules(inv: &Invocation) -> (Vec<String>, Vec<String>) {
    let mut allowed: Vec<String> = ["Read", "Grep", "Glob", "TodoWrite", "ToolSearch"]
        .map(String::from)
        .to_vec();
    allowed.push(format!("mcp__{}__*", inv.mcp.name));
    let mut denied: Vec<String> = Vec::new();
    let edit = ["Edit", "Write", "NotebookEdit"].map(String::from);
    if inv.access == Access::WorkspaceWrite {
        allowed.extend(edit);
    } else {
        denied.extend(edit);
    }
    let mut seen: Vec<&str> = Vec::new();
    for s in READ_ONLY_BASH
        .iter()
        .copied()
        .chain(inv.allow_shell.iter().map(String::as_str))
    {
        let s = s.trim();
        if s.is_empty() || seen.contains(&s) {
            continue;
        }
        seen.push(s);
        allowed.push(bash_rule(s));
    }
    let web = ["WebFetch", "WebSearch"].map(String::from);
    if inv.allow_network {
        allowed.extend(web);
    } else {
        denied.extend(web);
    }
    denied.extend(deny_prefixes(inv).iter().map(|d| bash_rule(d)));
    // The plan's tools: added to the allowed list; its denials win.
    for t in crate::granted_tools(inv) {
        if !t.is_empty() && !allowed.iter().any(|a| a == t) {
            allowed.push(t.to_owned());
        }
    }
    for t in &inv.tools_deny {
        let t = t.trim();
        if t.is_empty() {
            continue;
        }
        allowed.retain(|a| a != t);
        if !denied.iter().any(|d| d == t) {
            denied.push(t.to_owned());
        }
    }
    (allowed, denied)
}

/// The single result object of `--output-format json`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ClaudeJson {
    #[serde(rename = "type")]
    pub kind: String,
    pub subtype: String,
    pub is_error: bool,
    pub result: String,
    pub session_id: String,
    pub total_cost_usd: f64,
    pub errors: Vec<String>,
    pub usage: ClaudeUsage,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ClaudeUsage {
    pub input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub output_tokens: u64,
}

/// Accepts the single result object, tolerating stray non-JSON lines
/// around it (and a stream-json transcript, whose last "result" object is
/// used).
pub(crate) fn parse_claude_json(out: &[u8]) -> Option<ClaudeJson> {
    let out = out.trim_ascii();
    if out.is_empty() {
        return None;
    }
    if let Ok(cj) = serde_json::from_slice::<ClaudeJson>(out)
        && (cj.kind == "result" || !cj.session_id.is_empty() || !cj.result.is_empty())
    {
        return Some(cj);
    }
    out.split(|&b| b == b'\n').rev().find_map(|line| {
        serde_json::from_slice::<ClaudeJson>(line.trim_ascii())
            .ok()
            .filter(|c| c.kind == "result")
    })
}

fn private_input(dir: &Path, name: &str, text: &str) -> Result<String, ProviderError> {
    let path = dir.join(name);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(ProviderError::io("create private Claude input"))?;
    f.write_all(text.as_bytes())
        .map_err(ProviderError::io("write private Claude input"))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| ProviderError::Config("temp path is not UTF-8".into()))
}

#[async_trait::async_trait]
impl Provider for ClaudeProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn run(
        &self,
        inv: Invocation,
        cancel: CancellationToken,
    ) -> Result<RunResult, ProviderError> {
        validate_mcp(&inv.mcp)?;
        // Neither input belongs in argv or the environment. Keep both private
        // until process teardown, including timeout, cancellation and errors.
        let dir = tempfile::Builder::new()
            .prefix("accord-claude-")
            .tempdir()
            .map_err(ProviderError::io("temp dir"))?;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(ProviderError::io("chmod temp dir"))?;
        let cfg_path = private_input(dir.path(), "mcp.json", &mcp_config_json(&inv).to_string())?;
        let system_file = private_input(dir.path(), "system.txt", &system_prompt(&inv))?;
        let defaults = BTreeMap::from([("ENABLE_TOOL_SEARCH".to_string(), "false".to_string())]);
        let env = build_env(
            &self.cfg.kind,
            service_env(),
            &[&defaults, &self.cfg.env, &inv.env],
        );
        let token = inv.mcp.bearer_token.clone();
        let mut spec = ProcSpec::new(
            &self.cfg.binary,
            claude_args(&self.cfg, &inv, &cfg_path, &system_file),
            &inv.work_dir,
            env,
        );
        spec.stdin = inv.prompt.clone().into_bytes();
        spec.log_path = inv.log_path.clone();
        spec.timeout = inv.timeout;
        spec.secrets = vec![token.clone()];
        let (pr, end) = run_process(spec, &cancel).await?;

        let mut res = RunResult {
            session_id: inv.session_id.clone().filter(|s| !s.is_empty()),
            duration: pr.duration,
            exit_code: pr.exit_code,
            ..RunResult::default()
        };
        let cj = parse_claude_json(&pr.stdout);
        if let Some(cj) = &cj {
            if !cj.session_id.is_empty() {
                res.session_id = Some(cj.session_id.clone());
            }
            res.final_message = redact(&cj.result, &[&token]);
            res.cost_usd = cj.total_cost_usd;
            res.input_tokens = cj.usage.input_tokens
                + cj.usage.cache_creation_input_tokens
                + cj.usage.cache_read_input_tokens;
            res.output_tokens = cj.usage.output_tokens;
        }
        let partial = Some(Box::new(res.clone()));
        match end {
            ProcEnd::Cancelled => return Err(ProviderError::Cancelled { partial }),
            ProcEnd::TimedOut => {
                return Err(ProviderError::Timeout {
                    after: inv.timeout,
                    partial,
                });
            }
            ProcEnd::Exited => {}
        }
        let stderr_tail = redact(&pr.stderr_tail(), &[&token]);
        match cj {
            None if pr.exit_code != 0 => Err(ProviderError::Exit {
                code: pr.exit_code,
                message: crate::isolation_flag_hint(
                    &stderr_tail,
                    "Claude Code",
                    &[
                        "--setting-sources",
                        "--settings",
                        "--strict-mcp-config",
                        "--append-system-prompt-file",
                        "--system-prompt-snapshot",
                    ],
                )
                .unwrap_or_default(),
                stderr_tail,
                partial,
            }),
            Some(cj) if cj.is_error || pr.exit_code != 0 => {
                let message = if cj.result.is_empty() {
                    std::iter::once(cj.subtype.clone())
                        .chain(cj.errors.iter().cloned())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(": ")
                } else {
                    cj.result.clone()
                };
                Err(ProviderError::Exit {
                    code: pr.exit_code,
                    stderr_tail,
                    message: redact(&message, &[&token]),
                    partial,
                })
            }
            // Exit 0 without a parseable result object: the attempt's outcome
            // is decided by the reports the worker submitted, not by this.
            _ => Ok(res),
        }
    }
}
