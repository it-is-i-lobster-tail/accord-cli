//! `accord`, the terminal client: an MCP client of `accordd` (the user's
//! tools over Streamable HTTP), `accord mcp` (a stdio bridge for hosts that
//! only speak stdio), `accord service` (the launchd agent) and
//! `accord connect` (MCP client configuration to paste).
//!
//! The endpoint URL comes from `<data>/endpoint.json` and the token from
//! `<data>/user.token`; `--url`, `--token` / `ACCORD_TOKEN` and `--home` /
//! `ACCORD_HOME` override them.
//!
//! Output is JSON (`--pretty` indents it, or renders a table where one
//! helps). Errors go to stderr as `accord: <code>: <message>`; exit codes:
//! 0 ok, 1 error, 2 usage, 3 the service is not running.

#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod autostart;
pub mod checkpoint;
mod doctor;
pub mod launchd;
pub mod linux_service;
pub mod plan_cmd;
pub mod trust;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use accord_core::config;
use accord_core::service::base64;
use accord_mcp::{Client, ToolError, codes};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

/// The client version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exit code: success.
pub const EXIT_OK: i32 = 0;
/// Exit code: an Accord or runtime error.
pub const EXIT_ERROR: i32 = 1;
/// Exit code: bad usage.
pub const EXIT_USAGE: i32 = 2;
/// Exit code: the service is not running.
pub const EXIT_NOT_RUNNING: i32 = 3;

// ---------------------------------------------------------------- io

/// The CLI's standard streams, so tests can capture them.
pub struct Io {
    /// Standard input (`report --file -`).
    pub stdin: Box<dyn Read + Send>,
    /// Standard output.
    pub stdout: Box<dyn Write + Send>,
    /// Standard error.
    pub stderr: Box<dyn Write + Send>,
}

impl Io {
    /// The process's streams.
    pub fn std() -> Io {
        Io {
            stdin: Box::new(std::io::stdin()),
            stdout: Box::new(std::io::stdout()),
            stderr: Box::new(std::io::stderr()),
        }
    }
}

/// A cloneable in-memory writer (for tests).
#[derive(Clone, Default, Debug)]
pub struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Buffer {
    /// The bytes written so far, as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
    /// The bytes written so far.
    pub fn bytes(&self) -> Vec<u8> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Write for Buffer {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------- arguments

#[derive(Debug, Subcommand)]
pub enum UiCmd {
    /// Change an editor setting.
    #[command(subcommand)]
    Set(UiSetting),
}

#[derive(Debug, Subcommand)]
pub enum UiSetting {
    /// Move the editor now and remember its preferred port. Tries up to 1000 consecutive ports.
    Port { port: std::num::NonZeroU16 },
}

/// Command-line interface.
#[derive(Debug, Parser)]
#[command(
    name = "accord",
    version,
    about = "Accord's terminal client: talks to accordd over MCP.",
    after_help = "Mutating commands accept --request-id (generated and printed when absent).\nOutput is JSON; --pretty indents it or renders a table where available."
)]
pub struct Cli {
    /// Data directory (default: $ACCORD_HOME or the platform default).
    #[arg(long, global = true, env = "ACCORD_HOME", value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// MCP endpoint URL (default: from <data>/endpoint.json).
    #[arg(long, global = true, value_name = "URL")]
    pub url: Option<String>,
    /// Bearer token (default: <data>/user.token).
    #[arg(
        long,
        global = true,
        env = "ACCORD_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    pub token: Option<String>,
    /// Indent JSON / render tables.
    #[arg(long, global = true)]
    pub pretty: bool,
    #[command(subcommand)]
    pub cmd: Cmd,
}

