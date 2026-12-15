//! The script a fake worker follows. The tests write it to a JSON file; the
//! `fakeworker` binary reads it (path in [`ENV_VAR`]) and keeps its per-run
//! state in a directory next to it. Shared by both so they agree on the
//! format.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Environment variable holding the scenario file path.
pub const ENV_VAR: &str = "ACCORD_FAKE_SCENARIO";

/// Job kinds as the fake worker names them (the service's strings).
pub mod job {
    pub const RESEARCH: &str = "research";
    pub const DESIGN: &str = "design";
    pub const CHALLENGE: &str = "challenge";
    pub const PLAN: &str = "plan";
    pub const PLAN_CHECK: &str = "plan_check";
    pub const IMPLEMENT: &str = "implement";
    pub const REVIEW: &str = "review";
    pub const INTEGRATE: &str = "integrate";
    pub const VERIFY: &str = "verify";
    pub const SELECT: &str = "select";
    pub const CUSTOM: &str = "custom";
    pub const CUSTOM_CHECK: &str = "custom_check";
    pub const SUPPLY: &str = "supply";
    pub const CONSULT: &str = "consult";
    pub const MANAGE: &str = "manage";
}

/// Misbehaviours a [`Crash`] entry can ask for.
pub mod mode {
    /// Check in, then exit with status 3 without reporting anything.
    pub const EXIT: &str = "exit";
    /// Check in, then print text that is not a report and exit 0.
    pub const GARBAGE: &str = "garbage";
    /// Do all the real work, claim success in the final message, never call
    /// the terminal tool, exit 0.
    pub const SILENT: &str = "silent";
    /// Before working, call every tool the persona does not see and record
    /// the error codes (the run then continues normally).
    pub const OFF_PERSONA: &str = "off_persona";
    /// Call the terminal tool a second time with identical arguments.
    pub const DOUBLE: &str = "double";
    /// Call the terminal tool a second time with different arguments.
    pub const DOUBLE_DIFF: &str = "double_diff";
    /// Report normally, then exit with status 7.
    pub const EXIT_AFTER: &str = "exit_after";
    /// Save the attempt token to `<state>/tokens/` so the test can replay it.
    pub const STASH_TOKEN: &str = "stash_token";
    /// Pass a bogus `commit` argument to the terminal tool first.
    pub const BOGUS_COMMIT: &str = "bogus_commit";
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QOption {
    pub key: String,
    pub label: String,
    pub consequences: String,
}

/// A question the worker asks the user.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Question {
    pub title: String,
    pub context: String,
    pub options: Vec<QOption>,
    pub recommendation: String,
    /// When true the question is scoped to the worker's own task
    /// (`blocks=[task id]`); otherwise `blocks` is empty (for implementers
    /// and reviewers the service then defaults it to their task anyway).
    #[serde(default)]
    pub blocks_task: bool,
    /// What the answer blocks (`nothing`, `part` or `result`); empty sends
    /// no mode (the service's default, `result`).
    #[serde(default)]
    pub blocks: String,
    /// The part of the work it blocks (`blocks: part`).
    #[serde(default)]
    pub part: String,
}

/// A consultation the worker asks (`accord_consult`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConsultAsk {
    pub phase: String,
    pub question: String,
    /// `nothing`, `part` or `result` (empty: the default, `result`).
    #[serde(default)]
    pub blocks: String,
    #[serde(default)]
    pub part: String,
}

/// How a consulted agent answers its Nth consult job (the last repeats).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConsultReply {
    #[serde(default)]
    pub answer: String,
    /// For a dispute: `side_with_author`, `side_with_checker` or
    /// `guidance` (the default).
    #[serde(default)]
    pub ruling: String,
    /// A consultation it asks onward first (on its first run only); its
    /// answer then waits for that ticket (the run parks).
    #[serde(default)]
    pub onward: Option<ConsultAsk>,
}

