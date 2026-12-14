//! Worker tools: what an attempt identity (a Claude Code / Codex worker the
//! scheduler launched) sees. Visible only when the op behind the tool is in
//! the attempt's allowed ops, so each persona sees exactly its job's tools.
//!
//! Workers never supply record IDs, commits or request IDs: the target is
//! the attempt's job subject, commits are observed by the service, and the
//! request ID is derived from (attempt, tool, canonical arguments).

use std::collections::BTreeMap;

use accord_core::ops::{
    ApprovalSubmit, BaselinePropose, CandidateRecord, EvidenceRecord, FieldSupply, FindingOpen,
    InterfaceRequest as InterfaceRequestOp, OutputSubmit, PlanPropose, PlanSelect, PlanTask,
    QuestionAsk, Reason, SectionPut, SectionRemove, TaskSubmit, VerifyComplete,
};
use accord_core::record::{
    ArtifactRef, Brief, CriterionState, Kind, QuestionOption, Ref, SectionState, Source,
    TaskCommit, TaskState,
};
use accord_core::service::{SnapshotRequest, ViewName, ViewRequest};
use accord_core::{Change, Code, Identity, Job, JobKind, Op, Receipt, ReportRequest, ids};
use serde::Deserialize;
use serde_json::{Value, json};

use super::schema::{
    array, array_min, enumeration, integer, integer_range, object, string, strings,
};
use super::{
    Args, Audience, Ctx, IDEMPOTENT, MAX_WAIT_SECONDS, READ, Spec, WRITE, bad_args, canonical,
    engine_err, to_json, user,
};
use crate::backend::{ToolError, codes};

/// The tool(s) whose accepted call finishes a job of `kind`.
pub fn terminal_tools(kind: JobKind) -> &'static [&'static str] {
    match kind {
        JobKind::Research => &["accord_submit_brief"],
        JobKind::Design => &["accord_propose_design"],
        JobKind::Challenge | JobKind::PlanCheck | JobKind::Review | JobKind::CustomCheck => {
            &["accord_submit_verdict"]
        }
        JobKind::Plan => &["accord_submit_plan"],
        JobKind::Implement => &["accord_submit_task", "accord_block_task"],
        JobKind::Integrate => &["accord_record_candidate"],
        JobKind::Verify => &["accord_complete_verification"],
        JobKind::Select => &["accord_select_plan"],
        JobKind::Custom => &["accord_submit_output"],
        JobKind::Supply => &["accord_supply_field"],
    }
}

const STOP: &str = "Your job is complete. Stop now.";

macro_rules! spec {
    ($name:literal, $title:literal, $needs:expr, $flags:expr, $desc:expr, $schema:expr, $h:expr) => {
        Spec {
            name: $name,
            title: $title,
            audience: Audience::Worker,
            needs: $needs,
            flags: $flags,
            description: $desc,
            schema: $schema,
            handler: $h,
        }
    };
}

/// The `data` argument of every author terminal tool.
fn data_schema() -> Value {
    json!({
        "type": "object",
        "description": "Your phase's declared outputs as one JSON object (accord_checkin: outputs.declared lists them; the prompt section \"Outputs you must publish\"). Required when the phase declares required outputs; unknown fields, type errors and fields the service fills itself (outputs.builtin) are refused with a validation error listing every problem. A custom document phase without declared outputs takes any object."
    })
}

/// The `data` argument as an optional JSON object.
fn data_arg(a: &Args) -> Result<Option<Value>, ToolError> {
    match a.0.get("data") {
        None | Some(Value::Null) => Ok(None),
        Some(v @ Value::Object(_)) => Ok(Some(v.clone())),
        Some(_) => Err(bad_args("argument data must be a JSON object")),
    }
}

fn artifact_schema() -> Value {
    object(
        vec![
            ("data", data_schema()),
            ("sha256", string("sha256 returned by accord_put_artifact.")),
            ("name", string("File name.")),
            ("media_type", string("MIME type.")),
            ("size", integer("Size in bytes.", 0)),
        ],
        &["sha256", "name"],
    )
}

