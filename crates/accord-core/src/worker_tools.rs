//! The Accord MCP tools worker prompts tell workers to call.
//!
//! This is the one place the scheduler names tools; the tool layer
//! (`accord-mcp`) must expose exactly these names with these argument
//! shapes. The shapes mirror the `accord-core` op payloads; fields the
//! service fills itself (targets, commits, task lists, request IDs) are not
//! part of them.

use crate::{JobKind, Op};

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
    args: "{title, context, options[{key, label, consequences}], recommendation, blocks: nothing|part|result, part, insist}",
    purpose: "raises a material ambiguity for the user and returns a ticket at once (options: at least two, or none for a free-text question; blocks: what the answer blocks for you — nothing, part (name it in part) or result (default: you cannot submit your result until it is answered); insist: the ticket of a question the manager answered from the record whose answer you do not accept, so the user is asked)",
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

/// Shared reading instructions for the implementation and review handoff.
pub const TASK_HANDOFF_GUIDANCE: &str = "Use job.input.task_handoff in accord_checkin for the captured sources. Read selected fields in inputs and the review submission in task_submission when present. For a large or changed source, call accord_record with history=true and match its id and rev. Check task_handoff_status for changed dependencies before submitting. Recheck job.input.answers, tickets, guidance and rulings at the current cursor.";

/// verify → `evidence.record` (once per verified criterion; not terminal).
pub const RECORD_EVIDENCE: ToolSpec = ToolSpec {
    name: "accord_record_evidence",
    args: "{criterion_id, environment, procedure, command?, exit_code?, result: pass|fail, details}",
    purpose: "records evidence for one criterion on the candidate under test",
};

/// verify → `verify.complete`.
pub const COMPLETE_VERIFICATION: ToolSpec = ToolSpec {
    name: "accord_complete_verification",
    args: "{summary, data}",
    purpose: "ends verification once every required check has current evidence or an explanation in a finding or question from this attempt, and no result blocker remains",
};

/// Consistent next steps for the tester's prompt, check-in and evidence receipts.
pub fn verification_guidance(may_ask: bool) -> String {
    let question = if may_ask {
        " If you need the user's decision, you can instead call accord_ask_question in this attempt. Name the affected criterion IDs in context and set blocks to result if you need the answer before submitting."
    } else {
        ""
    };
    format!(
        "Use job.input.criteria in accord_checkin. Call accord_record_evidence only for checks you ran, once per criterion, with the observed pass or fail and a repeatable procedure. \
         Report failures with accord_report_finding. If a prerequisite prevents a required check, report the missing prerequisite in a finding during this attempt. \
         Include the affected IDs in criteria and use blocking severity for required checks. A summary alone cannot explain a missing check.{question} \
         Finish independent work. If a ticket still blocks the result, call accord_park and resume when answered. Otherwise call accord_complete_verification."
    )
}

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
    args: "{kind: field|talk_to, from_phase, name, field{type, required, description, ...}, target, when: anytime|no_accord, max, why, without_it, blocks: nothing|part|result, part}",
    purpose: "returns a ticket at once (blocks: what the outcome blocks for you — nothing, part or result, the default); asks for an input your phase does not receive: kind field asks earlier phase from_phase to publish field name (field: its type spec); kind talk_to asks to consult target (a phase id or human; from_phase may name the phase instead; max: how many consultations you need at most, omit for no bound); why: what you need it for; without_it: what you would do without it. It is refused at once when the plan cannot take it; if the value is already available the result names the input path to read; otherwise the user decides and you receive the outcome in your next prompt or checkin",
};

/// supply → `field.supply`.
pub const SUPPLY_FIELD: ToolSpec = ToolSpec {
    name: "accord_supply_field",
    args: "{name, value}",
    purpose: "publishes the one requested field of your finished phase (value: JSON matching the field's type)",
};

/// Ends the attempt as waiting for answers (`job.park`).
pub const PARK: ToolSpec = ToolSpec {
    name: "accord_park",
    args: "{done_so_far, waiting_on}",
    purpose: "ends this run while a ticket that blocks your result is open (done_so_far: what you have done, for when you resume; waiting_on: the tickets you wait for, or empty for all). Not a failure and no attempt is used: the job resumes in this same session once the answers arrive",
};

/// Asks another phase's author (`consult.request`).
pub const CONSULT: ToolSpec = ToolSpec {
    name: "accord_consult",
    args: "{phase, question, context, blocks: nothing|part|result, part}",
    purpose: "asks the author of another phase your plan lets you consult (phase: its id) a question and returns a ticket at once; the answer arrives in accord_checkin (tickets) and your next prompt",
};

/// A consult job's terminal tool (`consult.answer`).
pub const ANSWER_CONSULT: ToolSpec = ToolSpec {
    name: "accord_answer_consult",
    args: "{answer, ruling: side_with_author|side_with_checker|guidance, data}",
    purpose: "answers the consultation you were asked (ruling: required for a dispute, empty otherwise; data: an optional JSON object for the asker)",
};

/// The manager's terminal tool (`manager.reply`).
pub const MANAGER_REPLY: ToolSpec = ToolSpec {
    name: "accord_manager_reply",
    args: "{answer, based_on[]}",
    purpose: "ends your run with your reply to the user (based_on: the record ids your reply rests on)",
};

/// The manager answers an agent question from the record (`manager.answer`).
pub const MANAGER_ANSWER: ToolSpec = ToolSpec {
    name: "accord_manager_answer",
    args: "{ticket, answer, based_on[]}",
    purpose: "answers an agent's question (ticket: its question id) from what the record already settles (based_on: decision, user answer, criterion or plan-rule ids)",
};

