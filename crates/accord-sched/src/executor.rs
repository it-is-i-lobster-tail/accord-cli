//! The executor, one per claimed attempt: context →
//! workspace → prompt → launch → outcome from what the worker reported.

use std::path::{Path, PathBuf};

use accord_core::config::ProviderConfig;
use accord_core::record::ArtifactRef;
use accord_core::service::PutArtifactRequest;
use accord_core::{Code, Identity, Revision, ids};
use accord_engine::{AttemptOutcome, Engine, OutcomeKind};
use accord_provider::{Invocation, McpEndpoint, ProviderError, RunResult, redact};
use tokio_util::sync::CancellationToken;

use crate::claim::Claimed;
use crate::context::{
    JobContext, NO_RESULT_PREFIX, TIMEOUT_PREFIX, prior_feedback, resolve_subjects,
};
use crate::workspace::{InspectorState, Layout, Workspace, cleanup, prepare};
use crate::{MAX_LOG_BYTES, Scheduler, blocking, prompts, tools};

/// Everything needed to launch the worker, computed on the blocking pool.
struct Launch {
    system: String,
    prompt: String,
    ws: Workspace,
    objective_id: String,
    provider: String,
    pcfg: ProviderConfig,
    model: String,
    effort: String,
    extra_args: Vec<String>,
    tools: Vec<String>,
    tools_deny: Vec<String>,
    allow_network: bool,
    job_timeout: std::time::Duration,
    /// The assignment's current session (resume when it equals the
    /// attempt's).
    asg_session: String,
}