pub(crate) fn specs() -> Vec<Spec> {
    vec![
        // ------------------------------------------------------------ reads
        spec!(
            "accord_checkin",
            "Check in: your job and context",
            &[],
            READ,
            "Call this first. Returns your assignment and persona, the job you are running (id, kind, subject_id, round, input), the objective, the board records your role needs (criteria, brief, design sections, baseline, plan, tasks, candidates, evidence, findings, questions — whichever apply), the event cursor, instructions for this job and terminal_tools: the tool(s) that finish your job. Reading never changes anything.",
            || object(vec![], &[]),
            checkin
        ),
        spec!(
            "accord_board",
            "View your objective's board",
            &[],
            READ,
            "Render one view of your objective's board as JSON: overview, design, decisions, work, findings or acceptance (default overview).",
            || object(
                vec![(
                    "view",
                    enumeration("Which view (default overview).", ViewName::STRS)
                )],
                &[],
            ),
            board
        ),
        spec!(
            "accord_record",
            "Get a record",
            &[],
            READ,
            "Fetch one record of your objective by ID (criterion, section, task, finding, ...) with its current revision and data; history=true adds its past revisions.",
            || object(
                vec![
                    ("id", string("Record ID.")),
                    (
                        "history",
                        super::schema::boolean("Include all revisions (default false).")
                    ),
                ],
                &["id"],
            ),
            user::record
        ),
        spec!(
            "accord_events",
            "Read your events",
            &[],
            READ,
            "Read events of your objective after your own cursor (your consumer is your assignment). Use wait_seconds to wait for something to happen. Acknowledge processed events with accord_ack.",
            || object(
                vec![
                    (
                        "after",
                        integer("Peek after this seq instead of your cursor.", 0)
                    ),
                    (
                        "limit",
                        integer_range("Max events (default 100, max 500).", 1, 500)
                    ),
                    (
                        "wait_seconds",
                        integer_range(
                            "Wait up to this many seconds (max 50) when there is nothing new.",
                            0,
                            MAX_WAIT_SECONDS,
                        ),
                    ),
                ],
                &[],
            ),
            user::events
        ),
        spec!(
            "accord_ack",
            "Acknowledge your events",
            &[],
            IDEMPOTENT,
            "Advance your event cursor to seq (next_seq from accord_events).",
            || object(
                vec![("seq", integer("Last processed event seq.", 0))],
                &["seq"]
            ),
            user::ack
        ),
        spec!(
            "accord_evidence",
            "Fetch an artifact",
            &[],
            READ,
            "Fetch a stored artifact (log, evidence attachment) by sha256. UTF-8 text up to max_bytes is returned inline; raw=true returns base64.",
            user::evidence_schema,
            user::evidence
        ),
        spec!(
            "accord_put_artifact",
            "Store an artifact",
            &[],
            IDEMPOTENT,
            "Store a file (test output, log, screenshot) and get its artifact reference {sha256, name, media_type, size} to attach to evidence. Give the content as UTF-8 text (content) or base64 (content_base64).",
            user::put_artifact_schema,
            user::put_artifact
        ),
        // ------------------------------------------------------------ any persona
        spec!(
            "accord_report_finding",
            "Report a finding",
            &[Op::FindingOpen],
            WRITE,
            "Report a problem outside what your own job can fix, routed to the earliest stage that must change: code (a bug → a corrective task), interface (the design is wrong → design reopens), assumption (a premise of the research is wrong → research again), product (the requirement is ambiguous → a question to the user). A blocking finding prevents readiness until resolved. Reviewers and implementers: task_id defaults to your task. Then continue your job.",
            || object(
                vec![
                    ("title", string("One-line summary.")),
                    (
                        "detail",
                        string("What is wrong, the evidence, how to reproduce, what was expected.")
                    ),
                    (
                        "route",
                        enumeration("Earliest affected stage.", accord_core::record::Route::STRS)
                    ),
                    (
                        "severity",
                        enumeration(
                            "blocking (prevents readiness) or non_blocking (worth fixing, does not block).",
                            accord_core::record::Severity::STRS,
                        ),
                    ),
                    (
                        "criteria",
                        strings("IDs of affected acceptance criteria (crit_...).")
                    ),
                    (
                        "task_id",
                        string("Task the finding concerns (default: your job's task, if any).")
                    ),
                    (
                        "phase",
                        string(
                            "The id of a custom phase of the plan whose result is wrong (a blocking finding reopens that phase); empty otherwise."
                        )
                    ),
                ],
                &["title", "detail", "route", "severity"],
            ),
            report_finding
        ),
        spec!(
            "accord_ask_question",
            "Ask the user a question",
            &[Op::QuestionAsk],
            WRITE,
            "Ask the user to decide something only they can decide (an ambiguous requirement, a trade-off with product impact). Give 2–4 concrete options with consequences and your recommendation, or no options when only a free-text answer makes sense (one option is rejected). With no blocks the question blocks the whole objective; implementers and reviewers: with no blocks it blocks your task. The user answers asynchronously; your job is re-run with the answer if it needs it. Do not ask about things you can find out yourself.",
            || object(
                vec![
                    ("title", string("The question, in one line.")),
                    (
                        "context",
                        string("What you found and why you cannot decide alone.")
                    ),
                    (
                        "options",
                        array(
                            "The choices: at least two, or none (omit or []) for a free-text question.",
                            object(
                                vec![
                                    ("key", string("Short machine key, e.g. \"keep_api\".")),
                                    ("label", string("The option in a few words.")),
                                    ("consequences", string("What happens if chosen.")),
                                ],
                                &["key", "label"],
                            ),
                        ),
                    ),
                    (
                        "recommendation",
                        string("Which option you recommend and why.")
                    ),
                    (
                        "blocks",
                        strings(
                            "Record IDs that cannot proceed until answered (default for implementers/reviewers: your task)."
                        )
                    ),
                ],
                &["title", "context", "recommendation"],
            ),
            ask_question
        ),
        spec!(
            "accord_request_interface",
            "Ask for an input the plan does not give you",
            &[Op::InterfaceRequest],
            WRITE,
            "Ask for data your phase needs but the plan does not hand you. kind field: earlier phase from_phase should publish field name, declared by field ({type, required, description, values, ...} as in plan outputs); kind talk_to: leave for your phase to consult target (an earlier phase id or human; from_phase may name the phase instead). why: what you need it for; without_it: what you will do if the answer is no. The plan is checked at once: a request the plan cannot take (unknown or later phase, a type clash, a repeat of a declined request, the phase's limit reached) is refused with a validation error and the user is not asked; when the value is already available the result says which inputs path to read (already_available). Otherwise the user decides — add it for this objective, add it and save it to the plan, answer directly, or decline — and the outcome reaches you in your prompt and in accord_checkin (interface_requests, inputs). Stop after an accepted request unless you can finish without it.",
            || object(
                vec![
                    (
                        "kind",
                        enumeration("field or talk_to.", &["field", "talk_to"])
                    ),
                    (
                        "from_phase",
                        string(
                            "field: the earlier phase that should publish the value. talk_to: the phase to consult (or use target)."
                        )
                    ),
                    (
                        "name",
                        string("field: the field name (lowercase, e.g. \"api_base_url\").")
                    ),
                    (
                        "field",
                        json!({
                            "type": "object",
                            "description": "field: the declaration of the value, e.g. {\"type\": \"url\", \"description\": \"...\"} (types: bool, int, float, str, text, enum, url, file-path, repo-name, branch-name, worktree-name, commit, pr, list, object)."
                        })
                    ),
                    ("target", string("talk_to: a phase id or human.")),
                    (
                        "when",
                        enumeration(
                            "talk_to: anytime (default) or no_accord.",
                            &["anytime", "no_accord"]
                        )
                    ),
                    ("why", string("What you need it for.")),
                    (
                        "without_it",
                        string("What you will do if the request is declined.")
                    ),
                ],
                &["kind", "why"],
            ),
            request_interface
        ),
        // ------------------------------------------------------------ terminal tools
        spec!(
            "accord_supply_field",
            "Publish a requested field",
            &[Op::FieldSupply],
            WRITE,
            "Supply job: publish the one field a later phase asked your finished phase for (job.input.name, declared as job.input.field). value must match the declaration (a validation error lists every problem). The phase is not reopened and its approvals stand. This finishes your job.",
            || object(
                vec![
                    ("name", string("The field name (job.input.name).")),
                    (
                        "value",
                        json!({"description": "The value, as JSON of the declared type."})
                    ),
                ],
                &["name", "value"],
            ),
            supply_field
        ),
        spec!(
            "accord_submit_output",
            "Submit your phase's document",
            &[Op::OutputSubmit],
            WRITE,
            "Author of a custom document phase: submit the phase's document — title, a one-paragraph summary, the document itself (Markdown) and optionally data, a JSON object of structured results the later phases receive as JSON. The document goes to the phase's checker (if any). This finishes your job.",
            || object(
                vec![
                    ("title", string("The document's title.")),
                    ("summary", string("The document in one paragraph.")),
                    ("body", string("The document (Markdown).")),
                    ("data", data_schema()),
                ],
                &["title", "body"],
            ),
            submit_output
        ),
        spec!(
            "accord_submit_brief",
            "Submit the research brief",
            &[Op::BriefPut],
            WRITE,
            "Researcher: submit the research brief — what the objective really requires, what exists in the repository, constraints, risks and open points — with its sources. This finishes your job.",
            || object(
                vec![
                    ("data", data_schema()),
                    ("summary", string("The findings in a few sentences.")),
                    ("body", string("The full brief (Markdown).")),
                    (
                        "sources",
                        array(
                            "What you consulted: files, docs, issues, web pages.",
                            object(
                                vec![
                                    ("title", string("Source title or file path.")),
                                    ("url", string("URL, if any.")),
                                    ("note", string("What it contributed.")),
                                ],
                                &["title"],
                            ),
                        ),
                    ),
                ],
                &["summary", "body"],
            ),
            submit_brief
        ),
        spec!(
            "accord_propose_design",
            "Propose the design baseline",
            &[Op::BaselinePropose],
            WRITE,
            "Architect: write the design as sections (put creates or replaces the section with that key; remove_sections deletes earlier ones) and propose the result as the baseline, in one call. The baseline pins every current section and acceptance criterion and goes to an independent challenger. In a later round, address the challenge in the job input. This finishes your job.",
            || object(
                vec![
                    ("data", data_schema()),
                    (
                        "sections",
                        array(
                            "Sections to create or replace (may be empty if earlier sections stand).",
                            object(
                                vec![
                                    (
                                        "key",
                                        string(
                                            "Stable section key, e.g. \"overview\", \"data-model\"."
                                        )
                                    ),
                                    ("title", string("Section title.")),
                                    ("body", string("Section content (Markdown).")),
                                ],
                                &["key", "title", "body"],
                            ),
                        ),
                    ),
                    (
                        "remove_sections",
                        strings("Keys of existing sections to remove.")
                    ),
                    (
                        "rationale",
                        string("Why this design; in later rounds, how it answers the challenge.")
                    ),
                ],
                &["sections", "rationale"],
            ),
            propose_design
        ),
        spec!(
            "accord_submit_verdict",
            "Approve or challenge",
            &[Op::ApprovalSubmit],
            WRITE,
            "Challenger / architect (plan check) / reviewer: approve or challenge the artifact your job is about (the baseline, the plan or the task's candidate commit — the service binds your verdict to its current revision and commit). A challenge needs a rationale the author can act on; conditions are optional notes on an approval. Approving while you opened a blocking finding counts as a challenge. This finishes your job.",
            || object(
                vec![
                    (
                        "verdict",
                        enumeration("approve or challenge.", accord_core::record::Verdict::STRS)
                    ),
                    (
                        "rationale",
                        string("Why; for a challenge, exactly what must change.")
                    ),
                    ("conditions", strings("Conditions attached to an approval.")),
                ],
                &["verdict", "rationale"],
            ),
            submit_verdict
        ),
        spec!(
            "accord_submit_plan",
            "Submit the plan",
            &[Op::PlanPropose],
            WRITE,
            "Planner: submit the implementation plan for the approved baseline as tasks. Every required acceptance criterion must be covered by at least one task; deps name other tasks' keys and must be acyclic. Unchanged tasks from an earlier plan are carried over. This finishes your job.",
            || object(
                vec![
                    ("data", data_schema()),
                    (
                        "tasks",
                        array_min(
                            "The tasks.",
                            object(
                                vec![
                                    (
                                        "key",
                                        string(
                                            "Plan-local key, e.g. \"export-csv\" (used by deps)."
                                        )
                                    ),
                                    ("title", string("Task title.")),
                                    (
                                        "description",
                                        string(
                                            "What to implement, where, and how to know it is done."
                                        )
                                    ),
                                    (
                                        "criteria",
                                        strings(
                                            "IDs of the acceptance criteria this task covers (crit_...)."
                                        )
                                    ),
                                    (
                                        "deps",
                                        strings("Keys of tasks that must be approved first.")
                                    ),
                                    ("tests", string("Tests to add or run.")),
                                ],
                                &["key", "title", "description", "criteria"],
                            ),
                            1,
                        ),
                    )
                ],
                &["tasks"],
            ),
            submit_plan
        ),
        spec!(
            "accord_submit_task",
            "Submit your task",
            &[Op::TaskSubmit],
            WRITE,
            "Implementer: submit your task for review once the work is done and tests pass. The service commits your worktree and records its HEAD; do not pass a commit and do not push. This finishes your job.",
            || object(
                vec![(
                    "summary",
                    string("What you changed and how you tested it, for the reviewer."),
                )],
                &["summary"],
            ),
            submit_task
        ),
        spec!(
            "accord_block_task",
            "Block your task",
            &[Op::TaskBlock],
            WRITE,
            "Implementer: declare that your task cannot be done as specified (missing dependency, contradiction, impossible requirement). The user is asked what to do. Prefer accord_ask_question when a decision would unblock you. This finishes your job.",
            || object(
                vec![(
                    "reason",
                    string("What blocks the task and what would unblock it.")
                )],
                &["reason"],
            ),
            block_task
        ),
        spec!(
            "accord_record_candidate",
            "Record the integrated candidate",
            &[Op::CandidateRecord],
            WRITE,
            "Integrator: after merging every approved task into the integration worktree, record the build. The service commits the worktree and fills the commit, branch and task list itself. build_result fail records a failed build (a blocking finding follows). This finishes your job.",
            || object(
                vec![
                    ("data", data_schema()),
                    (
                        "build_command",
                        string("The command that built and tested the candidate.")
                    ),
                    (
                        "build_result",
                        enumeration("pass or fail.", accord_core::record::CheckResult::STRS)
                    ),
                    (
                        "environment",
                        string("Verification environment name (default: the objective's).")
                    ),
                    (
                        "notes",
                        string(
                            "Merge conflicts resolved, warnings, anything the tester should know."
                        )
                    ),
                    ("build_log", artifact_schema()),
                ],
                &["build_command", "build_result"],
            ),
            record_candidate
        ),
        spec!(
            "accord_record_evidence",
            "Record verification evidence",
            &[Op::EvidenceRecord],
            WRITE,
            "Tester: record the result of checking one acceptance criterion against the current candidate (one call per criterion; attach logs stored with accord_put_artifact). Evidence is immutable. When every criterion in your job is recorded, call accord_complete_verification.",
            || object(
                vec![
                    ("criterion_id", string("The criterion (crit_...).")),
                    (
                        "environment",
                        string("Verification environment name (default: the objective's).")
                    ),
                    ("procedure", string("Exactly what you did to check it.")),
                    (
                        "result",
                        enumeration("pass or fail.", accord_core::record::CheckResult::STRS)
                    ),
                    ("details", string("What you observed.")),
                    ("artifacts", array("Attached artifacts.", artifact_schema())),
                ],
                &["criterion_id", "procedure", "result"],
            ),
            record_evidence
        ),
        spec!(
            "accord_complete_verification",
            "Complete verification",
            &[Op::VerifyComplete],
            WRITE,
            "Tester: finish verification after recording evidence for every criterion in your job (the service checks that none is missing). This finishes your job.",
            || object(
                vec![
                    ("data", data_schema()),
                    ("summary", string("The overall verification outcome."))
                ],
                &["summary"],
            ),
            complete_verification
        ),
        spec!(
            "accord_select_plan",
            "Report the objective's difficulty",
            &[Op::PlanSelect],
            WRITE,
            "Selector: report how difficult the objective is for this repository (trivial, small, medium or large), why, and optionally phases to skip (only phases job.input.options lists as optional for the plan your difficulty maps to). Accord's rules map the difficulty to a plan. This finishes your job.",
            || object(
                vec![
                    (
                        "difficulty",
                        enumeration(
                            "trivial, small, medium or large.",
                            &["trivial", "small", "medium", "large"]
                        )
                    ),
                    ("rationale", string("Why: blast radius and uncertainty.")),
                    (
                        "skip_phases",
                        strings("Optional phase ids to skip (may be empty).")
                    ),
                ],
                &["difficulty", "rationale"],
            ),
            select_plan
        ),
    ]
}