/// The manager guides a phase or task (`manager.guide`).
pub const MANAGER_GUIDE: ToolSpec = ToolSpec {
    name: "accord_manager_guide",
    args: "{phase, task, text, finding}",
    purpose: "gives guidance the phase's (or task's) agent reads in its next checkin and prompt (finding: true also opens a finding on that phase)",
};

/// The manager adds context or a digest (`manager.note`).
pub const MANAGER_NOTE: ToolSpec = ToolSpec {
    name: "accord_manager_note",
    args: "{kind: context|digest, target, text, merges[], order}",
    purpose: "context: rewrites inbox item target for the user (what is asked, what is blocked, what was tried, the options; merges: duplicate question ids it covers; order: its place in the inbox); digest: a status report for phase target",
};

/// The manager approves what its abilities allow (`manager.approve`).
pub const MANAGER_APPROVE: ToolSpec = ToolSpec {
    name: "accord_manager_approve",
    args: "{question, text}",
    purpose: "settles inbox item question as your abilities allow: an interface request added for this objective only, or the approval of a phase you may approve",
};

/// The `data` argument every author terminal tool takes, for prompts.
pub const DATA_NOTE: &str = "data: a JSON object with your phase's declared outputs (see \"Outputs you must publish\"), or omit it when the phase declares none; fields the service fills itself are refused";

/// The tools any worker may call at any time after checking in.
pub const ANYTIME: [ToolSpec; 4] = [REPORT_FINDING, ASK_QUESTION, REQUEST_INTERFACE, PARK];

/// What a consulted author may call besides its answer.
pub const CONSULTED: [ToolSpec; 2] = [ASK_QUESTION, PARK];

/// The tools a worker of `kind` may call at any time (the selector and
/// supply jobs have none; [`CONSULT`] is added when the plan allows it).
pub fn anytime_tools(kind: JobKind) -> &'static [ToolSpec] {
    match kind {
        JobKind::Select | JobKind::Supply | JobKind::Manage => &[],
        JobKind::Consult => &CONSULTED,
        _ => &ANYTIME,
    }
}

// Keep the prompt order and its operation gates in the same declaration.
macro_rules! manager_contract {
    ($($tool:ident => $op:ident [$($ability:literal),+]),+ $(,)?) => {
        /// The manager's tools besides its reply, in prompt order.
        pub const MANAGER: [ToolSpec; 5] = [$($tool),+];

        /// The report operations granted by each set of manager abilities.
        pub const MANAGER_ABILITY_OPS: &[(Op, &[&str])] = &[$((Op::$op, &[$($ability),+])),+];
    };
}

manager_contract! {
    MANAGER_ANSWER => ManagerAnswer ["answer_from_record"],
    MANAGER_GUIDE => ManagerGuide ["guide"],
    MANAGER_NOTE => ManagerNote ["add_context", "digest"],
    MANAGER_APPROVE => ManagerApprove ["approve_interfaces", "approve_phases"],
    ANSWER_CONSULT => ConsultAnswer ["rule_disputes"],
}

/// The manager tools a plan's abilities offer.
pub fn manager_tools(can: &[String]) -> Vec<ToolSpec> {
    MANAGER
        .into_iter()
        .zip(MANAGER_ABILITY_OPS)
        .filter(|(_, (_, abilities))| can.iter().any(|a| abilities.contains(&a.as_str())))
        .map(|(tool, _)| tool)
        .collect()
}

macro_rules! terminal_contract {
    ($($kind:pat => [$($tool:ident => $op:ident),+]),+ $(,)?) => {
        /// The tools that can finish each type of job.
        pub fn terminal_tools(kind: JobKind) -> &'static [ToolSpec] {
            match kind { $($kind => &[$($tool),+]),+ }
        }
        /// Tool names for the MCP server, from the same mapping.
        pub fn terminal_tool_names(kind: JobKind) -> &'static [&'static str] {
            match kind { $($kind => &[$($tool.name),+]),+ }
        }
        /// The operations whose acceptance ends an attempt of this kind successfully.
        pub const fn terminal_ops(kind: JobKind) -> &'static [Op] {
            match kind { $($kind => &[$(Op::$op),+]),+ }
        }
    }
}

terminal_contract! {
    JobKind::Research => [SUBMIT_BRIEF => BriefPut],
    JobKind::Design => [PROPOSE_DESIGN => BaselinePropose],
    JobKind::Challenge | JobKind::PlanCheck | JobKind::Review | JobKind::CustomCheck => [SUBMIT_VERDICT => ApprovalSubmit],
    JobKind::Plan => [SUBMIT_PLAN => PlanPropose],
    JobKind::Implement => [SUBMIT_TASK => TaskSubmit, BLOCK_TASK => TaskBlock],
    JobKind::Integrate => [RECORD_CANDIDATE => CandidateRecord],
    JobKind::Verify => [COMPLETE_VERIFICATION => VerifyComplete],
    JobKind::Select => [SELECT_PLAN => PlanSelect],
    JobKind::Custom => [SUBMIT_OUTPUT => OutputSubmit],
    JobKind::Supply => [SUPPLY_FIELD => FieldSupply],
    JobKind::Consult => [ANSWER_CONSULT => ConsultAnswer],
    JobKind::Manage => [MANAGER_REPLY => ManagerReply],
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