enum Prep {
    /// Decided without launching.
    Done(OutcomeKind, &'static str, String),
    Launch(Box<Launch>),
}

fn done(kind: OutcomeKind, code: &'static str, msg: impl Into<String>) -> Prep {
    Prep::Done(kind, code, msg.into())
}

/// Steps 1–3: context, workspace, prompt.
fn prepare_attempt(
    eng: &Engine,
    layout: &Layout,
    insp: &InspectorState,
    c: &ClaimedInfo,
    redact_tok: &dyn Fn(&str) -> String,
) -> Prep {
    let persona = c.job.kind.persona();
    // 1. Context.
    let board = match eng.board(&c.job.objective_id) {
        Ok(b) => b,
        Err(e) => return done(OutcomeKind::Retry, "", format!("load board: {e}")),
    };
    if let Err(e) = eng.authorized_repository(&c.job.objective_id) {
        return done(OutcomeKind::Failed, e.code.as_str(), e.message);
    }
    let cfg = eng
        .objective_config(&c.job.objective_id)
        .unwrap_or_else(|_| c.cfg.clone());
    let asg = board
        .assignment(&c.asg.id)
        .cloned()
        .unwrap_or_else(|| c.asg.clone());
    let Some(profile) = cfg.profiles.get(&asg.profile).cloned() else {
        return done(
            OutcomeKind::Failed,
            "",
            "assigned profile unavailable; reassign this job",
        );
    };
    if (
        profile.provider.as_str(),
        profile.model.as_str(),
        profile.effort.as_str(),
    ) != (
        asg.provider.as_str(),
        asg.model.as_str(),
        asg.effort.as_str(),
    ) {
        return done(
            OutcomeKind::Failed,
            "",
            "assigned provider, model or effort changed; restore configuration or reassign",
        );
    }
    let fingerprint = eng.query(|tx| Ok(tx.get_meta(&format!("engine.launch.{}", asg.id))?));
    match fingerprint {
        Ok(Some(expected))
            if accord_engine::persona::launch_fingerprint(&cfg, &asg.profile).as_ref()
                != Ok(&expected) =>
        {
            return done(
                OutcomeKind::Failed,
                "",
                "provider launch configuration changed; restore configuration or reassign",
            );
        }
        Err(e) => {
            return done(
                OutcomeKind::Retry,
                "",
                format!("check assigned provider: {e}"),
            );
        }
        _ => {}
    }
    let subjects = match resolve_subjects(&board, &c.job, &asg) {
        Ok(s) => s,
        // The job no longer matches the board (e.g. the subject moved on):
        // let the engine decide whether it is still needed.
        Err(e) => {
            return done(
                OutcomeKind::Rejected,
                Code::Gate.as_str(),
                format!("job subject not actionable: {}", e.message),
            );
        }
    };
    if let Err(e) = accord_engine::permission::check_checker_job(&board, &cfg, &c.job, &asg) {
        return done(OutcomeKind::Failed, e.code.as_str(), e.message);
    }
    let feedback = prior_feedback(&board, &c.job, &c.attempt);
    let config_dir = eng.plan_snapshot().ok().and_then(|s| s.config_dir);
    let extras = match crate::planned::plan_extras(eng, &board, &c.job, config_dir.as_deref()) {
        Ok(x) => x,
        Err(e) => return done(OutcomeKind::Failed, "", e),
    };
    let hashes: std::collections::BTreeMap<_, _> = extras
        .skills
        .iter()
        .map(|(name, content)| (name.clone(), ids::sha256_hex(content)))
        .collect();
    if !hashes.is_empty() {
        let key = format!("engine.skills.{}", c.attempt.id);
        if let Err(e) =
            eng.exec(|tx| Ok(tx.set_meta(&key, &serde_json::json!(hashes).to_string())?))
        {
            return done(OutcomeKind::Retry, "", format!("record skill hashes: {e}"));
        }
    }
    let lookup = |id: &str, rev: i64| -> Option<Revision> {
        eng.query(|tx| Ok(tx.get_revision(id, rev)?)).ok()
    };
    let mut jc = JobContext {
        job: c.job.clone(),
        asg,
        cfg,
        persona,
        board,
        task: subjects.task,
        baseline: subjects.baseline,
        plan: subjects.plan,
        candidate: subjects.candidate,
        output: subjects.output,
        feedback,
        lookup: &lookup,
        ws: Workspace::default(),
        extras,
    };
    // 2. Workspace.
    match prepare(layout, insp, &jc) {
        Ok(ws) => jc.ws = ws,
        Err(e) => {
            return done(
                OutcomeKind::Retry,
                "",
                redact_tok(&format!("prepare workspace: {e}")),
            );
        }
    }
    // 3. Prompt.
    let (system, prompt) = prompts::build(&jc);
    let provider = jc.asg.provider.clone();
    let Some(pcfg) = jc.cfg.providers.get(&provider).cloned() else {
        cleanup(eng, layout, &jc.job.objective_id, &jc.ws);
        return done(
            OutcomeKind::Failed,
            "",
            format!("provider {provider:?} is not configured"),
        );
    };
    Prep::Launch(Box::new(Launch {
        system,
        prompt,
        objective_id: jc.job.objective_id.clone(),
        provider,
        pcfg,
        model: jc.asg.model.clone(),
        effort: jc.asg.effort.clone(),
        extra_args: profile.args.clone(),
        tools: jc.extras.tools.clone(),
        tools_deny: jc.extras.tools_deny.clone(),
        job_timeout: jc.cfg.limits.job_timeout.to_std(),
        asg_session: jc.asg.session_id.clone(),
        allow_network: jc.extras.network,
        ws: jc.ws,
    }))
}

/// The parts of a claim the blocking preparation needs (no token).
struct ClaimedInfo {
    job: accord_core::Job,
    attempt: accord_core::Attempt,
    asg: accord_core::Assignment,
    cfg: accord_core::Config,
}

fn none_if_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

fn run_parts(r: &Result<RunResult, ProviderError>) -> Option<&RunResult> {
    match r {
        Ok(r) => Some(r),
        Err(e) => e.partial(),
    }
}

impl Scheduler {
    /// Runs one claimed attempt end to end and returns its outcome, or
    /// `None` when `cancel` fired (shutdown or lost lease): the attempt is
    /// then left running for recovery.
    pub(crate) async fn execute(
        &self,
        c: &Claimed,
        cancel: &CancellationToken,
    ) -> Option<AttemptOutcome> {
        let token = c.token.clone();
        let red = move |s: &str| redact(s, &[token.as_str()]);
        // Until a worker actually runs, report the assignment's existing
        // session: a fresh ID that was never used must not be resumed.
        let mut out = AttemptOutcome::new(&c.attempt.id, OutcomeKind::Retry);
        out.session_id.clone_from(&c.asg.session_id);
        let finish = |mut out: AttemptOutcome, kind: OutcomeKind, code: &str, msg: String| {
            if cancel.is_cancelled() {
                return None;
            }
            out.kind = kind;
            out.error_code = code.to_owned();
            out.error = msg;
            Some(out)
        };

        let info = ClaimedInfo {
            job: c.job.clone(),
            attempt: c.attempt.clone(),
            asg: c.asg.clone(),
            cfg: c.cfg.clone(),
        };
        let (eng, layout, insp) = (self.engine.clone(), self.layout.clone(), self.insp.clone());
        let red2 = red.clone();
        let prep = blocking(move || Ok(prepare_attempt(&eng, &layout, &insp, &info, &red2))).await;
        let l = match prep {
            Err(e) => return finish(out, OutcomeKind::Retry, "", format!("prepare: {e}")),
            Ok(Prep::Done(kind, code, msg)) => return finish(out, kind, code, msg),
            Ok(Prep::Launch(l)) => l,
        };
        if cancel.is_cancelled() {
            self.cleanup_async(&l).await;
            return None;
        }

        // 4. Launch. Setup and retries are separate opportunities for the
        // local operator to revoke access or for a checkout to be replaced.
        let check_launch = || {
            let repo = self.engine.authorized_repository(&l.objective_id)?;
            self.layout.require_checkout(&repo, &l.ws.dir)
        };
        let prov = match (self.providers)(&l.provider, &l.pcfg) {
            Ok(p) => p,
            Err(e) => {
                self.cleanup_async(&l).await;
                let msg = red(&format!("provider {:?}: {e}", l.provider));
                return finish(out, OutcomeKind::Failed, "", msg);
            }
        };
        let log_path = self.layout.logs_dir().join(format!("{}.log", c.attempt.id));
        prepare_log(&log_path).await;
        let started = std::time::Instant::now();
        if let Err(e) = check_launch() {
            return finish(out, OutcomeKind::Failed, e.code.as_str(), e.message);
        }
        if let Err(message) = accord_provider::run_setup(
            &l.ws.dir,
            &log_path.with_extension("pgid"),
            &l.ws.setup,
            &l.ws.env,
            l.job_timeout,
            cancel,
        )
        .await
        {
            self.cleanup_async(&l).await;
            return finish(out, OutcomeKind::Retry, "", message);
        }
        let mut inv = Invocation {
            session_id: Some(c.attempt.session_id.clone()),
            resume: !l.asg_session.is_empty() && l.asg_session == c.attempt.session_id,
            work_dir: l.ws.dir.clone(),
            prompt: l.prompt.clone(),
            system_prompt: l.system.clone(),
            model: none_if_empty(l.model.clone()),
            effort: none_if_empty(l.effort.clone()),
            access: l.ws.access,
            allow_network: l.allow_network,
            allow_shell: l.ws.allow_shell.clone(),
            deny_shell: Vec::new(),
            tools: l.tools.clone(),
            tools_deny: l.tools_deny.clone(),
            extra_args: l.extra_args.clone(),
            env: l.ws.env.clone(),
            mcp: McpEndpoint {
                name: tools::SERVER_NAME.to_owned(),
                url: self.mcp_url.clone(),
                bearer_token: c.token.clone(),
            },
            log_path: log_path.clone(),
            timeout: l
                .job_timeout
                .saturating_sub(started.elapsed())
                .max(std::time::Duration::from_millis(1)),
        };
        if let Err(e) = check_launch() {
            return finish(out, OutcomeKind::Failed, e.code.as_str(), e.message);
        }
        let mut res = prov.run(inv.clone(), cancel.clone()).await;
        let mut cost = run_parts(&res).map_or(0.0, |r| r.cost_usd);
        let failed_resume = matches!(&res,
            Err(ProviderError::Exit { partial, message, stderr_tail, .. })
                if partial.as_ref().is_none_or(|p| (p.final_message.trim().is_empty()
                    || (p.final_message.trim() == message.trim() && resume_unavailable(message)))
                    && p.output_tokens == 0 && p.input_tokens == 0 && p.cost_usd == 0.0)
                    && [message, stderr_tail].iter().any(|text| resume_unavailable(text)));
        if inv.resume
            && failed_resume
            && !cancel.is_cancelled()
            && self
                .engine
                .attempt_can_relaunch(&c.attempt.id)
                .unwrap_or(false)
            && !cancel.is_cancelled()
        {
            // The session could not be resumed (expired, or a provider that
            // assigns its own IDs): start a fresh session once.
            tracing::warn!(attempt = %c.attempt.id, session = ?inv.session_id,
                "resume failed; retrying with a fresh session");
            inv.resume = false;
            inv.session_id = Some(ids::new_uuid());

            inv.timeout = l
                .job_timeout
                .saturating_sub(started.elapsed())
                .max(std::time::Duration::from_millis(1));
            if let Err(e) = check_launch() {
                return finish(out, OutcomeKind::Failed, e.code.as_str(), e.message);
            }
            res = prov.run(inv.clone(), cancel.clone()).await;
            cost += run_parts(&res).map_or(0.0, |r| r.cost_usd);
        }
        if cancel.is_cancelled() {
            self.cleanup_async(&l).await;
            return None;
        }
        out.cost_usd = cost;
        out.session_id = run_parts(&res)
            .and_then(|r| r.session_id.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| inv.session_id.clone())
            .unwrap_or_default();

        // 5. Outcome, from what the worker reported.
        let eng = self.engine.clone();
        let (attempt_id, token) = (c.attempt.id.clone(), c.token.clone());
        let (layout, objective, ws) = (self.layout.clone(), l.objective_id.clone(), l.ws.clone());
        let after = blocking(move || {
            cleanup(&eng, &layout, &objective, &ws);
            let log = store_log(&eng, &log_path, &attempt_id, &token);
            Ok((log, eng.attempt_terminal(&attempt_id)?))
        })
        .await;
        let (log, terminal) = match after {
            Ok(v) => v,
            Err(e) => {
                return finish(
                    out,
                    OutcomeKind::Retry,
                    "",
                    red(&format!("read outcome: {e}")),
                );
            }
        };
        out.log = log;
        if let Some(req) = terminal {
            tracing::info!(attempt = %c.attempt.id, request = %req, exit_ok = res.is_ok(),
                "terminal report accepted");
            return finish(out, OutcomeKind::Succeeded, "", String::new());
        }
        let tool = tools::terminal_names(c.job.kind);
        let (kind, msg) = match &res {
            Ok(r) => (
                OutcomeKind::Retry,
                format!(
                    "{NO_RESULT_PREFIX}{tool} (process exited with code {})",
                    r.exit_code
                ),
            ),
            Err(e @ ProviderError::BinaryMissing { .. }) | Err(e @ ProviderError::Config(_)) => {
                (OutcomeKind::Failed, e.to_string())
            }
            Err(ProviderError::Timeout { after, .. }) => (
                OutcomeKind::Retry,
                format!("{TIMEOUT_PREFIX} after {after:?} without submitting a result via {tool}"),
            ),
            Err(e) => (OutcomeKind::Retry, format!("{NO_RESULT_PREFIX}{tool}: {e}")),
        };
        finish(out, kind, "", red(&msg))
    }