// ---------------------------------------------------------------- context

/// The attempt identity's parts.
struct Me<'a> {
    objective_id: &'a str,
    attempt_id: &'a str,
    job_id: &'a str,
}

fn me<'a>(who: &'a Identity) -> Result<Me<'a>, ToolError> {
    match who {
        Identity::Attempt {
            objective_id,
            attempt_id,
            job_id,
            ..
        } => Ok(Me {
            objective_id,
            attempt_id,
            job_id,
        }),
        Identity::User => Err(ToolError::new(
            codes::UNKNOWN_TOOL,
            "worker tools need an attempt token",
        )),
    }
}

fn job(ctx: &Ctx<'_>) -> Result<Job, ToolError> {
    let m = me(ctx.who)?;
    let id = m.job_id.to_owned();
    ctx.engine
        .query(|tx| Ok(tx.get_job(&id)?))
        .map_err(engine_err)
}

/// Record kinds a job's checkin includes.
fn checkin_kinds(kind: JobKind) -> &'static [Kind] {
    use Kind as K;
    match kind {
        JobKind::Research => &[
            K::Objective,
            K::Criterion,
            K::Brief,
            K::Finding,
            K::Question,
        ],
        JobKind::Design | JobKind::Challenge => &[
            K::Objective,
            K::Criterion,
            K::Brief,
            K::Section,
            K::Baseline,
            K::Approval,
            K::Finding,
            K::Question,
        ],
        JobKind::Plan | JobKind::PlanCheck => &[
            K::Objective,
            K::Criterion,
            K::Brief,
            K::Section,
            K::Baseline,
            K::Plan,
            K::Task,
            K::Approval,
            K::Finding,
            K::Question,
        ],
        JobKind::Implement | JobKind::Review => &[
            K::Objective,
            K::Criterion,
            K::Section,
            K::Baseline,
            K::Plan,
            K::Task,
            K::Output,
            K::Approval,
            K::Finding,
            K::Question,
        ],
        JobKind::Integrate => &[
            K::Objective,
            K::Criterion,
            K::Task,
            K::Candidate,
            K::Finding,
        ],
        JobKind::Verify => &[
            K::Objective,
            K::Criterion,
            K::Candidate,
            K::Evidence,
            K::Finding,
            K::Question,
        ],
        JobKind::Select => &[K::Objective, K::Criterion],
        JobKind::Supply => &[K::Objective, K::Criterion, K::Published],
        JobKind::Custom | JobKind::CustomCheck => &[
            K::Objective,
            K::Criterion,
            K::Brief,
            K::Section,
            K::Baseline,
            K::Output,
            K::Approval,
            K::Finding,
            K::Question,
        ],
    }
}

