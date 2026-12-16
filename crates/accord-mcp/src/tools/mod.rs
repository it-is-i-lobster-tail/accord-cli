//! Accord's tool surface over the engine: [`EngineBackend`] implements
//! [`ToolBackend`] with `Identity = accord_core::Identity`.
//!
//! One table-driven registry ([`Spec`]) lists every tool with its audience
//! (the user — apps and the `accord` CLI — or a worker attempt), the ops it
//! needs, its JSON Schema, its annotations and its handler. `tools/list` for
//! an identity is the registry filtered by audience and by
//! [`accord_engine::Engine::allowed_ops`]; `tools/call` re-checks the same
//! filter (and the engine enforces permissions again on every report).
//!
//! * User tools ([`user`]) take an optional `request_id` (generated and
//!   echoed when absent); edits of existing records pin the revision read
//!   unless `expected_rev` is given.
//! * Worker tools ([`worker`]) never take IDs, commits or request IDs: the
//!   target comes from the attempt's job, commits are observed by the
//!   service, and the request ID is derived from (attempt, tool, canonical
//!   arguments) so an accidental duplicate call replays its receipt.
//!
//! Synchronous handlers run on Tokio's blocking pool. Long polls wait on
//! commit notifications asynchronously between short database reads.

mod config;
mod schema;
mod user;
mod worker;

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use accord_core::{Code, Identity, Op, Persona, Record, ReportRequest, ids};
use accord_engine::Engine;
use accord_engine::permission::allowed_ops_for;
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::backend::{
    AuthError, PromptDef, PromptText, ServerMeta, ToolBackend, ToolDef, ToolError, codes,
};

pub use config::{BUILD_PLAN_PROMPT, CONFIG_TOOLS, PLAN_AUTHOR_SKILL};
pub use worker::terminal_tools;

/// Error code for arguments that fail the tool's schema.
pub const INVALID_ARGUMENTS: &str = "invalid_arguments";

/// The hint appended to `conflict` errors.
pub const CONFLICT_HINT: &str = "re-read the record and retry with a NEW request_id";

/// Longest accepted `wait_seconds` for `accord_events`.
pub const MAX_WAIT_SECONDS: i64 = 50;

/// `instructions` sent in the `initialize` result.
pub const INSTRUCTIONS: &str = "Accord coordinates AI coding agents (researcher, architect, challenger, planner, implementers, reviewers, integrator, tester) working in the user's local Git repositories toward objectives with explicit acceptance criteria.
If you are a worker agent launched by Accord: call accord_checkin first; it tells you your job, the context you need and which tool finishes your job. Your final chat message is not read: only tool calls count.
If you act for the user: start objectives, inspect the board, answer the agents' questions, approve or challenge designs, plans and tasks at exact revisions, manage criteria and findings, accept named exceptions, and pause/resume/cancel work.
Guidance:
- Start with accord_list_objectives, then accord_board (view \"overview\") and accord_questions. Reading never changes anything and never schedules work.
- Every change is submitted as a report with a request_id. Omit request_id and one is generated and returned. Reuse the SAME request_id only to retry the identical call after a timeout or transport error; any new or changed action needs a NEW request_id.
- Updates pin the revision you read. If a tool returns a conflict, re-read the record, tell the user what changed if it matters, and retry with a new request_id.
- Decisions (approve/challenge), answers, criterion changes, exceptions and cancellations are the user's choices: confirm with the user before making them; do not decide on their behalf.
- An objective is done only when accord_board view \"acceptance\" or \"overview\" reports readiness \"ready\" (or \"ready_with_accepted_exceptions\"). Agent agreement never overrides a failing check.";

/// Who a tool is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audience {
    /// The owner (apps, the CLI).
    User,
    /// A worker attempt.
    Worker,
}

/// A tool handler: runs on the blocking pool.
pub(crate) type Handler = fn(&Ctx<'_>, &Args) -> Result<Value, ToolError>;

/// Annotation flags.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Flags {
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
}

pub(crate) const READ: Flags = Flags {
    read_only: true,
    destructive: false,
    idempotent: true,
};
pub(crate) const WRITE: Flags = Flags {
    read_only: false,
    destructive: false,
    idempotent: false,
};
pub(crate) const IDEMPOTENT: Flags = Flags {
    read_only: false,
    destructive: false,
    idempotent: true,
};
pub(crate) const DESTRUCTIVE: Flags = Flags {
    read_only: false,
    destructive: true,
    idempotent: true,
};