/// Commands.
#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Service health.
    Status,
    /// Check the local installation and optionally a repository grant without starting workers.
    Doctor {
        /// Check the existing grant without running Git or granting access.
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// create | list | show | pause | resume | cancel
    #[command(subcommand)]
    Objective(ObjectiveCmd),
    /// An objective's board view (overview|design|decisions|work|findings|acceptance).
    Board {
        /// Objective ID.
        objective: String,
        /// View (default overview).
        view: Option<String>,
    },
    /// Raw records of an objective.
    Snapshot {
        /// Objective ID.
        objective: String,
        /// Record kind to include (repeatable).
        #[arg(long = "kind")]
        kinds: Vec<String>,
    },
    /// Open questions (one objective or all active ones).
    Questions {
        /// Objective ID.
        objective: Option<String>,
        /// Include answered and withdrawn questions.
        #[arg(long)]
        all: bool,
    },
    /// Ask the objective's manager a question or for a status report.
    Ask {
        /// Objective ID.
        objective: String,
        /// The question (or a status request).
        question: String,
        /// How long to wait for the reply (seconds, default 30, max 50);
        /// otherwise the ticket is returned for later.
        #[arg(long)]
        wait: Option<i64>,
    },
    /// Answer a question.
    Answer {
        /// Question ID.
        question: String,
        /// Chosen option key.
        #[arg(long)]
        option: Option<String>,
        /// Free-text answer, or guidance for the agents. For an
        /// interface_request answered with --option answer and no --value,
        /// the text is the value: as is for text-like field types, parsed
        /// as JSON for the others (int, bool, list, object, ...).
        #[arg(long)]
        text: Option<String>,
        /// interface_request, --option answer: the value as JSON of the
        /// requested field type (e.g. 3, true, "a b", ["x"]); checked
        /// against the field.
        #[arg(long, value_name = "JSON")]
        value: Option<String>,
        /// Expected question revision (default: current).
        #[arg(long)]
        expected_rev: Option<i64>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// add | update | remove
    #[command(subcommand)]
    Criterion(CriterionCmd),
    /// Approve or challenge an exact revision.
    Decide {
        /// Baseline, plan, task or candidate ID.
        record: String,
        /// Exact revision being judged.
        #[arg(long)]
        rev: i64,
        /// approve | challenge
        #[arg(long)]
        verdict: String,
        /// Why.
        #[arg(long)]
        rationale: String,
        /// Candidate commit (default: the target's current commit).
        #[arg(long)]
        commit: Option<String>,
        /// Condition attached to an approval (repeatable).
        #[arg(long = "condition")]
        conditions: Vec<String>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// accept | revoke
    #[command(subcommand)]
    Exception(ExceptionCmd),
    /// open | dismiss | resolve
    #[command(subcommand)]
    Finding(FindingCmd),
    /// Read events after a consumer's cursor.
    Events {
        /// Cursor name.
        #[arg(long)]
        consumer: String,
        /// Objective scope.
        #[arg(long)]
        objective: Option<String>,
        /// Max events (default 100).
        #[arg(long)]
        limit: Option<i64>,
        /// Peek after this seq instead of the cursor.
        #[arg(long)]
        after: Option<i64>,
        /// Show only current important signals, omitting free text.
        #[arg(long)]
        important: bool,
        /// Acknowledge the raw page after printing it, including filtered events.
        #[arg(long)]
        ack: bool,
        /// Wait up to N seconds (max 50) for new events.
        #[arg(long, value_name = "N")]
        wait: Option<i64>,
    },
    /// Advance a consumer's cursor.
    Ack {
        /// Cursor name.
        #[arg(long)]
        consumer: String,
        /// Last processed seq.
        #[arg(long)]
        seq: i64,
        /// Objective scope.
        #[arg(long)]
        objective: Option<String>,
    },
    /// A record (any kind).
    Record {
        /// Record ID.
        id: String,
        /// Include all revisions.
        #[arg(long)]
        history: bool,
    },
    /// Assignments, jobs and attempts of an objective.
    Activity {
        /// Objective ID.
        objective: String,
    },
    /// get | put
    #[command(subcommand)]
    Artifact(ArtifactCmd),
    /// Re-queue a failed or cancelled job with a fresh attempt budget.
    Retry {
        /// Job ID.
        job: String,
        /// Objective ID.
        #[arg(long)]
        objective: String,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Submit a raw report from a JSON file (- = stdin).
    Report {
        /// Report JSON file, or -.
        #[arg(long)]
        file: String,
        /// Request ID (overrides the file's).
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Back up the database and artifacts.
    Backup {
        /// Destination directory (default: <data>/backups/<timestamp>).
        dir: Option<PathBuf>,
    },
    /// show | path | validate
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Owner-local repository grants: grant | revoke | status.
    #[command(subcommand)]
    Trust(trust::TrustCmd),
    /// Manage named credentials for local HTTP MCP clients.
    #[command(subcommand)]
    Client(ClientCmd),
    /// Offline recovery of Accord state and managed task edits.
    #[command(subcommand)]
    Checkpoint(checkpoint::CheckpointCmd),
    /// Print the client version.
    Version,
    /// MCP over stdio, bridged to accordd (for hosts that only speak stdio).
    Mcp,
    /// Manage the per-user service or render its configuration.
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Orchestration plans: init, list, show, validate, preview, save,
    /// delete, history, diff, rollback.
    #[command(subcommand)]
    Plan(plan_cmd::PlanCmd),
    /// The selector (which plan and difficulty an objective gets).
    #[command(subcommand)]
    Selector(plan_cmd::SelectorCmd),
    /// Per-project defaults (projects.yaml).
    #[command(subcommand)]
    Project(plan_cmd::ProjectCmd),
    /// The plan-authoring skill for Claude: install, export, show.
    #[command(subcommand)]
    Skill(plan_cmd::SkillCmd),
    /// Print the web editor's sign-in URL (--open: open it in the browser).
    ///
    /// The fragment contains an editor credential valid for up to one hour
    /// or until the daemon stops. Keep the link private.
    Ui {
        #[command(subcommand)]
        command: Option<UiCmd>,
        /// Open the URL with `open` (macOS) or `xdg-open`.
        #[arg(long)]
        open: bool,
    },
    /// Print owner MCP setup for Claude, Codex and Hermes.
    Connect {
        /// Reveal the selected bearer (defaults to the owner token) in HTTP output.
        #[arg(long)]
        show_token: bool,
        /// Include a Windows stdio entry for this WSL 2 distribution.
        #[arg(long, requires = "wsl_user")]
        wsl_distro: Option<String>,
        /// Linux account inside the named distribution.
        #[arg(long, requires = "wsl_distro")]
        wsl_user: Option<String>,
    },
}

/// Local credential management. Issue full-access or read-only MCP credentials.
#[derive(Debug, Subcommand)]
pub enum ClientCmd {
    /// Print a new secret once. Reusing a name invalidates the previous secret.
    Issue {
        name: String,
        /// Restrict this client to read-only MCP tools.
        #[arg(long)]
        read_only: bool,
        /// Limit reads to objectives pinned to this trusted checkout.
        #[arg(long, requires = "read_only")]
        repo: Option<PathBuf>,
    },
    /// Show names only.
    List,
    /// Reject future requests with this client's credential.
    Revoke { name: String },
}

/// `accord objective …`
#[derive(Debug, Subcommand)]
pub enum ObjectiveCmd {
    /// Start an objective.
    #[command(visible_alias = "start")]
    Create {
        /// Title.
        #[arg(long)]
        title: String,
        /// What and why, with constraints and context for the agents.
        #[arg(long)]
        description: String,
        /// Path of an existing local git repository.
        #[arg(long)]
        repo: PathBuf,
        /// Branch to start from (default: current branch).
        #[arg(long)]
        base_branch: Option<String>,
        /// Acceptance criterion (repeatable); prefix "optional:" for
        /// non-required, "unit:"/"manual:"/"system:" for the check level.
        #[arg(long = "criterion", required = true)]
        criteria: Vec<String>,
        /// Plan to run (`accord plan list`); default: Accord chooses
        /// (project default, selector, else `full`).
        #[arg(long)]
        plan: Option<String>,
        /// Difficulty: trivial, small, medium or large.
        #[arg(long)]
        difficulty: Option<String>,
        /// Optional phase of the plan to skip (repeatable).
        #[arg(long = "skip")]
        skip: Vec<String>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Change a running objective's plan (omitted options keep the current
    /// plan's); results of phases still in the plan are kept.
    Plan {
        /// Objective ID.
        id: String,
        /// Plan to run.
        #[arg(long)]
        plan: Option<String>,
        /// Difficulty: trivial, small, medium or large.
        #[arg(long)]
        difficulty: Option<String>,
        /// Optional phase to skip (repeatable).
        #[arg(long = "skip")]
        skip: Vec<String>,
        /// Skip no phase (clears the current skips).
        #[arg(long, conflicts_with = "skip")]
        no_skip: bool,
        /// Why (kept on the decision record).
        #[arg(long)]
        reason: Option<String>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// List objectives.
    List,
    /// Show an objective record.
    Show {
        /// Objective ID.
        id: String,
        /// Include all revisions.
        #[arg(long)]
        history: bool,
    },
    /// Pause an objective.
    Pause {
        /// Objective ID.
        id: String,
        /// Reason.
        #[arg(long)]
        reason: Option<String>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Resume an objective.
    Resume {
        /// Objective ID.
        id: String,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Cancel an objective (permanent).
    Cancel {
        /// Objective ID.
        id: String,
        /// Reason.
        #[arg(long)]
        reason: Option<String>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
}

/// `accord criterion …`
#[derive(Debug, Subcommand)]
pub enum CriterionCmd {
    /// Add a criterion.
    Add {
        /// Objective ID.
        #[arg(long)]
        objective: String,
        /// Criterion text (or --text).
        text_arg: Option<String>,
        /// Criterion text.
        #[arg(long)]
        text: Option<String>,
        /// Not required for readiness.
        #[arg(long)]
        optional: bool,
        /// system | unit | manual
        #[arg(long, default_value = "system")]
        check: String,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Update a criterion.
    Update {
        /// Criterion ID.
        id: String,
        /// New text.
        #[arg(long)]
        text: Option<String>,
        /// New required flag.
        #[arg(long)]
        required: Option<bool>,
        /// New check level.
        #[arg(long)]
        check: Option<String>,
        /// Expected revision (default: current).
        #[arg(long)]
        expected_rev: Option<i64>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Remove a criterion.
    Remove {
        /// Criterion ID.
        id: String,
        /// Reason.
        #[arg(long)]
        reason: Option<String>,
        /// Expected revision (default: current).
        #[arg(long)]
        expected_rev: Option<i64>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
}

/// `accord exception …`
#[derive(Debug, Subcommand)]
pub enum ExceptionCmd {
    /// Accept named gaps.
    Accept {
        /// Objective ID.
        #[arg(long)]
        objective: String,
        /// Criterion ID accepted as unmet (repeatable).
        #[arg(long = "criterion")]
        criteria: Vec<String>,
        /// Finding ID accepted (repeatable).
        #[arg(long = "finding")]
        findings: Vec<String>,
        /// Why.
        #[arg(long)]
        rationale: String,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Revoke an accepted exception.
    Revoke {
        /// Exception ID.
        id: String,
        /// Reason.
        #[arg(long)]
        reason: Option<String>,
        /// Expected revision (default: current).
        #[arg(long)]
        expected_rev: Option<i64>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
}

/// `accord finding …`
#[derive(Debug, Subcommand)]
pub enum FindingCmd {
    /// Report a finding.
    Open {
        /// Objective ID.
        #[arg(long)]
        objective: String,
        /// Summary.
        #[arg(long)]
        title: String,
        /// Details.
        #[arg(long, default_value = "")]
        detail: String,
        /// code | interface | assumption | product
        #[arg(long)]
        route: String,
        /// blocking | non_blocking
        #[arg(long, default_value = "blocking")]
        severity: String,
        /// Task ID.
        #[arg(long)]
        task: Option<String>,
        /// The id of a phase of the plan (a custom phase) whose result is
        /// wrong: a blocking finding reopens it.
        #[arg(long)]
        phase: Option<String>,
        /// Affected criterion ID (repeatable).
        #[arg(long = "criterion")]
        criteria: Vec<String>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Dismiss a finding.
    Dismiss {
        /// Finding ID.
        id: String,
        /// Why.
        #[arg(long)]
        reason: String,
        /// Expected revision (default: current).
        #[arg(long)]
        expected_rev: Option<i64>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Mark a finding resolved.
    Resolve {
        /// Finding ID.
        id: String,
        /// How.
        #[arg(long)]
        reason: Option<String>,
        /// Expected revision (default: current).
        #[arg(long)]
        expected_rev: Option<i64>,
        /// Idempotency key.
        #[arg(long)]
        request_id: Option<String>,
    },
}

/// `accord artifact …`
#[derive(Debug, Subcommand)]
pub enum ArtifactCmd {
    /// Write an artifact's bytes to stdout or a file.
    Get {
        /// sha256.
        sha256: String,
        /// Write to FILE instead of stdout.
        #[arg(short = 'o', value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Store a file.
    Put {
        /// The file.
        file: PathBuf,
        /// Artifact name (default: the file's base name).
        #[arg(long)]
        name: Option<String>,
        /// Media type (default: from the extension).
        #[arg(long)]
        media_type: Option<String>,
    },
}

/// `accord config …`
#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// Print the effective configuration.
    Show,
    /// Print the data directory and file paths.
    Path,
    /// Validate config.json.
    Validate,
}

/// `accord service …`
#[derive(Debug, Subcommand)]
pub enum ServiceCmd {
    /// Install and start the per-user service.
    Install {
        /// LaunchAgent label.
        #[arg(long, default_value = launchd::DEFAULT_LABEL)]
        label: String,
        /// Path to accordd (default: next to accord, else $PATH).
        #[arg(long)]
        accordd: Option<PathBuf>,
    },
    /// Stop and remove the per-user service.
    Uninstall {
        /// LaunchAgent label.
        #[arg(long, default_value = launchd::DEFAULT_LABEL)]
        label: String,
    },
    /// Show the per-user service status.
    Status {
        /// LaunchAgent label.
        #[arg(long, default_value = launchd::DEFAULT_LABEL)]
        label: String,
    },
    /// Print the LaunchAgent plist.
    Plist {
        /// LaunchAgent label.
        #[arg(long, default_value = launchd::DEFAULT_LABEL)]
        label: String,
        /// Path to accordd (default: next to accord, else $PATH).
        #[arg(long)]
        accordd: Option<PathBuf>,
    },
    /// Print the systemd user unit.
    Unit {
        /// User service label.
        #[arg(long, default_value = launchd::DEFAULT_LABEL)]
        label: String,
        /// Path to accordd (default: next to accord, else $PATH).
        #[arg(long)]
        accordd: Option<PathBuf>,
    },
}

// ---------------------------------------------------------------- errors

/// A command failure.
#[derive(Debug)]
pub enum CliError {
    /// Bad usage (exit 2).
    Usage(String),
    /// The service is not running (exit 3).
    NotRunning(String),
    /// A tool error (exit 1, or 3 for `unavailable`).
    Tool(ToolError),
    /// Anything else (exit 1).
    Other(String),
}

impl From<ToolError> for CliError {
    fn from(e: ToolError) -> Self {
        CliError::Tool(e)
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError::Other(e.to_string())
    }
}

type Result<T, E = CliError> = std::result::Result<T, E>;

const START_HINT: &str = "Start it with `accord service install` (macOS) or run `accordd`.";

// ---------------------------------------------------------------- entry point

/// Runs the CLI with `argv` (including the program name) and returns the
/// exit code.
pub async fn run<I, T>(argv: I, mut io: Io) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(argv) {
        Ok(c) => c,
        Err(e) => {
            let code = if e.use_stderr() { EXIT_USAGE } else { EXIT_OK };
            let text = e.render().to_string();
            let w = if e.use_stderr() {
                &mut io.stderr
            } else {
                &mut io.stdout
            };
            let _ = w.write_all(text.as_bytes());
            return code;
        }
    };
    let mut app = App { cli, io };
    // Boxed: the command futures are large.
    let res = Box::pin(app.dispatch()).await;
    app.finish(res)
}

struct App {
    cli: Cli,
    io: Io,
}

impl App {
    fn finish(&mut self, res: Result<()>) -> i32 {
        let token_file = config::user_token_file(&self.data_dir());
        let err = &mut self.io.stderr;
        match res {
            Ok(()) => EXIT_OK,
            Err(CliError::Usage(m)) => {
                let _ = writeln!(err, "accord: {m}");
                EXIT_USAGE
            }
            Err(CliError::NotRunning(m)) => {
                let _ = writeln!(err, "accord: accordd is not running ({m})\n{START_HINT}");
                EXIT_NOT_RUNNING
            }
            Err(CliError::Other(m)) => {
                let _ = writeln!(err, "accord: {m}");
                EXIT_ERROR
            }
            Err(CliError::Tool(e)) if e.code == codes::UNAVAILABLE => {
                let _ = writeln!(
                    err,
                    "accord: accordd is not running or unreachable: {}\n{START_HINT}",
                    e.message
                );
                EXIT_NOT_RUNNING
            }
            Err(CliError::Tool(e)) => {
                let _ = writeln!(err, "accord: {}: {}", e.code, e.message);
                let mut rid = None;
                let mut details = e.details.clone();
                if let Some(Value::Object(m)) = &e.details
                    && let Some(Value::String(r)) = m.get("request_id")
                {
                    rid = Some(r.clone());
                    details = m.get("details").cloned();
                }
                if let Some(d) = details {
                    let _ = writeln!(err, "details: {d}");
                }
                match e.code.as_str() {
                    "conflict" => {
                        let _ = writeln!(
                            err,
                            "hint: the record changed; re-read it and retry with a new --request-id"
                        );
                    }
                    "request_id_reuse" => {
                        let _ = writeln!(
                            err,
                            "hint: that request id was used for a different change; use a new --request-id"
                        );
                    }
                    codes::UNAUTHORIZED => {
                        let _ = writeln!(
                            err,
                            "hint: the token was rejected; check --token / ACCORD_TOKEN or {}",
                            token_file.display()
                        );
                    }
                    _ => {}
                }
                if let Some(r) = rid {
                    let _ = writeln!(err, "request_id: {r}");
                }
                EXIT_ERROR
            }
        }
    }

    fn data_dir(&self) -> PathBuf {
        match &self.cli.home {
            Some(h) if !h.as_os_str().is_empty() => h.clone(),
            _ => config::data_dir(),
        }
    }

    /// The service URL, token and (from `endpoint.json`) instance key.
    fn endpoint(&self) -> Result<(String, Option<String>, Option<String>)> {
        let home = self.data_dir();
        let (url, key) = match &self.cli.url {
            Some(u) => (u.clone(), None),
            None => match config::read_endpoint(&home) {
                Ok(ep) => (ep.url, Some(ep.instance_key).filter(|k| !k.is_empty())),
                Err(e) if e.code == accord_core::Code::NotFound => {
                    return Err(CliError::NotRunning(format!(
                        "no {}",
                        config::endpoint_file(&home).display()
                    )));
                }
                Err(e) => return Err(CliError::Other(e.message)),
            },
        };
        let token = match &self.cli.token {
            Some(t) if !t.trim().is_empty() => Some(t.trim().to_owned()),
            _ => match config::read_user_token(&home) {
                Ok(t) => Some(t),
                Err(e) if e.code == accord_core::Code::NotFound => {
                    return Err(CliError::Other(format!(
                        "no user token at {} (accordd creates it on first start); pass --token or set ACCORD_TOKEN",
                        config::user_token_file(&home).display()
                    )));
                }
                Err(e) => return Err(CliError::Other(e.message)),
            },
        };
        Ok((url, token, key))
    }

    async fn call(&self, tool: &str, args: Value) -> Result<Value> {
        #[cfg(target_os = "macos")]
        autostart::ensure(&self.cli, &self.data_dir()).await?;
        self.call_existing(tool, args).await
    }

    async fn call_existing(&self, tool: &str, args: Value) -> Result<Value> {
        let (url, token, key) = self.endpoint()?;
        // Never send the token to whatever now listens on a stale URL.
        if let Some(key) = &key {
            accord_mcp::verify_instance(&url, key).await?;
        }
        let c = Client::connect(&url, token.as_deref()).await?;
        let r = c.call(tool, args).await;
        c.close().await;
        Ok(r?)
    }

    fn out(&mut self, v: &Value) -> Result<()> {
        let s = if self.cli.pretty {
            serde_json::to_string_pretty(v)
        } else {
            serde_json::to_string(v)
        }
        .map_err(|e| CliError::Other(e.to_string()))?;
        writeln!(self.io.stdout, "{s}")?;
        Ok(())
    }

    fn text(&mut self, s: &str) -> Result<()> {
        self.io.stdout.write_all(s.as_bytes())?;
        Ok(())
    }

    async fn print_call(&mut self, tool: &str, args: Value) -> Result<()> {
        let v = self.call(tool, args).await?;
        self.out(&v)
    }

    async fn dispatch(&mut self) -> Result<()> {
        // Take the command out so `self` stays usable.
        let cmd = std::mem::replace(&mut self.cli.cmd, Cmd::Version);
        match cmd {
            Cmd::Version => self.text(&format!("accord {VERSION}\n")),
            Cmd::Doctor { repo } => self.doctor(repo.as_deref()).await,
            Cmd::Status => {
                let st = self.call("accord_status", json!({})).await?;
                if self.cli.pretty {
                    let rows = [
                        ("version", "version"),
                        ("instance", "instance"),
                        ("data dir", "data_dir"),
                        ("started", "started_at"),
                        ("scheduler", "scheduler_on"),
                        ("running jobs", "running_jobs"),
                        ("queued jobs", "queued_jobs"),
                        ("open questions", "open_questions"),
                        ("last event", "last_event_seq"),
                    ];
                    let table: Vec<Vec<String>> = rows
                        .iter()
                        .map(|(label, k)| vec![(*label).to_owned(), plain(&st[*k])])
                        .collect();
                    let t = render_table(&[], &table);
                    self.text(&t)
                } else {
                    self.out(&st)
                }
            }
            Cmd::Objective(c) => self.objective(c).await,
            Cmd::Board { objective, view } => {
                let mut a = json!({"objective_id": objective});
                if let Some(v) = view {
                    a["view"] = json!(v);
                }
                self.print_call("accord_board", a).await
            }
            Cmd::Snapshot { objective, kinds } => {
                let mut a = json!({"objective_id": objective});
                if !kinds.is_empty() {
                    a["kinds"] = json!(kinds);
                }
                self.print_call("accord_snapshot", a).await
            }
            Cmd::Questions { objective, all } => {
                let mut a = json!({"include_closed": all});
                if let Some(o) = objective {
                    a["objective_id"] = json!(o);
                }
                let v = self.call("accord_questions", a).await?;
                let qs = v["questions"].as_array().cloned().unwrap_or_default();
                if self.cli.pretty {
                    let t = render_questions(&qs);
                    self.text(&t)
                } else {
                    self.out(&Value::Array(qs))
                }
            }
            Cmd::Ask {
                objective,
                question,
                wait,
            } => {
                let mut a = json!({"objective_id": objective, "question": question});
                opt(&mut a, "wait_seconds", wait);
                self.print_call("accord_ask_manager", a).await
            }
            Cmd::Answer {
                question,
                option,
                text,
                value,
                expected_rev,
                request_id,
            } => {
                if option.is_none() && text.is_none() && value.is_none() {
                    return Err(CliError::Usage(
                        "answer: give --option, --text or --value".into(),
                    ));
                }
                let mut a = json!({"question_id": question});
                if let Some(v) = value {
                    let v: Value = serde_json::from_str(&v).map_err(|e| {
                        CliError::Usage(format!("answer: --value is not JSON: {e}"))
                    })?;
                    a["value"] = v;
                }
                opt(&mut a, "option_key", option);
                opt(&mut a, "text", text);
                opt(&mut a, "expected_rev", expected_rev);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_answer_question", a).await
            }
            Cmd::Criterion(c) => self.criterion(c).await,
            Cmd::Decide {
                record,
                rev,
                verdict,
                rationale,
                commit,
                conditions,
                request_id,
            } => {
                let mut a = json!({"target_id": record, "target_rev": rev, "verdict": verdict, "rationale": rationale});
                opt(&mut a, "candidate_commit", commit);
                if !conditions.is_empty() {
                    a["conditions"] = json!(conditions);
                }
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_decide", a).await
            }
            Cmd::Exception(c) => self.exception(c).await,
            Cmd::Finding(c) => self.finding(c).await,
            Cmd::Events {
                consumer,
                objective,
                limit,
                after,
                important,
                ack,
                wait,
            } => {
                let mut a = json!({"consumer": consumer});
                opt(&mut a, "objective_id", objective.clone());
                opt(&mut a, "limit", limit);
                opt(&mut a, "after", after);
                if important {
                    a["important_only"] = json!(true);
                }
                opt(&mut a, "wait_seconds", wait);
                let page = self.call("accord_events", a).await?;
                if self.cli.pretty {
                    let t = render_events(&page, important);
                    self.text(&t)?;
                } else {
                    self.out(&page)?;
                }
                let events = page["events"].as_array().map_or(0, Vec::len);
                let next = page["next_seq"].as_i64().unwrap_or(0);
                let start = after.unwrap_or_else(|| page["cursor"].as_i64().unwrap_or(0));
                if ack && (events > 0 || (important && next > start)) {
                    let mut a = json!({"consumer": consumer, "seq": next});
                    opt(&mut a, "objective_id", objective);
                    let r = self.call("accord_ack", a).await?;
                    writeln!(
                        self.io.stderr,
                        "acknowledged through seq {next} (cursor {})",
                        plain(&r["cursor"])
                    )?;
                }
                Ok(())
            }
            Cmd::Ack {
                consumer,
                seq,
                objective,
            } => {
                let mut a = json!({"consumer": consumer, "seq": seq});
                opt(&mut a, "objective_id", objective);
                self.print_call("accord_ack", a).await
            }
            Cmd::Record { id, history } => {
                self.print_call("accord_record", json!({"id": id, "history": history}))
                    .await
            }
            Cmd::Activity { objective } => {
                self.print_call("accord_activity", json!({"objective_id": objective}))
                    .await
            }
            Cmd::Artifact(c) => self.artifact(c).await,
            Cmd::Retry {
                job,
                objective,
                request_id,
            } => {
                let mut a =
                    json!({"objective_id": objective, "action": "retry_job", "job_id": job});
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_control", a).await
            }
            Cmd::Report { file, request_id } => {
                let mut b = Vec::new();
                if file == "-" {
                    self.io.stdin.read_to_end(&mut b)?;
                } else {
                    b = std::fs::read(&file)
                        .map_err(|e| CliError::Other(format!("{file}: {e}")))?;
                }
                let mut v: Value = serde_json::from_slice(&b)
                    .map_err(|e| CliError::Usage(format!("report: invalid JSON: {e}")))?;
                if !v.is_object() {
                    return Err(CliError::Usage(
                        "report: the file must hold a JSON object".into(),
                    ));
                }
                if let Some(r) = request_id {
                    v["request_id"] = json!(r);
                }
                if let Some(m) = v.as_object_mut() {
                    m.retain(|_, x| !x.is_null());
                }
                self.print_call("accord_report", v).await
            }
            Cmd::Backup { dir } => {
                let mut a = json!({});
                if let Some(d) = dir {
                    let abs = std::path::absolute(&d)?;
                    a["dest_dir"] = json!(abs.display().to_string());
                }
                self.print_call("accord_backup", a).await
            }
            Cmd::Config(c) => self.config(c),
            Cmd::Trust(c) => self.trust(c),
            Cmd::Client(c) => self.client_credential(c),
            Cmd::Checkpoint(c) => self.checkpoint(c),
            Cmd::Mcp => self.mcp().await,
            Cmd::Service(c) => self.service(c),
            Cmd::Connect {
                show_token,
                wsl_distro,
                wsl_user,
            } => self.connect(show_token, wsl_distro.zip(wsl_user)),
            Cmd::Plan(c) => self.plan(c).await,
            Cmd::Selector(c) => self.selector(c).await,
            Cmd::Project(c) => self.project(c).await,
            Cmd::Skill(c) => self.skill(c),
            Cmd::Ui { open, command } => self.ui(open, command).await,
        }
    }

    async fn objective(&mut self, c: ObjectiveCmd) -> Result<()> {
        match c {
            ObjectiveCmd::Create {
                title,
                description,
                repo,
                base_branch,
                criteria,
                plan,
                difficulty,
                skip,
                request_id,
            } => {
                let repo = std::path::absolute(&repo)?;
                let crits: Vec<Value> = criteria.iter().map(|s| parse_criterion(s)).collect();
                let mut a = json!({
                    "title": title,
                    "description": description,
                    "repo_path": repo.display().to_string(),
                    "criteria": crits,
                });
                opt(&mut a, "base_branch", base_branch);
                opt(&mut a, "plan", plan);
                opt(&mut a, "difficulty", difficulty);
                if !skip.is_empty() {
                    a["skip_phases"] = json!(skip);
                }
                let request_id = request_id.unwrap_or_else(accord_core::ids::new_request_id);
                eprintln!("request_id: {request_id}");
                a["request_id"] = json!(request_id);
                self.print_call("accord_start_objective", a).await
            }
            ObjectiveCmd::Plan {
                id,
                plan,
                difficulty,
                skip,
                no_skip,
                reason,
                request_id,
            } => {
                let mut a = json!({"objective_id": id});
                opt(&mut a, "plan", plan);
                opt(&mut a, "difficulty", difficulty);
                if !skip.is_empty() || no_skip {
                    a["skip_phases"] = json!(skip);
                }
                opt(&mut a, "reason", reason);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_set_plan", a).await
            }
            ObjectiveCmd::List => {
                let v = self.call("accord_list_objectives", json!({})).await?;
                let objs = v["objectives"].as_array().cloned().unwrap_or_default();
                if self.cli.pretty {
                    let rows: Vec<Vec<String>> = objs
                        .iter()
                        .map(|o| {
                            ["id", "state", "phase", "readiness", "title"]
                                .iter()
                                .map(|k| plain(&o[*k]))
                                .collect()
                        })
                        .collect();
                    let t = render_table(&["ID", "STATE", "PHASE", "READINESS", "TITLE"], &rows);
                    self.text(&t)
                } else {
                    self.out(&Value::Array(objs))
                }
            }
            ObjectiveCmd::Show { id, history } => {
                self.print_call("accord_record", json!({"id": id, "history": history}))
                    .await
            }
            ObjectiveCmd::Pause {
                id,
                reason,
                request_id,
            } => self.control(&id, "pause", reason, request_id).await,
            ObjectiveCmd::Resume { id, request_id } => {
                self.control(&id, "resume", None, request_id).await
            }
            ObjectiveCmd::Cancel {
                id,
                reason,
                request_id,
            } => self.control(&id, "cancel", reason, request_id).await,
        }
    }

    async fn control(
        &mut self,
        id: &str,
        action: &str,
        reason: Option<String>,
        request_id: Option<String>,
    ) -> Result<()> {
        let mut a = json!({"objective_id": id, "action": action});
        opt(&mut a, "reason", reason);
        opt(&mut a, "request_id", request_id);
        self.print_call("accord_control", a).await
    }

    async fn criterion(&mut self, c: CriterionCmd) -> Result<()> {
        match c {
            CriterionCmd::Add {
                objective,
                text_arg,
                text,
                optional,
                check,
                request_id,
            } => {
                let Some(text) = text.or(text_arg) else {
                    return Err(CliError::Usage(
                        "criterion add: --text (or a positional text) is required".into(),
                    ));
                };
                let mut a = json!({"objective_id": objective, "text": text, "required": !optional, "check": check});
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_add_criterion", a).await
            }
            CriterionCmd::Update {
                id,
                text,
                required,
                check,
                expected_rev,
                request_id,
            } => {
                if text.is_none() && required.is_none() && check.is_none() {
                    return Err(CliError::Usage(
                        "criterion update: give --text, --required or --check".into(),
                    ));
                }
                let mut a = json!({"criterion_id": id});
                opt(&mut a, "text", text);
                opt(&mut a, "required", required);
                opt(&mut a, "check", check);
                opt(&mut a, "expected_rev", expected_rev);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_update_criterion", a).await
            }
            CriterionCmd::Remove {
                id,
                reason,
                expected_rev,
                request_id,
            } => {
                let mut a = json!({"criterion_id": id});
                opt(&mut a, "reason", reason);
                opt(&mut a, "expected_rev", expected_rev);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_remove_criterion", a).await
            }
        }
    }

    async fn exception(&mut self, c: ExceptionCmd) -> Result<()> {
        match c {
            ExceptionCmd::Accept {
                objective,
                criteria,
                findings,
                rationale,
                request_id,
            } => {
                if criteria.is_empty() && findings.is_empty() {
                    return Err(CliError::Usage(
                        "exception accept: name at least one --criterion or --finding".into(),
                    ));
                }
                let mut a = json!({"objective_id": objective, "criteria": criteria, "findings": findings, "rationale": rationale});
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_accept_exception", a).await
            }
            ExceptionCmd::Revoke {
                id,
                reason,
                expected_rev,
                request_id,
            } => {
                let mut a = json!({"exception_id": id});
                opt(&mut a, "reason", reason);
                opt(&mut a, "expected_rev", expected_rev);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_revoke_exception", a).await
            }
        }
    }

    async fn finding(&mut self, c: FindingCmd) -> Result<()> {
        match c {
            FindingCmd::Open {
                objective,
                title,
                detail,
                route,
                severity,
                task,
                phase,
                criteria,
                request_id,
            } => {
                let mut a = json!({"objective_id": objective, "title": title, "detail": detail, "route": route, "severity": severity});
                opt(&mut a, "task_id", task);
                opt(&mut a, "phase", phase);
                if !criteria.is_empty() {
                    a["criteria"] = json!(criteria);
                }
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_report_finding", a).await
            }
            FindingCmd::Dismiss {
                id,
                reason,
                expected_rev,
                request_id,
            } => {
                let mut a = json!({"finding_id": id, "reason": reason});
                opt(&mut a, "expected_rev", expected_rev);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_dismiss_finding", a).await
            }
            FindingCmd::Resolve {
                id,
                reason,
                expected_rev,
                request_id,
            } => {
                let mut a = json!({"finding_id": id});
                opt(&mut a, "reason", reason);
                opt(&mut a, "expected_rev", expected_rev);
                opt(&mut a, "request_id", request_id);
                self.print_call("accord_resolve_finding", a).await
            }
        }
    }

    async fn artifact(&mut self, c: ArtifactCmd) -> Result<()> {
        match c {
            ArtifactCmd::Get { sha256, output } => {
                let v = self
                    .call("accord_evidence", json!({"sha256": sha256, "raw": true}))
                    .await?;
                let b = base64::decode(v["content_base64"].as_str().unwrap_or_default())
                    .map_err(CliError::Other)?;
                match output {
                    Some(p) if p.as_os_str() != "-" => write_private(&p, &b)?,
                    _ => self.io.stdout.write_all(&b)?,
                }
                Ok(())
            }
            ArtifactCmd::Put {
                file,
                name,
                media_type,
            } => {
                use accord_core::service::MAX_UPLOAD_BYTES;
                let mut b = Vec::new();
                std::fs::File::open(&file)
                    .map_err(|e| CliError::Other(format!("{}: {e}", file.display())))?
                    .take(MAX_UPLOAD_BYTES as u64 + 1)
                    .read_to_end(&mut b)?;
                if b.len() > MAX_UPLOAD_BYTES {
                    return Err(CliError::Usage(format!(
                        "artifact exceeds {MAX_UPLOAD_BYTES} bytes"
                    )));
                }
                let name = name.unwrap_or_else(|| {
                    file.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "artifact".into())
                });
                let media_type = media_type.or_else(|| guess_media_type(&file, &b));
                let mut a = json!({"name": name, "content_base64": base64::encode(&b)});
                opt(&mut a, "media_type", media_type);
                self.print_call("accord_put_artifact", a).await
            }
        }
    }

    fn config(&mut self, c: ConfigCmd) -> Result<()> {
        let home = self.data_dir();
        match c {
            ConfigCmd::Path => {
                let t = format!(
                    "data dir: {}\nconfig:   {}\nendpoint: {}\ntoken:    {}\nlock:     {}\n",
                    home.display(),
                    config::config_path(&home).display(),
                    config::endpoint_file(&home).display(),
                    config::user_token_file(&home).display(),
                    config::lock_file(&home).display(),
                );
                self.text(&t)
            }
            ConfigCmd::Show => {
                let cfg = config::load(&home).map_err(|e| CliError::Other(e.message))?;
                let s = serde_json::to_string_pretty(&cfg)
                    .map_err(|e| CliError::Other(e.to_string()))?;
                self.text(&format!("{s}\n"))
            }
            ConfigCmd::Validate => {
                let cfg = config::load(&home).map_err(|e| CliError::Other(e.message))?;
                cfg.validate().map_err(|e| CliError::Other(e.message))?;
                self.text(&format!("{}: ok\n", config::config_path(&home).display()))
            }
        }
    }

    async fn mcp(&mut self) -> Result<()> {
        #[cfg(target_os = "macos")]
        autostart::ensure(&self.cli, &self.data_dir()).await?;
        let home = self.data_dir();
        let url = self.cli.url.clone();
        let token = self.cli.token.clone().filter(|t| !t.trim().is_empty());
        let resolve: accord_mcp::EndpointResolver = Arc::new(move || {
            let (u, key) = match &url {
                Some(u) => (u.clone(), None),
                None => {
                    let ep = config::read_endpoint(&home).map_err(|e| {
                        ToolError::new(
                            codes::UNAVAILABLE,
                            format!("accordd is not running ({}). {START_HINT}", e.message),
                        )
                    })?;
                    (ep.url, Some(ep.instance_key).filter(|k| !k.is_empty()))
                }
            };
            let t = match &token {
                Some(t) => Some(t.clone()),
                None => Some(config::read_user_token(&home).map_err(|e| {
                    ToolError::new(
                        codes::UNAVAILABLE,
                        format!("no user token ({}). {START_HINT}", e.message),
                    )
                })?),
            };
            Ok(accord_mcp::Upstream {
                url: u,
                token: t,
                instance_key: key,
            })
        });
        accord_mcp::run_stdio_bridge_resolving(resolve, tokio::io::stdin(), tokio::io::stdout())
            .await
            .map_err(|e| CliError::Other(e.to_string()))
    }

    fn service(&mut self, c: ServiceCmd) -> Result<()> {
        let data = std::path::absolute(self.data_dir())?;
        let home = user_home();
        match c {
            ServiceCmd::Unit { label, accordd } => {
                let bin = find_accordd(accordd)?;
                let unit = linux_service::unit(&label, &bin, &data).map_err(CliError::Other)?;
                self.text(&unit)
            }
            ServiceCmd::Plist { label, accordd } => {
                let bin = find_accordd(accordd)?;
                let x = launchd::plist(&label, &bin, &data, home.as_deref());
                self.text(&x)
            }
            ServiceCmd::Install { label, accordd } => {
                let bin = find_accordd(accordd)?;
                let home = home
                    .ok_or_else(|| CliError::Other("cannot determine the home directory".into()))?;
                #[cfg(target_os = "linux")]
                let t = {
                    let p = linux_service::install(&label, &bin, &data, &home)
                        .map_err(CliError::Other)?;
                    format!("installed {label} ({})\n", p.display())
                };
                #[cfg(not(target_os = "linux"))]
                let p = launchd::install(&label, &bin, &data, &home).map_err(CliError::Other)?;
                #[cfg(not(target_os = "linux"))]
                let t = format!(
                    "installed {label} ({}); logs in {}\n",
                    p.display(),
                    launchd::log_dir(&data).display()
                );
                #[cfg(target_os = "macos")]
                autostart::set_disabled(&home, &label, false)?;
                self.text(&t)
            }
            ServiceCmd::Uninstall { label } => {
                let home = home
                    .ok_or_else(|| CliError::Other("cannot determine the home directory".into()))?;
                #[cfg(target_os = "linux")]
                linux_service::uninstall(&label, &home).map_err(CliError::Other)?;
                #[cfg(not(target_os = "linux"))]
                launchd::uninstall(&label, &home).map_err(CliError::Other)?;
                #[cfg(target_os = "macos")]
                autostart::set_disabled(&home, &label, true)?;
                self.text(&format!("uninstalled {label}\n"))
            }
            ServiceCmd::Status { label } => {
                #[cfg(target_os = "linux")]
                let out = linux_service::status(&label).map_err(CliError::Other)?;
                #[cfg(not(target_os = "linux"))]
                let out = launchd::status(&label).map_err(CliError::Other)?;
                self.text(&format!("{out}\n"))
            }
        }
    }

    fn client_credential(&mut self, cmd: ClientCmd) -> Result<()> {
        use accord_core::client_token;
        if self.cli.url.is_some() || self.cli.token.is_some() {
            return Err(CliError::Usage(
                "manage credentials locally with --home. Omit --url and --token and unset ACCORD_TOKEN.".into(),
            ));
        }
        let home = self.data_dir();
        let response = match cmd {
            ClientCmd::Issue {
                name,
                read_only,
                repo,
            } => {
                let issued = if read_only {
                    client_token::issue_viewer(&home, &name, repo.as_deref())
                } else {
                    client_token::issue(&home, &name)
                };
                issued.map(|token| json!({"name": name, "token": token}))
            }
            ClientCmd::List => client_token::list(&home).map(|names| json!({"clients": names})),
            ClientCmd::Revoke { name } => client_token::revoke(&home, &name)
                .map(|revoked| json!({"name": name, "revoked": revoked})),
        }
        .map_err(|e| CliError::Other(e.to_string()))?;
        self.out(&response)
    }

    fn connect(&mut self, show_token: bool, wsl: Option<(String, String)>) -> Result<()> {
        let home = std::path::absolute(self.data_dir())?;
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .map_or_else(|| "accord".to_owned(), |p| p.display().to_string());
        let url = self
            .cli
            .url
            .clone()
            .or_else(|| config::read_endpoint(&home).ok().map(|e| e.url));
        let token_file = config::user_token_file(&home);
        if let Some(endpoint) = &url {
            accord_mcp::check_local_url(endpoint)?;
        }
        let token = if show_token {
            self.cli
                .token
                .clone()
                .or_else(|| config::read_user_token(&home).ok())
        } else {
            None
        };
        let bearer = format!("Bearer {}", token.as_deref().unwrap_or("<client token>"));
        let home_s = home.display().to_string();
        let codex = format!(
            "codex mcp add accord -- {} --home {} mcp",
            shell_quote(&exe),
            shell_quote(&home_s)
        );
        let hermes = json!({"mcp_servers":{"accord":{
            "command":exe, "args":["--home",home_s,"mcp"]
        }}});
        let claude_code = format!(
            "claude mcp add accord --scope user -e ACCORD_HOME={} -- {} mcp",
            shell_quote(&home_s),
            shell_quote(&exe)
        );
        let url_s = url
            .clone()
            .unwrap_or_else(|| "<accordd is not running: no endpoint.json>".into());
        let claude_code_http = format!(
            "claude mcp add --transport http accord {} --header {}",
            shell_quote(&url_s),
            shell_quote(&format!("Authorization: {bearer}"))
        );
        let mut v = json!({
            "codex": codex,
            "hermes": hermes,
            "claude_desktop": {
                "mcpServers": {
                    "accord": {
                        "command": exe,
                        "args": ["mcp"],
                        "env": {"ACCORD_HOME": home_s},
                    }
                }
            },
            "claude_code": claude_code,
            "claude_code_http": claude_code_http,
            "http": {
                "url": url,
                "headers": {"Authorization": bearer},
                "token_file": token_file.display().to_string(),
            },
            "notes": [
                "stdio (`accord mcp`) works even while accordd is down and follows it across restarts; prefer it for desktop apps.",
                "The HTTP URL changes if accordd has to pick another port; the stdio form does not.",
                "For direct HTTP use accord client issue NAME. It grants full user MCP access by default. Add --read-only and optionally --repo PATH for a viewer. Keep the returned token private.",
            ],
        });
        if let Some((distro, user)) = wsl {
            if [&distro, &user].iter().any(|v| {
                v.trim().is_empty() || v.starts_with('-') || v.chars().any(char::is_control)
            }) {
                return Err(CliError::Usage(
                    "provide the WSL distribution and Linux user names".into(),
                ));
            }
            // Windows clients launch wsl.exe directly, without a shell. The
            // owner token and all project paths stay inside the distribution.
            v["windows_stdio"] = json!({
                "command":"wsl.exe",
                "args":["--distribution",distro,"--user",user,"--exec",exe,"--home",home_s,"mcp"],
            });
        }
        if self.cli.pretty {
            let desktop = serde_json::to_string_pretty(&v["claude_desktop"])
                .map_err(|e| CliError::Other(e.to_string()))?;
            let t = format!(
                "Claude Desktop (claude_desktop_config.json):\n{desktop}\n\nClaude Code (stdio):\n  {claude_code}\n\nClaude Code (HTTP):\n  {claude_code_http}\n\nHTTP: {url_s}\n  Authorization: {bearer}\n"
            );
            self.text(&t)?;
            self.text(&format!(
                "\nCodex (stdio)\n  {codex}\n\nHermes (config.yaml)\n{hermes}\n"
            ))?;
            if let Some(entry) = v.get("windows_stdio") {
                self.text(&format!("\nWindows client (stdio)\n{entry}\n"))?;
            }
            Ok(())
        } else {
            self.out(&v)
        }
    }
}

// ---------------------------------------------------------------- helpers

/// Sets `a[k]` when `v` is present.
fn opt<T: serde::Serialize>(a: &mut Value, k: &str, v: Option<T>) {
    if let Some(v) = v
        && let Ok(x) = serde_json::to_value(v)
    {
        a[k] = x;
    }
}

/// `"optional:unit:text"` → `{text, required, check}`. Prefixes:
/// `optional:` / `required:` and `unit:` / `manual:` / `system:`.
pub fn parse_criterion(s: &str) -> Value {
    let mut required = true;
    let mut check = "system";
    let mut s = s;
    loop {
        if let Some(r) = s.strip_prefix("optional:") {
            required = false;
            s = r;
        } else if let Some(r) = s.strip_prefix("required:") {
            required = true;
            s = r;
        } else if let Some(r) = s.strip_prefix("unit:") {
            check = "unit";
            s = r;
        } else if let Some(r) = s.strip_prefix("manual:") {
            check = "manual";
            s = r;
        } else if let Some(r) = s.strip_prefix("system:") {
            check = "system";
            s = r;
        } else {
            return json!({"text": s.trim(), "required": required, "check": check});
        }
    }
}

/// A JSON value as plain text (strings unquoted).
fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A left-aligned table with two-space gutters.
pub fn render_table(header: &[&str], rows: &[Vec<String>]) -> String {
    let cols = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut width = vec![0usize; cols];
    let all = std::iter::once(header.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
        .filter(|h| !h.is_empty())
        .chain(rows.iter().cloned())
        .collect::<Vec<_>>();
    for r in &all {
        for (i, c) in r.iter().enumerate() {
            width[i] = width[i].max(c.chars().count());
        }
    }
    let mut out = String::new();
    for r in &all {
        let mut line = String::new();
        for (i, c) in r.iter().enumerate() {
            if i + 1 == r.len() {
                line.push_str(c);
            } else {
                line.push_str(c);
                line.push_str(&" ".repeat(width[i] - c.chars().count() + 2));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn render_questions(qs: &[Value]) -> String {
    if qs.is_empty() {
        return "no open questions\n".into();
    }
    let mut out = String::new();
    for q in qs {
        out.push_str(&format!(
            "{} (rev {}, {}) [{} {}]\n  {}\n",
            plain(&q["id"]),
            plain(&q["rev"]),
            plain(&q["state"]),
            plain(&q["objective_id"]),
            plain(&q["objective_title"]),
            plain(&q["title"])
        ));
        let blocks = plain(&q["blocking"]["what"]);
        if !blocks.is_empty() {
            let mut line = format!("  blocks: {blocks}");
            let part = plain(&q["blocking"]["part"]);
            if !part.is_empty() {
                line.push_str(&format!(" ({part})"));
            }
            let agent = plain(&q["from"]["agent"]);
            if !agent.is_empty() {
                line.push_str(&format!(
                    "; asked by {agent} in phase {}",
                    plain(&q["from"]["phase"])
                ));
            }
            out.push_str(&line);
            out.push('\n');
        }
        if !plain(&q["inbox"]["manager_summary"]).is_empty() {
            out.push_str(&format!(
                "  manager: {}\n",
                plain(&q["inbox"]["manager_summary"])
            ));
        }
        if !plain(&q["context"]).is_empty() {
            out.push_str(&format!("  context: {}\n", plain(&q["context"])));
        }
        for o in q["options"].as_array().into_iter().flatten() {
            out.push_str(&format!("  - {}: {}", plain(&o["key"]), plain(&o["label"])));
            if !plain(&o["consequences"]).is_empty() {
                out.push_str(&format!(" ({})", plain(&o["consequences"])));
            }
            out.push('\n');
        }
        if !plain(&q["recommendation"]).is_empty() {
            out.push_str(&format!("  recommended: {}\n", plain(&q["recommendation"])));
        }
    }
    out
}

fn render_events(page: &Value, important: bool) -> String {
    let rows: Vec<Vec<String>> = page["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            let mut rec = plain(&e["record_id"]);
            if !rec.is_empty() {
                rec = format!("{rec}@{}", plain(&e["record_rev"]));
            }
            if important {
                let p = &e["payload"];
                let detail = ["state", "job_id", "attempt_id", "target_id"]
                    .iter()
                    .filter_map(|k| p[*k].as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                return vec![
                    plain(&e["seq"]),
                    plain(&e["at"]),
                    plain(&e["objective_id"]),
                    plain(&p["signal"]),
                    rec,
                    detail,
                ];
            }
            vec![
                plain(&e["seq"]),
                plain(&e["at"]),
                plain(&e["objective_id"]),
                plain(&e["type"]),
                rec,
                plain(&e["actor"]),
            ]
        })
        .collect();
    let mut t = render_table(
        if important {
            &["SEQ", "AT", "OBJECTIVE", "SIGNAL", "RECORD", "DETAIL"]
        } else {
            &["SEQ", "AT", "OBJECTIVE", "TYPE", "RECORD", "ACTOR"]
        },
        &rows,
    );
    t.push_str(&format!(
        "cursor={} next_seq={} more={}\n",
        plain(&page["cursor"]),
        plain(&page["next_seq"]),
        plain(&page["more"])
    ));
    t
}

/// A media type from the file extension, else text/plain for UTF-8.
fn guess_media_type(p: &Path, b: &[u8]) -> Option<String> {
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let t = match ext.as_str() {
        "txt" | "log" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "json" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        _ if std::str::from_utf8(b).is_ok() => "text/plain; charset=utf-8",
        _ => return None,
    };
    Some(t.to_owned())
}

fn write_private(p: &Path, b: &[u8]) -> Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o
        .open(p)
        .map_err(|e| CliError::Other(format!("{}: {e}", p.display())))?;
    f.write_all(b)?;
    Ok(())
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
}

/// `--accordd`, else `accordd` next to this executable, else on `$PATH`.
fn find_accordd(given: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = given {
        return Ok(std::path::absolute(p)?);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Ok(exe) = exe.canonicalize()
        && let Some(dir) = exe.parent()
    {
        let cand = dir.join("accordd");
        if accord_core::storage::require_executable(&cand).is_ok() {
            #[cfg(target_os = "macos")]
            return Ok(autostart::stable_path(cand));
            #[cfg(not(target_os = "macos"))]
            return Ok(cand);
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            let cand = d.join("accordd");
            if accord_core::storage::require_executable(&cand).is_ok() {
                return Ok(std::path::absolute(cand)?);
            }
        }
    }
    Err(CliError::Other(
        "cannot find the accordd binary next to accord or on $PATH; pass --accordd PATH".into(),
    ))
}

/// Single-quotes `s` for a POSIX shell when needed.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-=:@%+,".contains(c))
    {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_prefixes() {
        assert_eq!(
            parse_criterion("optional:unit: has tests "),
            json!({"text": "has tests", "required": false, "check": "unit"})
        );
        assert_eq!(
            parse_criterion("works"),
            json!({"text": "works", "required": true, "check": "system"})
        );
        assert_eq!(
            parse_criterion("manual:required:looks ok"),
            json!({"text": "looks ok", "required": true, "check": "manual"})
        );
    }

    #[test]
    fn quoting_and_tables() {
        assert_eq!(shell_quote("/usr/bin/accord"), "/usr/bin/accord");
        assert_eq!(shell_quote("/a b/it's"), "'/a b/it'\\''s'");
        let t = render_table(&["A", "BB"], &[vec!["xxx".into(), "y".into()]]);
        assert_eq!(t, "A    BB\nxxx  y\n");
    }

    #[test]
    fn media_types() {
        assert_eq!(
            guess_media_type(Path::new("a.png"), b"\x89PNG").as_deref(),
            Some("image/png")
        );
        assert_eq!(
            guess_media_type(Path::new("a"), b"hello").as_deref(),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(guess_media_type(Path::new("a"), &[0xff, 0xfe]), None);
    }
}
