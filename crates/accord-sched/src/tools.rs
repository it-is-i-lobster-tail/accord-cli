//! The Accord MCP tools worker prompts tell workers to call.
//!
//! This is the one place the scheduler names tools; the tool layer
//! (`accord-mcp`) must expose exactly these names with these argument
//! shapes. The shapes mirror the `accord-core` op payloads; fields the
//! service fills itself (targets, commits, task lists, request IDs) are not
//! part of them.

use accord_core::JobKind;

/// The MCP server name workers see (Claude Code shows tools as
/// `mcp__accord__<tool>`).
pub const SERVER_NAME: &str = "accord";

/// One tool as described to a worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSpec {
    /// Tool name.
    pub name: &'static str,
    /// Argument shape, in the prompt notation
    /// `{field, list[], nested[{a, b}]}`.
    pub args: &'static str,
    /// What the tool does, for the prompt.
    pub purpose: &'static str,
}

impl ToolSpec {
    /// `name{args}` as written in prompts.
    pub fn signature(&self) -> String {
        format!("{}{}", self.name, self.args)
    }
}

/// First call of every run: returns the assignment, job, scoped snapshot
/// and event cursor.
pub const CHECKIN: ToolSpec = ToolSpec {
    name: "accord_checkin",
    args: "{}",
    purpose: "returns your assignment, your job, the scoped board snapshot and your event cursor",
};

/// Opens a finding (`finding.open`); allowed at any time.
pub const REPORT_FINDING: ToolSpec = ToolSpec {
    name: "accord_report_finding",
    args: "{title, detail, route: code|interface|assumption|product, severity: blocking|non_blocking, criteria[], task_id, phase}",
    purpose: "records a problem you found (criteria: affected criterion IDs; task_id: the affected task or empty; phase: the id of a custom phase whose result is wrong, or empty — a blocking finding naming a phase reopens it)",
};

/// Asks the user a question (`question.ask`); allowed at any time.
pub const ASK_QUESTION: ToolSpec = ToolSpec {
    name: "accord_ask_question",
    args: "{title, context, options[{key, label, consequences}], recommendation, blocks[]}",
    purpose: "raises a material ambiguity for the user (options: at least two, or none for a free-text question; blocks: IDs of tasks or criteria it blocks, empty blocks the objective, except in implement/review jobs, where empty blocks your task)",
};

/// research → `brief.put`.
pub const SUBMIT_BRIEF: ToolSpec = ToolSpec {
    name: "accord_submit_brief",
    args: "{summary, body, sources[{title, url, note}], data}",
    purpose: "submits the research brief (body in Markdown)",
};

/// design → `section.put` / `section.remove` + `baseline.propose`.
pub const PROPOSE_DESIGN: ToolSpec = ToolSpec {
    name: "accord_propose_design",
    args: "{sections[{key, title, body}], remove_sections[], rationale, data}",
    purpose: "writes the sections you create or change (complete bodies), removes the listed section keys, and proposes the resulting set as the design baseline",
};

/// challenge / plan_check / review / custom_check → `approval.submit`.
pub const SUBMIT_VERDICT: ToolSpec = ToolSpec {
    name: "accord_submit_verdict",
    args: "{verdict: approve|challenge, rationale, conditions[]}",
    purpose: "records your verdict on the subject of your job (conditions: concrete changes required before you would approve; empty when approving)",
};

/// plan → `plan.propose`.
pub const SUBMIT_PLAN: ToolSpec = ToolSpec {
    name: "accord_submit_plan",
    args: "{tasks[{key, title, description, criteria[], deps[], tests}], data}",
    purpose: "proposes the complete task plan (criteria: exact criterion IDs; deps: keys of tasks in this plan)",
};

/// implement → `task.submit`.
pub const SUBMIT_TASK: ToolSpec = ToolSpec {
    name: "accord_submit_task",
    args: "{summary, data}",
    purpose: "submits your task: the service commits anything uncommitted in your worktree and records its HEAD as the candidate",
};

/// implement → `task.block`.
pub const BLOCK_TASK: ToolSpec = ToolSpec {
    name: "accord_block_task",
    args: "{reason}",
    purpose: "reports that you cannot complete the task and why (raise a question first if a decision is missing)",
};

/// integrate → `candidate.record`.
pub const RECORD_CANDIDATE: ToolSpec = ToolSpec {
    name: "accord_record_candidate",
    args: "{build_command, build_result: pass|fail, environment, notes, data}",
    purpose: "records the integrated candidate: the service commits anything uncommitted in the integration worktree and records its HEAD",
};