fn instructions(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Research => {
            "You are the researcher. Study the objective, its acceptance criteria and the repository (read-only; the web if available). Then call accord_submit_brief with what the objective really requires, what exists, constraints and risks, and your sources."
        }
        JobKind::Design => {
            "You are the architect. Write the design as sections and propose it with accord_propose_design (one call: sections to put, sections to remove, rationale). job.input carries the round and, after a challenge, the challenge and previous baseline to address."
        }
        JobKind::Challenge => {
            "You are the challenger. Independently review the proposed baseline (job.subject_id) against the brief, the criteria and the repository. Approve it, or challenge it with concrete required changes, using accord_submit_verdict."
        }
        JobKind::Plan => {
            "You are the planner. Break the approved baseline into implementable tasks so that every required criterion is covered, with dependencies between them, and submit with accord_submit_plan. job.input carries the round and any challenge to address."
        }
        JobKind::PlanCheck => {
            "You are the architect checking the plan (job.subject_id) against your design: coverage, task boundaries, dependencies. Approve or challenge it with accord_submit_verdict."
        }
        JobKind::Implement => {
            "You are the implementer of task job.subject_id. Work only in your task worktree, follow the design, add the tests the task names, commit your work (never push), then call accord_submit_task with a summary. If the task cannot be done as specified, call accord_block_task."
        }
        JobKind::Review => {
            "You are the reviewer of task job.subject_id. Review its candidate commit (your checkout is disposable) against the task, the design and the criteria; build and run the tests. Approve or challenge it with accord_submit_verdict; report problems outside the task with accord_report_finding."
        }
        JobKind::Integrate => {
            "You are the integrator. Merge every approved task commit (job.input.tasks) into the integration worktree, resolve conflicts, build and test, then call accord_record_candidate with the build command and result."
        }
        JobKind::Verify => {
            "You are the tester. For every criterion in job.input.criteria, check it against the candidate (job.subject_id) in your fresh worktree and call accord_record_evidence (pass or fail, with the procedure). Then call accord_complete_verification."
        }
        JobKind::Custom => {
            "You are the author of a custom document phase (job.input.phase). Write the document the phase's kind asks for and submit it with accord_submit_output (title, summary, body, optional data object). job.input carries the round and, after a challenge or finding, what to address."
        }
        JobKind::CustomCheck => {
            "You are the checker of a custom document phase (job.input.phase). Judge the submitted document (job.subject_id) against the kind's check instructions; approve or challenge it with concrete conditions using accord_submit_verdict."
        }
        JobKind::Supply => {
            "Your phase (job.input.phase) has finished, but a later phase asked for one more field from it (job.input.name, declared as job.input.field, needed because job.input.why). Work it out from the repository (read-only) and what your phase produced, and publish it with accord_supply_field {name, value}. Do not redo the phase."
        }
        JobKind::Select => {
            "You are the selector. Read the objective, its criteria and the repository (read-only) and judge its difficulty by blast radius and uncertainty; job.input.options shows what each difficulty runs. Report with accord_select_plan."
        }
    }
}