/// One registry entry.
pub(crate) struct Spec {
    pub name: &'static str,
    pub title: &'static str,
    pub audience: Audience,
    /// Ops the caller must be allowed (all of them); empty = a read tool.
    pub needs: &'static [Op],
    /// Ops the caller must NOT be allowed: the tool is hidden from an
    /// identity allowed any of them (empty = no such condition).
    pub not_with: &'static [Op],
    pub flags: Flags,
    pub description: &'static str,
    pub schema: fn() -> Value,
    pub handler: Handler,
}

/// A registered tool: its spec and its rendered [`ToolDef`].
struct Entry {
    spec: Spec,
    def: ToolDef,
}

fn entry(spec: Spec) -> Entry {
    let mut def = ToolDef::new(spec.name, spec.description, (spec.schema)()).with_title(spec.title);
    def.read_only = spec.flags.read_only;
    def.destructive = spec.flags.destructive;
    def.idempotent = spec.flags.idempotent;
    Entry { spec, def }
}

/// What a handler gets besides its arguments.
pub(crate) struct Ctx<'a> {
    pub engine: &'a Engine,
    pub who: &'a Identity,
    pub tool: &'a str,
    pub can_ask: bool,
    /// The configuration repository (config tools; see
    /// [`EngineBackend::with_config`]).
    pub config: Option<&'a accord_config::ConfigRepo>,
}

/// Validated tool arguments (a JSON object).
#[derive(Debug, Clone, Default)]
pub(crate) struct Args(pub Map<String, Value>);

impl Args {
    pub fn value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    /// A string argument (absent or null = `None`).
    pub fn opt(&self, k: &str) -> Option<&str> {
        self.0.get(k).and_then(Value::as_str)
    }

    /// A string argument, `""` when absent.
    pub fn s(&self, k: &str) -> String {
        self.opt(k).unwrap_or_default().to_owned()
    }

    /// A string argument with surrounding whitespace removed.
    pub fn trimmed(&self, k: &str) -> String {
        self.opt(k).unwrap_or_default().trim().to_owned()
    }

    pub fn bool(&self, k: &str) -> Option<bool> {
        self.0.get(k).and_then(Value::as_bool)
    }

    pub fn int(&self, k: &str) -> Option<i64> {
        self.0.get(k).and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
        })
    }

    /// A list of strings (blank entries dropped).
    pub fn list(&self, k: &str) -> Vec<String> {
        self.0
            .get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Decodes argument `k` (absent = `T::default()`).
    pub fn decode<T: DeserializeOwned + Default>(&self, k: &str) -> Result<T, ToolError> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(T::default()),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| bad_args(format!("argument {k}: {e}"))),
        }
    }
}

/// An `invalid_arguments` error.
pub(crate) fn bad_args(msg: impl Into<String>) -> ToolError {
    ToolError::new(
        INVALID_ARGUMENTS,
        format!(
            "{}. Fix the arguments and call the tool again.",
            msg.into().trim_end_matches('.')
        ),
    )
}

/// Maps an engine error to a tool error (code = Accord's code string).
pub(crate) fn engine_err(e: accord_core::Error) -> ToolError {
    let mut message = e.message;
    if e.code == Code::Conflict && !message.contains("NEW request_id") {
        message = format!("{message} — {CONFLICT_HINT}");
    }
    ToolError {
        code: e.code.as_str().to_owned(),
        message,
        details: e.details,
    }
}

/// Encodes a serialisable result.
pub(crate) fn to_json<T: serde::Serialize>(v: &T) -> Result<Value, ToolError> {
    serde_json::to_value(v)
        .map_err(|e| ToolError::new(codes::INTERNAL, format!("encode result: {e}")))
}

/// The current record `id`, read as the caller.
pub(crate) fn current(ctx: &Ctx<'_>, id: &str) -> Result<Record, ToolError> {
    if id.trim().is_empty() {
        return Err(bad_args("a record id is required"));
    }
    ctx.engine
        .get_record(
            ctx.who,
            accord_core::service::GetRecordRequest {
                id: id.trim().to_owned(),
                history: false,
            },
        )
        .map(|r| r.record)
        .map_err(engine_err)
}

