//! Script workers: deterministic workers for tests and demos, and an
//! extension point for other CLIs.
//!
//! Runs `binary args... extra_args...` in the work dir with
//! `ACCORD_PROVIDER=<name>`, `ACCORD_MCP_URL` and `ACCORD_MCP_TOKEN` in the
//! (scrubbed) environment and the invocation — without its env and without
//! the token — as JSON on stdin (see [`ScriptInput`]). A script reports to
//! Accord by calling its MCP tools with that token. stdout may be the
//! envelope [`ScriptEnvelope`] (a JSON object with a `final` key) or free
//! text, which then is the final message.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::process::{ProcEnd, ProcSpec, build_env, run_process, service_env};
use crate::{
    Access, Invocation, MCP_TOKEN_ENV, MCP_URL_ENV, Provider, ProviderError, ProviderSpec,
    RunResult, redact,
};

pub(crate) struct ScriptProvider {
    name: String,
    cfg: ProviderSpec,
}

impl ScriptProvider {
    pub fn new(name: &str, cfg: ProviderSpec) -> Self {
        ScriptProvider {
            name: name.to_string(),
            cfg,
        }
    }
}

/// The stdout format of a script worker.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScriptEnvelope {
    #[serde(default)]
    pub session_id: String,
    /// Required for stdout to count as an envelope.
    pub r#final: Option<String>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

/// What a script receives on stdin.
#[derive(Debug, Serialize)]
struct ScriptInput<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    resume: bool,
    work_dir: &'a Path,
    prompt: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    system_prompt: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'a str>,
    access: Access,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    allow_network: bool,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    allow_shell: &'a [String],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    deny_shell: &'a [String],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools: &'a [String],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools_deny: &'a [String],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    extra_args: &'a [String],
    mcp: ScriptMcp<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_path: Option<&'a Path>,
    /// 0: no timeout.
    timeout_ms: u64,
}

#[derive(Debug, Serialize)]
struct ScriptMcp<'a> {
    name: &'a str,
    url: &'a str,
}

fn script_input(inv: &Invocation) -> ScriptInput<'_> {
    ScriptInput {
        session_id: inv.session_id.as_deref(),
        resume: inv.resume,
        work_dir: &inv.work_dir,
        prompt: &inv.prompt,
        system_prompt: &inv.system_prompt,
        model: inv.model.as_deref(),
        effort: inv.effort.as_deref(),
        access: inv.access,
        allow_network: inv.allow_network,
        allow_shell: &inv.allow_shell,
        deny_shell: &inv.deny_shell,
        tools: &inv.tools,
        tools_deny: &inv.tools_deny,
        extra_args: &inv.extra_args,
        mcp: ScriptMcp {
            name: &inv.mcp.name,
            url: &inv.mcp.url,
        },
        log_path: Some(inv.log_path.as_path()).filter(|p| !p.as_os_str().is_empty()),
        timeout_ms: u64::try_from(inv.timeout.as_millis()).unwrap_or(u64::MAX),
    }
}

#[async_trait::async_trait]
impl Provider for ScriptProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn run(
        &self,
        inv: Invocation,
        cancel: CancellationToken,
    ) -> Result<RunResult, ProviderError> {
        let input = serde_json::to_vec(&script_input(&inv))
            .map_err(|e| ProviderError::Config(format!("encode invocation: {e}")))?;
        let token = inv.mcp.bearer_token.clone();
        let ours = BTreeMap::from([
            ("ACCORD_PROVIDER".to_string(), self.name.clone()),
            (MCP_URL_ENV.to_string(), inv.mcp.url.clone()),
            (MCP_TOKEN_ENV.to_string(), token.clone()),
        ]);
        let env = build_env(
            &self.cfg.kind,
            service_env(),
            &[&self.cfg.env, &inv.env, &ours],
        );
        let args = self
            .cfg
            .args
            .iter()
            .chain(inv.extra_args.iter())
            .cloned()
            .collect();
        let mut spec = ProcSpec::new(&self.cfg.binary, args, &inv.work_dir, env);
        spec.stdin = input;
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
        let out = pr.stdout.trim_ascii();
        let envelope = out
            .starts_with(b"{")
            .then(|| serde_json::from_slice::<ScriptEnvelope>(out).ok())
            .flatten()
            .filter(|e| e.r#final.is_some());
        match envelope {
            Some(env) => {
                res.final_message = env.r#final.unwrap_or_default();
                if !env.session_id.is_empty() {
                    res.session_id = Some(env.session_id);
                }
                res.cost_usd = env.cost_usd;
                res.input_tokens = env.input_tokens;
                res.output_tokens = env.output_tokens;
            }
            None => res.final_message = String::from_utf8_lossy(out).into_owned(),
        }
        res.final_message = redact(&res.final_message, &[&token]);
        let partial = Some(Box::new(res.clone()));
        match end {
            ProcEnd::Cancelled => Err(ProviderError::Cancelled { partial }),
            ProcEnd::TimedOut => Err(ProviderError::Timeout {
                after: inv.timeout,
                partial,
            }),
            ProcEnd::Exited if pr.exit_code != 0 => Err(ProviderError::Exit {
                code: pr.exit_code,
                stderr_tail: redact(&pr.stderr_tail(), &[&token]),
                message: String::new(),
                partial,
            }),
            ProcEnd::Exited => Ok(res),
        }
    }
}