const COMMON: &str = "Use accord_report_finding for problems outside your job and accord_ask_question only for decisions that belong to the user. Never git push, publish or deploy. Your job ends only when a terminal tool call is accepted; your final chat message is not read.";

fn checkin(ctx: &Ctx<'_>, _: &Args) -> Result<Value, ToolError> {
    let m = me(ctx.who)?;
    let j = job(ctx)?;
    let snap = ctx
        .engine
        .snapshot(
            ctx.who,
            SnapshotRequest {
                objective_id: m.objective_id.to_owned(),
                kinds: checkin_kinds(j.kind).to_vec(),
            },
        )
        .map_err(engine_err)?;
    let asg = snap
        .assignments
        .iter()
        .find(|a| Some(a.id.as_str()) == ctx.who.assignment_id());
    let mut objective = Value::Null;
    let mut records = Vec::new();
    for r in &snap.records {
        match r.kind {
            Kind::Objective => {
                objective = user::objective_summary(r)?;
                objective["description"] = r.data["description"].clone();
            }
            Kind::Criterion if r.state == CriterionState::Removed.as_str() => {}
            Kind::Section if r.state == SectionState::Removed.as_str() => {}
            _ => records.push(to_json(r)?),
        }
    }
    let typed = typed_context(ctx, m.objective_id, &j)?;
    let assignment = match asg {
        Some(a) => json!({
            "id": a.id,
            "persona": a.persona,
            "subject_id": a.subject_id,
            "provider": a.provider,
            "model": a.model,
        }),
        None => json!({ "id": ctx.who.assignment_id() }),
    };
    Ok(json!({
        "assignment": assignment,
        "persona": ctx.who.persona(),
        "job": {
            "id": j.id,
            "kind": j.kind,
            "subject_id": j.subject_id,
            "round": j.round,
            "input": j.input.clone().unwrap_or(Value::Null),
        },
        "objective": objective,
        "cursor": snap.cursor,
        "records": records,
        "terminal_tools": terminal_tools(j.kind),
        "instructions": format!("{} {COMMON}", instructions(j.kind)),
        "inputs": typed.inputs,
        "input_notes": typed.notes,
        "outputs": typed.outputs,
        "interface_requests": typed.requests,
    }))
}