/// A tool call a fake worker makes on its own, once, just before the
/// terminal call of a matching run (a probe of the contract: its outcome is
/// recorded in the trace's `raw`, the run goes on whatever it was).
///
/// String values of `args` may carry placeholders: `{objective_id}`,
/// `{job_id}`, `{task_id}`, `{head}` (the work directory's HEAD),
/// `{crit:N}` (the Nth criterion), `{rec:<kind>}` / `{rec:<kind>:<key>}`
/// (the first matching record of the check-in) and `{q:<text>}` (the open
/// question whose title contains `text`, manager only).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawCall {
    /// A label for the trace.
    pub name: String,
    /// Job kind it applies to.
    pub job: String,
    /// The phase id (custom jobs, consult, supply) or task key; empty = any.
    #[serde(default)]
    pub phase: String,
    /// The Nth matching run makes the call (0 = the first); -1 = every run.
    #[serde(default)]
    pub run: i64,
    pub tool: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

/// What the manager does in its Nth run (the last repeats).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManagerRun {
    /// Answer the open agent questions from the record (ability
    /// `answer_from_record`), citing the objective's first decision.
    #[serde(default)]
    pub answer_from_record: bool,
    /// Approve the open phase-approval questions (ability `approve_phases`).
    #[serde(default)]
    pub approve_phases: bool,
    /// The reply text (default: a status line).
    #[serde(default)]
    pub reply: String,
    /// Approve the open interface requests (ability `approve_interfaces`).
    #[serde(default)]
    pub approve_interfaces: bool,
    /// Write a digest for every finished phase it was asked about (ability
    /// `digest`).
    #[serde(default)]
    pub digest: bool,
    /// Rule every open dispute put to the manager (ability `rule_disputes`)
    /// with this ruling (`side_with_author`, `side_with_checker`,
    /// `guidance`); empty: rule none.
    #[serde(default)]
    pub rule: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Section {
    pub key: String,
    pub title: String,
    pub body: String,
}

/// What the architect proposes in its Nth design call (the last entry
/// repeats).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DesignRound {
    pub sections: Vec<Section>,
    pub rationale: String,
    #[serde(default)]
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanTask {
    pub key: String,
    pub title: String,
    pub description: String,
    /// Substrings of criterion texts; the worker resolves them to the
    /// criterion IDs it finds in its check-in.
    pub criteria: Vec<String>,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub tests: String,
}

/// What the implementer does on its Nth call for one task (the last entry
/// repeats).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImplRound {
    /// Path -> full content, written in the worktree (`{task_key}` in the
    /// content is replaced by the task's key).
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// Paths removed.
    #[serde(default)]
    pub delete: Vec<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub blocker: String,
    /// Leave the work uncommitted: the service commits it on submit.
    #[serde(default)]
    pub no_commit: bool,
    #[serde(default)]
    pub questions: Vec<Question>,
    /// After asking its questions, wait for this gate, check in again
    /// (the trace's `tickets_after`) and only then submit: an agent that
    /// keeps working while a question blocking part of its work is open.
    #[serde(default)]
    pub then_gate: String,
}

/// A shell command the tester runs for every criterion whose text contains
/// `match_`. Exit status 0 is a pass; anything else a fail.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Check {
    #[serde(rename = "match")]
    pub match_: String,
    pub command: String,
}

/// Makes matching jobs block (after checking in, before doing anything)
/// until the test creates `<state>/gates/<name>`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Gate {
    pub job: String,
    /// Task key prefix, implement/review only.
    #[serde(default)]
    pub key_prefix: String,
    /// Let the first `skip` matching runs through.
    #[serde(default)]
    pub skip: i64,
    pub name: String,
}