/// Canonical JSON (keys sorted, compact), for derived request IDs.
pub(crate) fn canonical(v: &Value) -> String {
    fn walk(out: &mut String, v: &Value) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    if let Some(x) = m.get(k) {
                        walk(out, x);
                    }
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    walk(out, x);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut s = String::new();
    walk(&mut s, v);
    s
}

/// The engine as an MCP tool backend.
pub struct EngineBackend {
    engine: Engine,
    entries: Vec<Entry>,
    user_ops: Vec<Op>,
    /// attempt ID → the attempt's allowed ops (fixed by job kind and the
    /// objective's plan when the attempt starts; a plan amended later
    /// takes effect from the next attempt), so `tools/list` needs no
    /// database read.
    kinds: Mutex<HashMap<String, Vec<Op>>>,
    meta: ServerMeta,
    config: Option<accord_config::ConfigRepo>,
}

impl std::fmt::Debug for EngineBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineBackend")
            .field("tools", &self.entries.len())
            .finish()
    }
}

/// Upper bound of the job-kind cache before it is cleared.
const KIND_CACHE_MAX: usize = 4096;

impl EngineBackend {
    /// A backend over `engine`; `serverInfo.version` is the engine's
    /// configured version.
    pub fn new(engine: Engine, version: impl Into<String>) -> Self {
        let mut specs = user::specs();
        specs.extend(worker::specs());
        let entries = specs.into_iter().map(entry).collect();
        EngineBackend {
            engine,
            entries,
            user_ops: allowed_ops_for(Persona::User, None),
            kinds: Mutex::new(HashMap::new()),
            config: None,
            meta: ServerMeta {
                name: "accord".into(),
                version: version.into(),
                title: Some("Accord".into()),
                instructions: Some(INSTRUCTIONS.into()),
            },
        }
    }

    /// The engine.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Attaches the configuration repository: registers the plan-authoring
    /// user tools ([`CONFIG_TOOLS`]) and the `build_plan` prompt.
    #[must_use]
    pub fn with_config(mut self, repo: accord_config::ConfigRepo) -> Self {
        if self.config.is_none() {
            self.entries.extend(config::specs().into_iter().map(entry));
        }
        self.config = Some(repo);
        self
    }

    /// The configuration repository, when attached.
    pub fn config(&self) -> Option<&accord_config::ConfigRepo> {
        self.config.as_ref()
    }

    /// Names of the tools `who` sees, in listing order.
    pub fn tool_names(&self, who: &Identity) -> Vec<String> {
        self.visible(who).map(|e| e.def.name.clone()).collect()
    }

    fn allowed(&self, who: &Identity) -> Vec<Op> {
        match who {
            Identity::User | Identity::Client { .. } => self.user_ops.clone(),
            Identity::Attempt { attempt_id, .. } => {
                let cached = self
                    .kinds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(attempt_id)
                    .cloned();
                match cached {
                    Some(ops) => ops,
                    None => self.engine.allowed_ops(who),
                }
            }
        }
    }

    fn visible(&self, who: &Identity) -> impl Iterator<Item = &Entry> {
        let viewer = who.viewer();
        let audience = if who.is_user() || viewer.is_some() {
            Audience::User
        } else {
            Audience::Worker
        };
        let ops = self.allowed(who);
        self.entries.iter().filter(move |e| {
            e.spec.audience == audience
                && viewer.is_none_or(|v| match e.spec.name {
                    "accord_list_objectives"
                    | "accord_board"
                    | "accord_snapshot"
                    | "accord_questions"
                    | "accord_events"
                    | "accord_record"
                    | "accord_activity"
                    | "accord_evidence" => true,
                    "accord_status" => v.repository().is_none(),
                    _ => false,
                })
                && e.spec.needs.iter().all(|op| ops.contains(op))
                && !e.spec.not_with.iter().any(|op| ops.contains(op))
        })
    }

    fn remember_kind(&self, attempt_id: &str, ops: Vec<Op>) {
        let mut m = self.kinds.lock().unwrap_or_else(PoisonError::into_inner);
        if m.len() >= KIND_CACHE_MAX {
            m.clear();
        }
        m.insert(attempt_id.to_owned(), ops);
    }