/// The typed-data part of a checkin, re-read at every call.
struct TypedContext {
    inputs: Value,
    notes: Vec<String>,
    outputs: Value,
    requests: Vec<Value>,
}

fn typed_context(ctx: &Ctx<'_>, objective_id: &str, j: &Job) -> Result<TypedContext, ToolError> {
    let b = ctx.engine.board(objective_id).map_err(engine_err)?;
    let mut out = TypedContext {
        inputs: json!({}),
        notes: Vec::new(),
        outputs: Value::Null,
        requests: Vec::new(),
    };
    let Some(plan) = b.plan() else {
        return Ok(out);
    };
    let phase_id = accord_engine::plan::job_phase_id(j.input.as_ref());
    let Some(phase) = accord_engine::plan::job_phase(plan, j.kind, phase_id) else {
        return Ok(out);
    };
    let checker = accord_engine::plan::is_checker(j.kind);
    if j.kind == JobKind::Supply {
        out.inputs = json!({ phase.id.clone(): b.phase_published(phase) });
    } else {
        let inputs = b.job_inputs(Some(phase), checker);
        out.inputs = inputs.value;
        out.notes = inputs.notes;
    }
    if !checker && !matches!(j.kind, JobKind::Supply | JobKind::Select) {
        out.outputs = json!({
            "phase": phase.id,
            "scope": phase.outputs.scope,
            "declared": phase.outputs.declared,
            "builtin": phase.outputs.builtin.fields.keys().collect::<Vec<_>>(),
        });
    }
    for (q, ask) in b.interface_asks() {
        if ask.asker_phase != phase.id {
            continue;
        }
        let answer = q.data.answer.as_ref();
        out.requests.push(json!({
            "question_id": q.rec.id,
            "state": q.state,
            "request": ask.request,
            "outcome": ask.outcome,
            "supply_pending": ask.supply_pending(),
            "path": ask.field_target().map(|(f, n)| format!("inputs.{f}.{n}")),
            "text": answer.map(|x| x.text.clone()).unwrap_or_default(),
        }));
    }
    Ok(out)
}

fn board(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let m = me(ctx.who)?;
    let view: ViewName = a
        .opt("view")
        .unwrap_or("overview")
        .parse()
        .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?;
    ctx.engine
        .view(
            ctx.who,
            ViewRequest {
                objective_id: m.objective_id.to_owned(),
                view,
            },
        )
        .map_err(engine_err)
}

// ---------------------------------------------------------------- reports

/// The derived request ID of a worker call.
fn derived_request_id(attempt_id: &str, tool: &str, args: &Value) -> String {
    format!(
        "wrk:{attempt_id}:{}",
        ids::hash16(format!("{tool}\n{}", canonical(args)))
    )
}

/// The stored receipt of `rid`, if it was made by `who`.
fn stored_receipt(ctx: &Ctx<'_>, rid: &str) -> Option<Receipt> {
    let rid = rid.to_owned();
    let stored = ctx
        .engine
        .query(|tx| Ok(tx.get_receipt(&rid)?))
        .ok()
        .flatten()?;
    if stored.actor != ctx.who.actor().to_string() {
        return None;
    }
    let mut r: Receipt = serde_json::from_str(&stored.receipt).ok()?;
    r.replayed = true;
    Some(r)
}

/// Submits a worker report with the derived request ID; a duplicate call
/// replays the first receipt.
fn report(
    ctx: &Ctx<'_>,
    a: &Args,
    changes: Vec<Change>,
    expected: BTreeMap<String, i64>,
) -> Result<Receipt, ToolError> {
    let m = me(ctx.who)?;
    let rid = derived_request_id(m.attempt_id, ctx.tool, &a.value());
    if let Some(r) = stored_receipt(ctx, &rid) {
        return Ok(r);
    }
    let req = ReportRequest {
        request_id: rid.clone(),
        objective_id: m.objective_id.to_owned(),
        expected,
        changes,
        note: format!("{} via {}", ctx.who.persona(), ctx.tool),
        ..Default::default()
    };
    match ctx.engine.report(ctx.who, req) {
        Ok(r) => Ok(r),
        Err(e) if e.code == Code::RequestIdReuse => {
            stored_receipt(ctx, &rid).ok_or_else(|| worker_err(ctx, e))
        }
        Err(e) => Err(worker_err(ctx, e)),
    }
}

/// An engine error with guidance for the worker.
fn worker_err(ctx: &Ctx<'_>, e: accord_core::Error) -> ToolError {
    let tool = ctx.tool;
    let hint = match e.code {
        Code::Invalid => format!(
            "Your {tool} call was rejected as invalid. Fix the arguments as the message says and call {tool} again."
        ),
        Code::Gate => format!(
            "The workflow does not accept this {tool} call in the current state. Call accord_checkin to re-read the current state, fix your work or arguments, and call {tool} again; if it cannot be fixed, explain why with accord_report_finding or accord_ask_question and stop."
        ),
        Code::Conflict => format!(
            "The board changed while you worked. Call accord_checkin to re-read the current state, then call {tool} again (it will bind to the new revision)."
        ),
        Code::Forbidden => {
            "Your job may not do this. Use only the tools listed for you (accord_checkin shows which tool finishes your job).".to_owned()
        }
        Code::Unauthorized => "Your attempt has ended. Stop now.".to_owned(),
        Code::NotFound => format!(
            "Something named in your {tool} call does not exist. Check the IDs with accord_checkin and call {tool} again."
        ),
        _ => format!("Accord failed internally; the call was not applied. You may call {tool} again."),
    };
    let validation = e
        .details
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        == Some(accord_engine::typed::VALIDATION);
    let mut t = engine_err(e);
    if validation {
        t.code = accord_engine::typed::VALIDATION.to_owned();
        t.message = format!(
            "{} — Your {tool} call was refused: details.problems lists every problem with its path. Nothing was recorded; fix all of them and call {tool} again.",
            t.message
        );
        return t;
    }
    t.message = format!("{} — {hint}", t.message);
    t
}