/// Makes the first `times` matching runs (0 = every run) misbehave; see
/// [`mode`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Crash {
    pub job: String,
    #[serde(default)]
    pub key_prefix: String,
    #[serde(default)]
    pub times: i64,
    pub mode: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scenario {
    /// When non-empty every trace line records whether the job's prompt
    /// contained it (used to follow a user's answer into later prompts).
    #[serde(default)]
    pub marker: String,
    /// Makes reviewers and testers leave an uncommitted file in their
    /// disposable checkout, which must never reach any candidate.
    #[serde(default)]
    pub scribble: bool,
    #[serde(default)]
    pub research_summary: String,
    #[serde(default)]
    pub design: Vec<DesignRound>,
    /// Verdict of the Nth challenge call (the last repeats; default approve).
    #[serde(default)]
    pub challenger_verdicts: Vec<String>,
    pub plan: Vec<PlanTask>,
    #[serde(default)]
    pub plan_check_verdicts: Vec<String>,
    /// Keyed by task key; a key ending in `*` is a prefix match (used for
    /// the coordinator's corrective tasks `fix-...`; their runs are counted
    /// across all tasks of the prefix, so the Nth corrective run takes the
    /// Nth entry).
    pub implement: BTreeMap<String, Vec<ImplRound>>,
    /// Per task key (or prefix*): verdict of the Nth review of that task.
    /// Reviewers also always run `make test` and challenge when it fails,
    /// whatever the script says.
    #[serde(default)]
    pub review_verdicts: BTreeMap<String, Vec<String>>,
    /// Per task key (or prefix*): whether the Nth review also opens a
    /// blocking finding before submitting its verdict.
    #[serde(default)]
    pub review_blocking: BTreeMap<String, Vec<bool>>,
    pub checks: Vec<Check>,
    /// The tester opens a blocking code finding naming each criterion whose
    /// check failed.
    #[serde(default)]
    pub open_findings: bool,
    #[serde(default)]
    pub gates: Vec<Gate>,
    #[serde(default)]
    pub crashes: Vec<Crash>,
    /// The selector's difficulty (default medium).
    #[serde(default)]
    pub select_difficulty: String,
    /// Optional phases the selector asks to skip.
    #[serde(default)]
    pub select_skip: Vec<String>,
    /// Per custom `document` phase id: verdict of the Nth check of that
    /// phase's document (the last repeats; default approve).
    #[serde(default)]
    pub custom_verdicts: BTreeMap<String, Vec<String>>,
    /// Per custom `document` phase id: the `data` objects its author tries,
    /// in order, in each run until one is accepted (a refused one is
    /// recorded in the trace's `refusals`). Default: `{phase, round}`.
    #[serde(default)]
    pub custom_data: BTreeMap<String, Vec<serde_json::Value>>,
    /// Per phase id: the `accord_request_interface` arguments the phase's
    /// author sends in its first run, before its terminal call (outcomes
    /// in the trace's `interface`).
    #[serde(default)]
    pub interface_requests: BTreeMap<String, Vec<serde_json::Value>>,
    /// Per field name: the value a `supply` job publishes with
    /// `accord_supply_field` (default: a string naming the field).
    #[serde(default)]
    pub supply_values: BTreeMap<String, serde_json::Value>,
    /// The `data` every implementer passes with `accord_submit_task`.
    #[serde(default)]
    pub implement_data: Option<serde_json::Value>,
    /// Per asking phase id: the consultations its author asks in the
    /// phase's first run, before its terminal call (outcomes in the
    /// trace's `consults`).
    #[serde(default)]
    pub consults: BTreeMap<String, Vec<ConsultAsk>>,
    /// Per consulted phase id: how its author answers the Nth consult job.
    #[serde(default)]
    pub consult_replies: BTreeMap<String, Vec<ConsultReply>>,
    /// What the manager does in its Nth run.
    #[serde(default)]
    pub manager: Vec<ManagerRun>,
    /// Probes: tool calls made just before the terminal call.
    #[serde(default)]
    pub raw_calls: Vec<RawCall>,
}

impl Scenario {
    /// Stores the scenario as JSON at `path` (creating its directory).
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let b = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, b)
    }

    /// Reads a scenario file.
    pub fn load(path: &Path) -> std::io::Result<Scenario> {
        let b = std::fs::read(path)?;
        serde_json::from_slice(&b).map_err(std::io::Error::other)
    }
}

/// The outcome of one [`RawCall`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawOutcome {
    pub name: String,
    pub tool: String,
    pub ok: bool,
    /// The tool error code (empty when `ok`).
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
    /// `details.problems[].path` of a validation refusal.
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub details: serde_json::Value,
    #[serde(default)]
    pub result: serde_json::Value,
}