    fn known_kind(&self, attempt_id: &str) -> bool {
        self.kinds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(attempt_id)
    }
}

#[async_trait]
impl ToolBackend for EngineBackend {
    type Identity = Identity;

    async fn authenticate(&self, bearer: Option<&str>) -> Result<Identity, AuthError> {
        let who = self
            .engine
            .authenticate_async(bearer.map(str::to_owned))
            .await
            .map_err(|e| AuthError::new(e.message))?;
        if let Identity::Attempt { attempt_id, .. } = &who
            && !self.known_kind(attempt_id)
        {
            let eng = self.engine.clone();
            let w = who.clone();
            let ops = tokio::task::spawn_blocking(move || eng.allowed_ops(&w)).await;
            if let Ok(ops) = ops
                && !ops.is_empty()
            {
                self.remember_kind(attempt_id, ops);
            }
        }
        Ok(who)
    }

    fn tools(&self, who: &Identity) -> Vec<ToolDef> {
        self.visible(who).map(|e| e.def.clone()).collect()
    }

    fn cancel_on_disconnect(&self, tool: &str) -> bool {
        matches!(tool, "accord_events" | "accord_ask_manager")
    }

    async fn call(&self, who: &Identity, tool: &str, args: Value) -> Result<Value, ToolError> {
        let Some(entry) = self.visible(who).find(|e| e.spec.name == tool) else {
            return Err(ToolError::new(
                codes::UNKNOWN_TOOL,
                format!("unknown tool or not permitted for this identity: {tool}"),
            ));
        };
        let args = match args {
            Value::Object(m) => m,
            Value::Null => Map::new(),
            other => {
                return Err(bad_args(format!(
                    "arguments must be an object, got {other}"
                )));
            }
        };
        schema::validate(&entry.def.input_schema, &Value::Object(args.clone()))
            .map_err(bad_args)?;
        // An artifact's content is a file, not text that reaches a record.
        if !who.is_user() && entry.spec.name != "accord_put_artifact" {
            for (k, v) in &args {
                control_chars(k, v)?;
            }
        }
        let name = entry.spec.name;
        let handler = entry.spec.handler;
        let args = Args(args);
        let can_ask = matches!(
            name,
            "accord_record_evidence" | "accord_complete_verification"
        ) && self.allowed(who).contains(&Op::QuestionAsk);
        // Once submitted, the blocking portion (including a new manager
        // request) may finish even if its caller disconnects.
        let run = |args: Args| {
            let engine = self.engine.clone();
            let repo = self.config.clone();
            let who = who.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let ctx = Ctx {
                        engine: &engine,
                        who: &who,
                        tool: name,
                        can_ask,
                        config: repo.as_ref(),
                    };
                    handler(&ctx, &args)
                })
                .await
                .map_err(|e| ToolError::new(codes::INTERNAL, format!("tool {name} failed: {e}")))?
            }
        };
        match name {
            "accord_events" if args.int("wait_seconds").unwrap_or(0) > 0 => {
                user::wait_events(&self.engine, who, &args).await
            }
            "accord_ask_manager" => user::wait_manager(&self.engine, args, run).await,
            _ => run(args).await,
        }
    }

    fn server_info(&self) -> ServerMeta {
        self.meta.clone()
    }

    fn has_prompts(&self) -> bool {
        self.config.is_some()
    }

    fn prompts(&self, who: &Identity) -> Vec<PromptDef> {
        if self.config.is_some() && who.is_user() {
            vec![config::build_plan_prompt()]
        } else {
            Vec::new()
        }
    }

    async fn get_prompt(
        &self,
        who: &Identity,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<PromptText, ToolError> {
        if self.config.is_none() || !who.is_user() || name != BUILD_PLAN_PROMPT {
            return Err(ToolError::new(
                codes::UNKNOWN_TOOL,
                format!("unknown prompt: {name}"),
            ));
        }
        Ok(config::render_build_plan(&Args(args)))
    }
}

// ---------------------------------------------------------------- shared