/// The success result of a worker call.
fn accepted(r: &Receipt, terminal: bool, next: impl Into<String>) -> Result<Value, ToolError> {
    Ok(json!({
        "accepted": true,
        "terminal": terminal,
        "replayed": r.replayed,
        "request_id": r.request_id,
        "records": to_json(&r.records)?,
        "next": next.into(),
    }))
}

fn finish_with(kind: JobKind) -> String {
    terminal_tools(kind).join(" or ")
}

fn change<T: serde::Serialize>(op: Op, id: &str, data: &T) -> Result<Change, ToolError> {
    Ok(Change {
        op,
        id: id.to_owned(),
        expected_rev: None,
        data: Some(to_json(data)?),
    })
}

fn parse<T: std::str::FromStr<Err = accord_core::ParseEnumError>>(
    a: &Args,
    k: &str,
) -> Result<T, ToolError> {
    a.s(k)
        .parse()
        .map_err(|e: accord_core::ParseEnumError| bad_args(format!("argument {k}: {e}")))
}

fn task_subject(j: &Job) -> Option<&str> {
    matches!(j.kind, JobKind::Implement | JobKind::Review).then_some(j.subject_id.as_str())
}

fn report_finding(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    let mut task_id = a.trimmed("task_id");
    if task_id.is_empty() {
        task_id = task_subject(&j).unwrap_or_default().to_owned();
    }
    let p = FindingOpen {
        title: a.trimmed("title"),
        detail: a.s("detail"),
        route: parse(a, "route")?,
        severity: parse(a, "severity")?,
        criteria: a.list("criteria"),
        task_id,
        phase: a.trimmed("phase"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::FindingOpen, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        format!(
            "Finding recorded. Continue your job and finish it with {}.",
            finish_with(j.kind)
        ),
    )
}

#[derive(Debug, Default, Deserialize)]
struct OptionArg {
    #[serde(default)]
    key: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    consequences: String,
}

fn ask_question(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    let opts: Vec<OptionArg> = a.decode("options")?;
    let mut blocks = a.list("blocks");
    if blocks.is_empty()
        && let Some(t) = task_subject(&j)
    {
        blocks.push(t.to_owned());
    }
    let p = QuestionAsk {
        title: a.trimmed("title"),
        context: a.s("context"),
        options: opts
            .into_iter()
            .map(|o| QuestionOption {
                key: o.key.trim().to_owned(),
                label: o.label,
                consequences: o.consequences,
            })
            .collect(),
        recommendation: a.s("recommendation"),
        blocks,
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::QuestionAsk, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        format!(
            "Question recorded for the user. If you can finish without the answer, continue and finish with {}. If you cannot, stop now: the job is re-run with the answer.",
            finish_with(j.kind)
        ),
    )
}

fn request_interface(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    let field = match a.0.get("field") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(Value::String(t)) => Some(json!({ "type": t })),
        Some(_) => return Err(bad_args("argument field must be an object ({type, ...})")),
    };
    let p = InterfaceRequestOp {
        kind: a.trimmed("kind"),
        from_phase: a.trimmed("from_phase"),
        name: a.trimmed("name"),
        field,
        target: a.trimmed("target"),
        when: a.trimmed("when"),
        max: 0,
        why: a.s("why"),
        without_it: a.s("without_it"),
    };
    let res = report(
        ctx,
        a,
        vec![change(Op::InterfaceRequest, "", &p)?],
        BTreeMap::new(),
    );
    match res {
        Ok(r) => accepted(
            &r,
            false,
            format!(
                "Request sent to the user. If you can finish without it, continue and finish with {}. If you cannot, stop now: your job is re-run with the outcome (see interface_requests and inputs in accord_checkin).",
                finish_with(j.kind)
            ),
        ),
        Err(e)
            if e.details
                .as_ref()
                .and_then(|d| d.get("kind"))
                .and_then(Value::as_str)
                == Some(accord_engine::typed::ALREADY_AVAILABLE) =>
        {
            let path = e
                .details
                .as_ref()
                .and_then(|d| d.get("path"))
                .cloned()
                .unwrap_or(Value::Null);
            Ok(json!({
                "accepted": false,
                "terminal": false,
                "already_available": true,
                "path": path,
                "next": format!(
                    "Nothing to ask: the plan already gives you this. Read it at {} in accord_checkin's inputs and continue.",
                    path.as_str().unwrap_or_default()
                ),
            }))
        }
        Err(e) => Err(e),
    }
}