    async fn cleanup_async(&self, l: &Launch) {
        let (eng, layout) = (self.engine.clone(), self.layout.clone());
        let (objective, ws) = (l.objective_id.clone(), l.ws.clone());
        let _ = blocking(move || {
            cleanup(&eng, &layout, &objective, &ws);
            Ok(())
        })
        .await;
    }
}

fn resume_unavailable(message: &str) -> bool {
    const DIAGNOSTICS: &[&str] = &[
        "no such session",
        "no such thread",
        "session not found",
        "thread not found",
        "conversation not found",
        "no conversation found",
        "no rollout found",
        "session expired",
        "session has expired",
        "unknown session",
        "session does not exist",
    ];
    message.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        DIAGNOSTICS.iter().any(|reason| {
            line.strip_prefix(reason)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', ':', '.']))
        })
    })
}

/// A fresh log for an attempt. Providers append each invocation.
async fn prepare_log(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    let _ = tokio::fs::remove_file(path).await;
}

/// Stores the worker log (redacted, capped to its head and tail) as an
/// artifact; the on-disk log is rewritten redacted as well.
fn store_log(eng: &Engine, path: &PathBuf, attempt_id: &str, token: &str) -> Option<ArtifactRef> {
    let b = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&b);
    let red = redact(&text, &[token]);
    if red.as_bytes() != b.as_slice() {
        let _ = std::fs::write(path, red.as_bytes());
    }
    let mut content = red.into_bytes();
    if content.len() > MAX_LOG_BYTES {
        let half = MAX_LOG_BYTES / 2;
        let omitted = content.len() - 2 * half;
        let mut capped = Vec::with_capacity(MAX_LOG_BYTES + 64);
        capped.extend_from_slice(&content[..half]);
        capped.extend_from_slice(
            format!("\n\n[... {omitted} bytes omitted by Accord ...]\n\n").as_bytes(),
        );
        capped.extend_from_slice(&content[content.len() - half..]);
        content = capped;
    }
    match eng.put_artifact(
        &Identity::User,
        PutArtifactRequest {
            name: format!("{attempt_id}.log"),
            media_type: "text/plain".into(),
            content,
        },
    ) {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::warn!(attempt = %attempt_id, err = %e, "store worker log");
            None
        }
    }
}