/// verify → `evidence.record` (once per verified criterion; not terminal).
pub const RECORD_EVIDENCE: ToolSpec = ToolSpec {
    name: "accord_record_evidence",
    args: "{criterion_id, environment, procedure, result: pass|fail, details}",
    purpose: "records evidence for one criterion on the candidate under test",
};

/// verify → `verify.complete`.
pub const COMPLETE_VERIFICATION: ToolSpec = ToolSpec {
    name: "accord_complete_verification",
    args: "{summary, data}",
    purpose: "ends verification after all evidence is recorded",
};

/// select → `plan.select`.
pub const SELECT_PLAN: ToolSpec = ToolSpec {
    name: "accord_select_plan",
    args: "{difficulty: trivial|small|medium|large, rationale, skip_phases[]}",
    purpose: "reports how difficult the objective is (skip_phases: optional phases to skip, or empty); the rules map the difficulty to a plan",
};

/// custom (document phases) → `output.submit`.
pub const SUBMIT_OUTPUT: ToolSpec = ToolSpec {
    name: "accord_submit_output",
    args: "{title, summary, body, data}",
    purpose: "submits your phase's document (body in Markdown; data: an optional JSON object of structured results later phases receive as JSON, or omit it)",
};

/// Asks for data the plan does not give this phase (`interface.request`).
pub const REQUEST_INTERFACE: ToolSpec = ToolSpec {
    name: "accord_request_interface",
    args: "{kind: field|talk_to, from_phase, name, field{type, required, description, ...}, target, when: anytime|no_accord, why, without_it}",
    purpose: "asks for an input your phase does not receive: kind field asks earlier phase from_phase to publish field name (field: its type spec); kind talk_to asks to consult target (a phase id or human; from_phase may name the phase instead); why: what you need it for; without_it: what you would do without it. It is refused at once when the plan cannot take it; if the value is already available the result names the input path to read; otherwise the user decides and you receive the outcome in your next prompt or checkin",
};

/// supply → `field.supply`.
pub const SUPPLY_FIELD: ToolSpec = ToolSpec {
    name: "accord_supply_field",
    args: "{name, value}",
    purpose: "publishes the one requested field of your finished phase (value: JSON matching the field's type)",
};

/// The `data` argument every author terminal tool takes, for prompts.
pub const DATA_NOTE: &str = "data: a JSON object with your phase's declared outputs (see \"Outputs you must publish\"), or omit it when the phase declares none; fields the service fills itself are refused";

/// The tools any worker may call at any time after checking in.
pub const ANYTIME: [ToolSpec; 3] = [REPORT_FINDING, ASK_QUESTION, REQUEST_INTERFACE];

/// The tools a worker of `kind` may call at any time (the selector and
/// supply jobs have none).
pub fn anytime_tools(kind: JobKind) -> &'static [ToolSpec] {
    match kind {
        JobKind::Select | JobKind::Supply => &[],
        _ => &ANYTIME,
    }
}

/// The terminal tool(s) of a job kind: exactly one of them ends the run.
pub fn terminal_tools(kind: JobKind) -> &'static [ToolSpec] {
    match kind {
        JobKind::Research => &[SUBMIT_BRIEF],
        JobKind::Design => &[PROPOSE_DESIGN],
        JobKind::Challenge | JobKind::PlanCheck | JobKind::Review | JobKind::CustomCheck => {
            &[SUBMIT_VERDICT]
        }
        JobKind::Plan => &[SUBMIT_PLAN],
        JobKind::Implement => &[SUBMIT_TASK, BLOCK_TASK],
        JobKind::Integrate => &[RECORD_CANDIDATE],
        JobKind::Verify => &[COMPLETE_VERIFICATION],
        JobKind::Select => &[SELECT_PLAN],
        JobKind::Custom => &[SUBMIT_OUTPUT],
        JobKind::Supply => &[SUPPLY_FIELD],
    }
}

/// Non-terminal, kind-specific tools called before the terminal one.
pub fn step_tools(kind: JobKind) -> &'static [ToolSpec] {
    match kind {
        JobKind::Verify => &[RECORD_EVIDENCE],
        _ => &[],
    }
}

/// The terminal tool names joined with " or ", for messages.
pub fn terminal_names(kind: JobKind) -> String {
    terminal_tools(kind)
        .iter()
        .map(|t| t.name)
        .collect::<Vec<_>>()
        .join(" or ")
}