fn supply_field(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    if j.kind != JobKind::Supply {
        return Err(ToolError::new(
            codes::UNKNOWN_TOOL,
            format!("a {} job does not supply fields", j.kind),
        ));
    }
    let p = FieldSupply {
        name: a.trimmed("name"),
        value: a.0.get("value").cloned().unwrap_or(Value::Null),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::FieldSupply, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn submit_brief(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    #[derive(Debug, Default, Deserialize)]
    struct SourceArg {
        #[serde(default)]
        title: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        note: String,
    }
    let sources: Vec<SourceArg> = a.decode("sources")?;
    let p = Brief {
        data: data_arg(a)?,
        summary: a.trimmed("summary"),
        body: a.s("body"),
        sources: sources
            .into_iter()
            .map(|s| Source {
                title: s.title,
                url: s.url,
                note: s.note,
            })
            .collect(),
    };
    let r = report(ctx, a, vec![change(Op::BriefPut, "", &p)?], BTreeMap::new())?;
    accepted(&r, true, STOP)
}

fn propose_design(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    #[derive(Debug, Default, Deserialize)]
    struct SectionArg {
        #[serde(default)]
        key: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        body: String,
    }
    let sections: Vec<SectionArg> = a.decode("sections")?;
    let mut changes = Vec::new();
    for s in sections {
        changes.push(change(
            Op::SectionPut,
            "",
            &SectionPut {
                key: s.key.trim().to_owned(),
                title: s.title,
                body: s.body,
            },
        )?);
    }
    for key in a.list("remove_sections") {
        changes.push(change(Op::SectionRemove, "", &SectionRemove { key })?);
    }
    changes.push(change(
        Op::BaselinePropose,
        "",
        &BaselinePropose {
            data: data_arg(a)?,
            rationale: a.s("rationale"),
        },
    )?);
    let r = report(ctx, a, changes, BTreeMap::new())?;
    accepted(&r, true, STOP)
}

fn submit_verdict(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    if !matches!(
        j.kind,
        JobKind::Challenge | JobKind::PlanCheck | JobKind::Review | JobKind::CustomCheck
    ) {
        return Err(ToolError::new(
            codes::UNKNOWN_TOOL,
            format!("a {} job does not submit verdicts", j.kind),
        ));
    }
    let target = super::current(ctx, &j.subject_id)?;
    let commit = if j.kind == JobKind::Review {
        target.data["candidate_commit"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    } else {
        String::new()
    };
    let p = ApprovalSubmit {
        target: Ref {
            id: target.id.clone(),
            rev: target.rev,
        },
        candidate_commit: commit,
        verdict: parse(a, "verdict")?,
        rationale: a.trimmed("rationale"),
        conditions: a.list("conditions"),
    };
    let mut expected = BTreeMap::new();
    expected.insert(target.id.clone(), target.rev);
    let r = report(ctx, a, vec![change(Op::ApprovalSubmit, "", &p)?], expected)?;
    accepted(&r, true, STOP)
}

fn submit_output(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    if j.kind != JobKind::Custom {
        return Err(ToolError::new(
            codes::UNKNOWN_TOOL,
            format!("a {} job does not submit a document", j.kind),
        ));
    }
    let data = data_arg(a)?;
    let p = OutputSubmit {
        phase: accord_engine::plan::job_phase_id(j.input.as_ref())
            .unwrap_or_default()
            .to_owned(),
        title: a.trimmed("title"),
        summary: a.s("summary"),
        body: a.s("body"),
        data,
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::OutputSubmit, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn submit_plan(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    #[derive(Debug, Default, Deserialize)]
    struct TaskArg {
        #[serde(default)]
        key: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        criteria: Vec<String>,
        #[serde(default)]
        deps: Vec<String>,
        #[serde(default)]
        tests: String,
    }
    let tasks: Vec<TaskArg> = a.decode("tasks")?;
    let p = PlanPropose {
        data: data_arg(a)?,
        tasks: tasks
            .into_iter()
            .map(|t| PlanTask {
                key: t.key.trim().to_owned(),
                title: t.title,
                description: t.description,
                criteria: t.criteria,
                deps: t.deps,
                tests: t.tests,
            })
            .collect(),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::PlanPropose, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn own_task(ctx: &Ctx<'_>) -> Result<String, ToolError> {
    let j = job(ctx)?;
    if j.kind != JobKind::Implement {
        return Err(ToolError::new(
            codes::UNKNOWN_TOOL,
            format!("a {} job has no task to submit or block", j.kind),
        ));
    }
    Ok(j.subject_id)
}

fn submit_task(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let task = own_task(ctx)?;
    let p = TaskSubmit {
        summary: a.s("summary"),
        data: data_arg(a)?,
        ..Default::default()
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::TaskSubmit, &task, &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn block_task(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let task = own_task(ctx)?;
    let p = Reason {
        reason: a.trimmed("reason"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::TaskBlock, &task, &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn select_plan(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let m = me(ctx.who)?;
    let objective = m.objective_id.to_owned();
    let p = PlanSelect {
        difficulty: a.trimmed("difficulty"),
        rationale: a.trimmed("rationale"),
        skip_phases: a.list("skip_phases"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::PlanSelect, &objective, &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn record_candidate(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let m = me(ctx.who)?;
    let b = ctx.engine.board(m.objective_id).map_err(engine_err)?;
    let tasks: Vec<TaskCommit> = b
        .live_tasks()
        .into_iter()
        .filter(|t| t.state == TaskState::Approved)
        .map(|t| TaskCommit {
            task_id: t.rec.id.clone(),
            rev: t.rec.rev,
            commit: t.data.candidate_commit.clone(),
        })
        .collect();
    let build_log: Option<ArtifactRef> = match a.0.get("build_log") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|e| bad_args(format!("argument build_log: {e}")))?,
        ),
    };
    let p = CandidateRecord {
        data: data_arg(a)?,
        commit: String::new(),
        branch: String::new(),
        tasks,
        build_command: a.s("build_command"),
        environment: a.trimmed("environment"),
        build_result: parse(a, "build_result")?,
        build_log,
        notes: a.s("notes"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::CandidateRecord, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn record_evidence(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let artifacts: Vec<ArtifactRef> = a.decode("artifacts")?;
    let p = EvidenceRecord {
        criterion_id: a.trimmed("criterion_id"),
        criterion_rev: 0,
        candidate_id: String::new(),
        environment: a.trimmed("environment"),
        procedure: a.s("procedure"),
        result: parse(a, "result")?,
        details: a.s("details"),
        artifacts,
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::EvidenceRecord, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        "Evidence recorded. Record evidence for every remaining criterion of your job, then call accord_complete_verification.",
    )
}

fn complete_verification(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = VerifyComplete {
        data: data_arg(a)?,
        summary: a.s("summary"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::VerifyComplete, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}