/// One line of the fake worker's trace file (JSON lines), written when a
/// run ends.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraceLine {
    pub job: String,
    pub persona: String,
    pub provider: String,
    pub session: String,
    pub resume: bool,
    pub workdir: String,
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub task_key: String,
    #[serde(default)]
    pub round: i64,
    /// `ok` when the run completed as scripted; otherwise the crash mode or
    /// `error: ...`.
    #[serde(default)]
    pub mode: String,
    /// Modifier modes that were active (see [`mode`]).
    #[serde(default)]
    pub modes: Vec<String>,
    /// implement: files tracked in the worktree at the start.
    #[serde(default)]
    pub tree: Vec<String>,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub result: String,
    #[serde(default)]
    pub marker: bool,
    /// verify: the prompt mentioned tasks or implementer summaries.
    #[serde(default)]
    pub leak: bool,
    /// The prompt carried "Previous attempt" feedback.
    #[serde(default)]
    pub retry: bool,
    /// implement: the prompt carried review feedback.
    #[serde(default)]
    pub feedback: bool,
    /// The model of the profile the worker was launched with.
    #[serde(default)]
    pub model: String,
    /// The effort of that profile.
    #[serde(default)]
    pub effort: String,
    /// The user prompt the worker was launched with.
    #[serde(default)]
    pub prompt: String,
    /// The system prompt the worker was launched with.
    #[serde(default)]
    pub system_prompt: String,
    /// Network access granted to the launch.
    #[serde(default)]
    pub allow_network: bool,
    /// Provider tools the launch added (the invocation's `tools`).
    #[serde(default)]
    pub allow_tools: Vec<String>,
    /// Tools the launch removed (the invocation's `tools_deny`).
    #[serde(default)]
    pub deny_tools: Vec<String>,
    /// The tool names the worker saw in `tools/list`.
    #[serde(default)]
    pub tools: Vec<String>,
    /// off_persona: tool -> error code (or `ACCEPTED`).
    #[serde(default)]
    pub probes: BTreeMap<String, String>,
    /// double/double_diff: how the second terminal call ended
    /// (`replayed`, `accepted` or `error:<code>`).
    #[serde(default)]
    pub second_call: String,
    /// bogus_commit: how the call with the bogus `commit` argument ended
    /// (`error:<code>` or `accepted`) and the value used.
    #[serde(default)]
    pub bogus: String,
    /// The commit the worker passed (bogus_commit) or HEAD it saw.
    #[serde(default)]
    pub bogus_commit: String,
    /// The worktree HEAD at the time of the terminal call (implement,
    /// integrate), when the worker committed or the tree was clean.
    #[serde(default)]
    pub head: String,
    /// The accepted receipt's record IDs of the terminal call.
    #[serde(default)]
    pub records: Vec<String>,
    /// Terminal calls refused with a validation error, as
    /// `<code>:<problem paths joined by ,>`.
    #[serde(default)]
    pub refusals: Vec<String>,
    /// `inputs` of the job's checkin (JSON).
    #[serde(default)]
    pub inputs: String,
    /// How each interface request ended: `accepted`, `already_available:<path>`
    /// or `error:<code>`.
    #[serde(default)]
    pub interface: Vec<String>,
    /// The run parked (its result was refused while a request that blocks
    /// it was open).
    #[serde(default)]
    pub parked: bool,
    /// The check-in's `guidance` (JSON).
    #[serde(default)]
    pub guidance: String,
    /// The tickets in the job's checkin (JSON).
    #[serde(default)]
    pub tickets: String,
    /// implement with `then_gate`: the tickets of the second check-in.
    #[serde(default)]
    pub tickets_after: String,
    /// How each consultation the worker asked ended: the consultation id
    /// or `error:<code>`.
    #[serde(default)]
    pub consults: Vec<String>,
    /// consult: the consultation answered and the ruling given.
    #[serde(default)]
    pub consulted: String,
    /// manage: what the manager did (`answered:<question>`,
    /// `approved:<question>`, `reply`).
    #[serde(default)]
    pub manager: Vec<String>,
    /// The outcomes of the run's [`RawCall`]s, in order.
    #[serde(default)]
    pub raw: Vec<RawOutcome>,
    /// The check-in's `cursor` before and after the raw calls.
    #[serde(default)]
    pub raw_cursor: Vec<serde_json::Value>,
}

/// The trace location for a scenario file path.
pub fn trace_file(scenario_path: &Path) -> PathBuf {
    dir_of(scenario_path).join("trace.jsonl")
}

/// Where the fake worker keeps counters, gates and stashed tokens.
pub fn state_dir(scenario_path: &Path) -> PathBuf {
    dir_of(scenario_path).join("state")
}

fn dir_of(p: &Path) -> PathBuf {
    p.parent().map(Path::to_path_buf).unwrap_or_default()
}