/// Submits a user report: the request ID is the argument's or a fresh one,
/// echoed in the result and in the error details.
pub(crate) fn user_report(
    ctx: &Ctx<'_>,
    args: &Args,
    mut req: ReportRequest,
) -> Result<Value, ToolError> {
    if req.request_id.is_empty() {
        req.request_id = match args.opt("request_id").map(str::trim) {
            Some(r) if !r.is_empty() => r.to_owned(),
            _ => ids::new_request_id(),
        };
    }
    let rid = req.request_id.clone();
    let retry = req.clone();
    match ctx.engine.report(ctx.who, req) {
        Ok(r) => Ok(json!({"request_id": rid, "receipt": to_json(&r)?})),
        Err(e) => {
            // A retry of an already-applied edit pins the record's NEW
            // revision when the caller left `expected_rev` to us, so its
            // content differs from the first call. Re-pin to the revisions
            // the first call saw; if everything else is identical the engine
            // replays the receipt, otherwise the reuse error stands.
            if e.is(accord_core::Code::RequestIdReuse)
                && args.int("expected_rev").is_none()
                && let Some(r) = replay_with_original_pins(ctx, retry)
            {
                return Ok(json!({"request_id": rid, "receipt": to_json(&r)?}));
            }
            Err(with_request_id(engine_err(e), &rid))
        }
    }
}

/// Resubmits `req` with each defaulted `expected_rev` set to the revision the
/// original report with this request ID was computed against.
fn replay_with_original_pins(
    ctx: &Ctx<'_>,
    mut req: ReportRequest,
) -> Option<accord_core::Receipt> {
    let rid = req.request_id.clone();
    let stored = ctx
        .engine
        .query(|tx| Ok(tx.get_receipt(&rid)?))
        .ok()
        .flatten()?;
    let first: accord_core::Receipt = serde_json::from_str(&stored.receipt).ok()?;
    // One report can move a record by more than one revision (an interface
    // answer writes the question twice), so the pin the first call saw is
    // searched for: the revisions just below the one it produced, matched
    // against the stored content hash before anything is resubmitted.
    let mut pinned: Vec<(usize, i64)> = Vec::new();
    for (i, c) in req.changes.iter().enumerate() {
        if c.id.is_empty() || c.expected_rev.is_none() {
            continue;
        }
        let made = first.records.iter().find(|r| r.id == c.id)?;
        pinned.push((i, made.rev));
    }
    let actor = ctx.who.receipt_actor();
    let combos = PIN_SEARCH.checked_pow(u32::try_from(pinned.len()).ok()?)?;
    for n in 0..combos.min(MAX_PIN_COMBOS) {
        let mut k = n;
        for &(i, rev) in &pinned {
            let back = i64::try_from(k % PIN_SEARCH).ok()? + 1;
            k /= PIN_SEARCH;
            req.changes[i].expected_rev = Some((rev - back).max(0));
        }
        if accord_engine::report::content_hash(&actor, &req) == stored.content_hash {
            return ctx.engine.report(ctx.who, req).ok();
        }
    }
    None
}

/// How many revisions below the produced one a replayed pin may lie.
const PIN_SEARCH: usize = 4;
/// Upper bound on pin combinations tried for one replay.
const MAX_PIN_COMBOS: usize = 256;

/// Refuses agent-supplied text (any string anywhere in an argument, keys
/// included) that holds control characters other than tab, line feed and
/// carriage return: they would end up in records, prompts and the board.
fn control_chars(path: &str, v: &Value) -> Result<(), ToolError> {
    let bad = |s: &str| {
        s.chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    };
    match v {
        Value::String(s) if bad(s) => Err(bad_args(format!(
            "argument {path} contains control characters (only tab and line breaks are allowed)"
        ))),
        Value::Array(xs) => {
            for (i, x) in xs.iter().enumerate() {
                control_chars(&format!("{path}[{i}]"), x)?;
            }
            Ok(())
        }
        Value::Object(m) => {
            for (k, x) in m {
                if bad(k) {
                    return Err(bad_args(format!(
                        "argument {path} has a key with control characters"
                    )));
                }
                control_chars(&format!("{path}.{k}"), x)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Wraps an error's details as `{request_id, details?}`.
pub(crate) fn with_request_id(mut e: ToolError, rid: &str) -> ToolError {
    let mut d = Map::new();
    d.insert("request_id".into(), Value::String(rid.to_owned()));
    if let Some(x) = e.details.take() {
        d.insert("details".into(), x);
    }
    e.details = Some(Value::Object(d));
    e
}
