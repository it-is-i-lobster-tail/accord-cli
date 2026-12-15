//! Worker tools: what an attempt identity (a Claude Code / Codex worker the
//! scheduler launched) sees. Visible only when the op behind the tool is in
//! the attempt's allowed ops, so each persona sees exactly its job's tools.
//!
//! Workers never supply record IDs, commits or request IDs: the target is
//! the attempt's job subject, commits are observed by the service, and the
//! request ID is derived from (attempt, tool, canonical arguments).

use std::collections::BTreeMap;

use accord_core::ops::{
    ApprovalSubmit, BaselinePropose, CandidateRecord, ConsultAnswer, ConsultRequest,
    EvidenceRecord, FieldSupply, FindingOpen, InterfaceRequest as InterfaceRequestOp, JobPark,
    ManagerAnswer, ManagerApprove, ManagerGuide, ManagerNoteOp, ManagerReply, OutputSubmit,
    PlanPropose, PlanSelect, PlanTask, QuestionAsk, Reason, SectionPut, SectionRemove, TaskSubmit,
    VerifyComplete,
};
use accord_core::record::{
    ArtifactRef, Brief, CriterionState, Kind, QuestionOption, Ref, SectionState, Source,
    TaskCommit, TaskState, TicketBlocks,
};
use accord_core::service::{ViewName, ViewRequest};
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

use accord_core::worker_tools as t;
pub use accord_core::worker_tools::terminal_tool_names as terminal_tools;

#[test]
fn worker_prompt_tools_are_registered() {
    let available = specs();
    let spec = |tool: t::ToolSpec| {
        available
            .iter()
            .find(|s| s.name == tool.name)
            .unwrap_or_else(|| panic!("missing worker tool {}", tool.name))
    };
    for kind in JobKind::ALL {
        for (tool, op) in t::terminal_tools(*kind).iter().zip(kind.terminal_ops()) {
            assert_eq!(spec(*tool).needs, &[*op], "{kind}: {}", tool.name);
        }
        for tool in t::step_tools(*kind)
            .iter()
            .chain(t::anytime_tools(*kind))
            .chain([&t::CHECKIN, &t::CONSULT])
        {
            spec(*tool);
        }
    }
    for (tool, (op, _)) in t::MANAGER.iter().zip(t::MANAGER_ABILITY_OPS) {
        assert_eq!(spec(*tool).needs, &[*op], "{}", tool.name);
    }
}

const STOP: &str = "Your job is complete. Stop now.";

macro_rules! spec {
    ($name:expr, $title:literal, $needs:expr, $flags:expr, $desc:expr, $schema:expr, $h:expr) => {
        Spec {
            name: $name,
            title: $title,
            audience: Audience::Worker,
            needs: $needs,
            not_with: &[],
            flags: $flags,
            description: $desc,
            schema: $schema,
            handler: $h,
        }
    };
}

/// The `blocks` argument of a request: what the answer blocks for the
/// asking agent (`legacy`: an array of record IDs is accepted too).
fn blocks_schema(legacy: bool) -> Value {
    let mut d = "What the answer blocks for you: nothing, part (name it in part) or result (default: you cannot submit your result until it is answered).".to_owned();
    if legacy {
        d.push_str(" An array of record IDs (the older form) blocks result.");
    }
    json!({ "description": d })
}

/// Reads `blocks` (and `part`): a string mode, or (legacy) an array of
/// record IDs.
fn ticket_args(a: &Args) -> Result<(Option<TicketBlocks>, Vec<String>, String), ToolError> {
    let part = a.trimmed("part");
    match a.0.get("blocks") {
        None | Some(Value::Null) => Ok((None, Vec::new(), part)),
        Some(Value::String(t)) if t.trim().is_empty() => Ok((None, Vec::new(), part)),
        Some(Value::String(t)) => t
            .trim()
            .parse::<TicketBlocks>()
            .map(|b| (Some(b), Vec::new(), part))
            .map_err(|e| bad_args(format!("argument blocks: {e}"))),
        Some(Value::Array(_)) => Ok((None, a.list("blocks"), part)),
        Some(_) => Err(bad_args("argument blocks must be nothing, part or result")),
    }
}

/// The ticket of an accepted request (its record).
fn ticket_of(r: &Receipt) -> String {
    r.records.first().map(|x| x.id.clone()).unwrap_or_default()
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
            t::CHECKIN.name,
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
            "Render one view of your objective's board as JSON (default overview): overview (state, phase, readiness, open questions, the resolved plan, published typed data), design (brief, sections, baseline, custom documents), decisions (approvals, answered questions, consultations and rulings, the manager's activity), work (plan, tasks, tickets with what each blocks and its answer, parked jobs), findings, acceptance (per-criterion status and evidence).",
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
            "Read events of your objective after your own cursor (your consumer is your assignment). Use wait_seconds to wait for something to happen. New inbox items (record.created / escalated on a q_... record) and answers (record.updated on it) are announced like every other change; your own tickets' answers also arrive in accord_checkin (tickets). Acknowledge processed events with accord_ack.",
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
                        "important_only",
                        super::schema::boolean(
                            "Return current questions, approvals, failures, manager replies and objective transitions as identifiers. next_seq and more describe the raw page, even if no notifications matched."
                        ),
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
        // Every agent but the manager, which attaches nothing, stores
        // artifacts.
        Spec {
            not_with: &[Op::ManagerReply],
            ..spec!(
                "accord_put_artifact",
                "Store an artifact",
                &[],
                IDEMPOTENT,
                "Store a file (test output, log, screenshot) and get its artifact reference {sha256, name, media_type, size} to attach to evidence or a candidate's build log. Give the content as UTF-8 text (content) or base64 (content_base64). Not offered to the manager.",
                user::put_artifact_schema,
                user::put_artifact
            )
        },
        // ------------------------------------------------------------ any persona
        spec!(
            t::REPORT_FINDING.name,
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
            t::ASK_QUESTION.name,
            "Ask the user a question",
            &[Op::QuestionAsk],
            WRITE,
            "Ask the user to decide something only they can decide (an ambiguous requirement, a trade-off with product impact). Give 2–4 concrete options with consequences and your recommendation, or no options when only a free-text answer makes sense (one option is rejected). Returns a ticket at once; your work does not stop. blocks says what the answer blocks for you: nothing, part (name it in part) or result (default: you cannot submit your result until it is answered — park with accord_park if you cannot go on). The answer arrives in accord_checkin (tickets) and in your next prompt. Do not ask about things you can find out yourself.",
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
                    ("blocks", blocks_schema(true)),
                    (
                        "part",
                        string("blocks part: the part of your work the answer blocks.")
                    ),
                    (
                        "insist",
                        string(
                            "The ticket (question id) of a question the manager answered from the record whose answer you do not accept: the user is asked."
                        )
                    ),
                ],
                &["title", "context", "recommendation"],
            ),
            ask_question
        ),
        spec!(
            t::REQUEST_INTERFACE.name,
            "Ask for an input the plan does not give you",
            &[Op::InterfaceRequest],
            WRITE,
            "Ask for data your phase needs but the plan does not hand you. kind field: earlier phase from_phase should publish field name, declared by field ({type, required, description, values, ...} as in plan outputs); kind talk_to: leave for your phase to consult target (an earlier phase id or human; from_phase may name the phase instead). why: what you need it for; without_it: what you will do if the answer is no. The plan is checked at once: a request the plan cannot take (unknown or later phase, a type clash, a repeat of a declined request, the phase's limit reached) is refused with a validation error and the user is not asked; when the value is already available the result says which inputs path to read (already_available). Otherwise the user decides — add it for this objective, add it and save it to the plan, answer directly, or decline — and the outcome reaches you in your prompt and in accord_checkin (interface_requests, inputs). Returns a ticket at once; blocks (nothing, part or result — default result) says what the outcome blocks for you.",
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
                    (
                        "max",
                        integer_range(
                            "talk_to with a phase target: the most consultations of it you ask for (omit: no bound).",
                            1,
                            1000
                        )
                    ),
                    ("why", string("What you need it for.")),
                    (
                        "without_it",
                        string("What you will do if the request is declined.")
                    ),
                    ("blocks", blocks_schema(false)),
                    (
                        "part",
                        string("blocks part: the part of your work the outcome blocks.")
                    ),
                ],
                &["kind", "why"],
            ),
            request_interface
        ),
        spec!(
            t::PARK.name,
            "Park: wait for answers",
            &[Op::JobPark],
            WRITE,
            "End this run while a ticket that blocks your result is open. Not a failure and no attempt is used: your job waits, and once every result-blocking ticket is answered it resumes in this same session with the answers in your prompt and accord_checkin. done_so_far: what you have done (you will see it again); waiting_on: the tickets you wait for (optional). Stop after it.",
            || object(
                vec![
                    ("done_so_far", string("What you have done so far.")),
                    (
                        "waiting_on",
                        strings("The tickets you wait for (optional).")
                    ),
                ],
                &["done_so_far"],
            ),
            park
        ),
        spec!(
            t::CONSULT.name,
            "Consult another phase's author",
            &[Op::ConsultRequest],
            WRITE,
            "Ask the author agent of another phase your plan lets you consult (talk_to with when: anytime) a question. Returns a ticket at once; the author answers in its own session from its phase's work and the answer arrives in accord_checkin (tickets) and your next prompt. Each phase's bound (max per objective) is enforced. blocks: nothing, part or result (default).",
            || object(
                vec![
                    ("phase", string("The phase whose author you consult.")),
                    ("question", string("The question.")),
                    ("context", string("What you found and why you ask.")),
                    ("blocks", blocks_schema(false)),
                    (
                        "part",
                        string("blocks part: the part of your work the answer blocks.")
                    ),
                ],
                &["phase", "question"],
            ),
            consult
        ),
        spec!(
            t::ANSWER_CONSULT.name,
            "Answer a consultation",
            &[Op::ConsultAnswer],
            WRITE,
            "Answer the consultation you were asked (job.input.consultation; the manager names it in consultation). A dispute needs a ruling: side_with_author, side_with_checker or guidance. data: an optional JSON object for the asker. You approve nothing. This finishes a consult job.",
            || object(
                vec![
                    (
                        "answer",
                        string("Your answer (and, for a dispute, your reasons).")
                    ),
                    (
                        "ruling",
                        enumeration(
                            "Disputes: side_with_author, side_with_checker or guidance.",
                            accord_core::record::Ruling::STRS
                        )
                    ),
                    (
                        "data",
                        json!({"type": "object", "description": "Optional typed data for the asker."})
                    ),
                    (
                        "consultation",
                        string("The consultation (default: your job's).")
                    ),
                ],
                &["answer"],
            ),
            answer_consult
        ),
        // ------------------------------------------------------------ manager
        spec!(
            "accord_questions",
            "The inbox",
            &[Op::ManagerReply],
            READ,
            "The objective's inbox, as the user sees it in accord_questions: open items ordered by what each holds up (result, objective, phase, part, nothing), then your order. Each item has the question (title, context, options, recommendation, escalation: absent for an agent's question, else interface_request, phase_approval, acceptance, plan_selection or a no-accord kind), from {agent, phase, job} for agents' requests, blocking {what, part?} and inbox {blocks (= blocking.what), original (the request as asked), manager_summary (your add_context rewrite), merged (duplicates you merged into it), order}. Items merged into another are listed only under its merged.",
            || object(
                vec![(
                    "include_closed",
                    super::schema::boolean("Also include answered and withdrawn questions.")
                )],
                &[]
            ),
            user::questions
        ),
        spec!(
            "accord_activity",
            "Agent activity",
            &[Op::ManagerReply],
            READ,
            "The objective's assignments, jobs (kind, state, attempts, errors) and attempts.",
            || object(vec![], &[]),
            |ctx, _| {
                let m = me(ctx.who)?;
                let a = ctx
                    .engine
                    .activity(ctx.who, m.objective_id)
                    .map_err(engine_err)?;
                to_json(&a)
            }
        ),
        spec!(
            t::MANAGER_REPLY.name,
            "Reply and finish",
            &[Op::ManagerReply],
            WRITE,
            "Manager: your reply to the user's question(s) and the triggers you handled. based_on: the record ids it rests on. This finishes your run.",
            || object(
                vec![
                    ("answer", string("Your reply, plain and short.")),
                    ("based_on", strings("Record ids the reply rests on.")),
                ],
                &["answer"],
            ),
            manager_reply
        ),
        spec!(
            t::MANAGER_ANSWER.name,
            "Answer an agent question from the record",
            &[Op::ManagerAnswer],
            WRITE,
            "Manager (answer_from_record): answer an agent's open question when a decision, a user answer, a criterion or a plan rule already settles it. based_on must cite those records; anything else is refused. The agent may still insist and the user may answer anyway.",
            || object(
                vec![
                    ("ticket", string("The question id.")),
                    ("answer", string("The answer.")),
                    ("based_on", strings("The settling record ids.")),
                ],
                &["ticket", "answer", "based_on"],
            ),
            manager_answer
        ),
        spec!(
            t::MANAGER_GUIDE.name,
            "Guide a phase or task",
            &[Op::ManagerGuide],
            WRITE,
            "Manager (guide): guidance the agents of a phase (or of a task) read in their next checkin and prompt. finding: true also records a finding on the phase (for a contradiction after a submit).",
            || object(
                vec![
                    ("phase", string("The phase id.")),
                    ("task", string("Or the task id.")),
                    ("text", string("The guidance.")),
                    (
                        "finding",
                        super::schema::boolean("Also open a finding on the phase.")
                    ),
                ],
                &["text"],
            ),
            manager_guide
        ),
        spec!(
            t::MANAGER_NOTE.name,
            "Add context or a digest",
            &[Op::ManagerNote],
            WRITE,
            "Manager: kind context (add_context) rewrites inbox item target for the user — what is asked, what is blocked, what was tried, the options — merges: duplicate questions it covers, order: its place; kind digest (digest) records a status report for phase target. The original question stays.",
            || object(
                vec![
                    (
                        "kind",
                        enumeration("context or digest.", &["context", "digest"])
                    ),
                    (
                        "target",
                        string("context: the question id; digest: the phase id.")
                    ),
                    ("text", string("The text.")),
                    ("merges", strings("context: duplicate question ids.")),
                    (
                        "order",
                        integer("context: place in the inbox (1 first).", 0)
                    ),
                ],
                &["kind", "target", "text"],
            ),
            manager_note
        ),
        spec!(
            t::MANAGER_APPROVE.name,
            "Approve as your abilities allow",
            &[Op::ManagerApprove],
            WRITE,
            "Manager: settle inbox item question — approve_interfaces: add a requested interface for this objective only; approve_phases: give the approval the plan requires on a phase you may approve (bound to the exact revision asked about).",
            || object(
                vec![
                    ("question", string("The question id.")),
                    ("text", string("Why (recorded).")),
                ],
                &["question"],
            ),
            manager_approve
        ),
        // ------------------------------------------------------------ terminal tools
        spec!(
            t::SUPPLY_FIELD.name,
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
            t::SUBMIT_OUTPUT.name,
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
            t::SUBMIT_BRIEF.name,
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
            t::PROPOSE_DESIGN.name,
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
            t::SUBMIT_VERDICT.name,
            "Approve or challenge",
            &[Op::ApprovalSubmit],
            WRITE,
            "Challenger / architect (plan check) / reviewer: approve or challenge the assigned revision of the baseline, plan or task candidate. A review is bound to the assigned commit. A challenge needs a rationale the author can act on. Conditions are optional notes on an approval. Approving while you opened a blocking finding counts as a challenge. This finishes your job.",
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
            t::SUBMIT_PLAN.name,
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
            t::SUBMIT_TASK.name,
            "Submit your task",
            &[Op::TaskSubmit],
            WRITE,
            "Implementer: submit your task for review once the work is done and tests pass. The service commits your worktree and records its HEAD; do not pass a commit and do not push. This finishes your job.",
            || object(
                vec![
                    (
                        "summary",
                        string("What you changed and how you tested it, for the reviewer."),
                    ),
                    ("data", data_schema()),
                ],
                &["summary"],
            ),
            submit_task
        ),
        spec!(
            t::BLOCK_TASK.name,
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
            t::RECORD_CANDIDATE.name,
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
            t::RECORD_EVIDENCE.name,
            "Record verification evidence",
            &[Op::EvidenceRecord],
            WRITE,
            "Tester: record the observed result of one check you ran. Evidence is immutable. Report missing prerequisites using the steps in accord_checkin.",
            || object(
                vec![
                    ("criterion_id", string("The criterion (crit_...).")),
                    (
                        "environment",
                        string("Verification environment name (default: the objective's).")
                    ),
                    ("procedure", string("Exactly what you did to check it.")),
                    (
                        "command",
                        string("The command actually run. Omit for manual checks.")
                    ),
                    (
                        "exit_code",
                        integer_range(
                            "Observed process exit code, if known.",
                            i32::MIN.into(),
                            i32::MAX.into()
                        )
                    ),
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
            t::COMPLETE_VERIFICATION.name,
            "Complete verification",
            &[Op::VerifyComplete],
            WRITE,
            "Tester: finish when every required criterion has current evidence or an explanation in a finding or question from this attempt. Park instead if a ticket still blocks your result.",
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
            t::SELECT_PLAN.name,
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
        Identity::User | Identity::Client { .. } => Err(ToolError::new(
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
        // The task handoff supplies upstream documents once, through the
        // selected typed inputs. Unselected bodies stay behind accord_record.
        JobKind::Implement | JobKind::Review => &[
            K::Objective,
            K::Criterion,
            K::Section,
            K::Baseline,
            K::Plan,
            K::Task,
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
        JobKind::Consult => &[
            K::Objective,
            K::Criterion,
            K::Brief,
            K::Section,
            K::Baseline,
            K::Output,
            K::Published,
            K::Consultation,
            K::Decision,
        ],
        JobKind::Manage => &[
            K::Objective,
            K::Criterion,
            K::Brief,
            K::Baseline,
            K::Plan,
            K::Task,
            K::Output,
            K::Candidate,
            K::Approval,
            K::Finding,
            K::Question,
            K::Decision,
            K::Consultation,
            K::ManagerRequest,
            K::ManagerNote,
        ],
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

fn instructions(kind: JobKind, ops: &[Op]) -> String {
    let role = match kind {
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
            "You are the integrator. Address the user's feedback on the rejected candidate when job.input.rejection is present. Merge every approved task commit (job.input.tasks) into the integration worktree, resolve conflicts, build and test, then call accord_record_candidate with the build command and result."
        }
        JobKind::Verify => {
            "You are the tester. Check the candidate (job.subject_id) in your fresh worktree."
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
        JobKind::Consult => {
            "You are consulted as the author of phase job.input.phase: another phase's agent (or Accord, for a dispute) asks you consultation job.input.consultation (records lists it). Answer from your phase's work, your inputs and the repository (read-only) with accord_answer_consult; a dispute needs a ruling. You may consult onward or ask the user only as your own phase allows; those tickets block your answer (park if you must wait)."
        }
        JobKind::Manage => {
            "You are the manager of this objective. Handle the pending manager requests (job.input.requests; records lists them): answer the user from the record, and use only the abilities your tools offer. You never record evidence, approve as a checker, accept exceptions or the objective, change criteria, re-plan, decide the plan selection or write to the repository. Finish with accord_manager_reply."
        }
        JobKind::Select => {
            "You are the selector. Read the objective, its criteria and the repository (read-only) and judge its difficulty by blast radius and uncertainty; job.input.options shows what each difficulty runs. Report with accord_select_plan."
        }
    };
    let mut text = role.to_owned();
    if kind == JobKind::Verify {
        text.push(' ');
        text.push_str(&t::verification_guidance(ops.contains(&Op::QuestionAsk)));
    }
    if matches!(kind, JobKind::Implement | JobKind::Review) {
        text.push(' ');
        text.push_str(t::TASK_HANDOFF_GUIDANCE);
    }
    text
}

/// The instructions every job shares, naming only the tools the attempt
/// actually has (`ops`: its allowed ops).
fn common_instructions(ops: &[Op]) -> String {
    let mut s = String::new();
    let finding = ops.contains(&Op::FindingOpen);
    let ask = ops.contains(&Op::QuestionAsk);
    match (finding, ask) {
        (true, true) => s.push_str("Use accord_report_finding for problems outside your job and accord_ask_question only for decisions that belong to the user. "),
        (true, false) => s.push_str("Use accord_report_finding for problems outside your job. "),
        (false, true) => s.push_str("Use accord_ask_question only for decisions that belong to the user. "),
        (false, false) => {}
    }
    if ask || ops.contains(&Op::ConsultRequest) || ops.contains(&Op::InterfaceRequest) {
        s.push_str("Requests return a ticket at once and do not stop your work; tickets lists each with its state and answer. ");
    }
    if ops.contains(&Op::JobPark) {
        s.push_str("If a ticket that blocks your result is open and you cannot go on, call accord_park and stop. ");
    }
    s.push_str("Never git push, publish or deploy. Your job ends only when a terminal tool call is accepted; your final chat message is not read.");
    s
}

fn checkin(ctx: &Ctx<'_>, _: &Args) -> Result<Value, ToolError> {
    let checkin = ctx
        .engine
        .worker_checkin(ctx.who, checkin_kinds)
        .map_err(engine_err)?;
    let j = &checkin.job;
    let a = &checkin.assignment;
    let mut objective = Value::Null;
    let mut records = Vec::new();
    for r in &checkin.records {
        match r.kind {
            Kind::Objective => {
                objective = user::objective_summary(r)?;
                objective["description"] = r.data["description"].clone();
            }
            Kind::Criterion if r.state == CriterionState::Removed.as_str() => {}
            Kind::Section if r.state == SectionState::Removed.as_str() => {}
            Kind::Output => {
                let mut record = to_json(r)?;
                if let Some(extra) = record["data"].get_mut("data") {
                    accord_core::record::Output::remove_canonical_fields(extra);
                }
                records.push(record);
            }
            _ => records.push(to_json(r)?),
        }
    }
    let mut input = j.input.clone().unwrap_or(Value::Null);
    let mut status = None;
    let (resolved, comms) = if let Some(task) = checkin.board.task_handoff(j) {
        let mut live = task.live;
        // Legacy jobs get an explicitly labelled reconstruction in the
        // response only. Never replace a captured reference with a live one.
        input["task_handoff"] = task.snapshot;
        input["answers"] = live["answers"].take();
        status = Some(json!({
            "matches": task.changes.is_empty(),
            "legacy": task.legacy,
            "changes": task.changes,
            "updates": live["updates"],
            "decisions": live["decisions"],
            "additions": live["additions"],
            "omissions": live["omissions"],
        }));
        (
            Some(task.inputs),
            CommsContext {
                tickets: live["tickets"].take(),
                rulings: live["rulings"].take(),
                guidance: live["guidance"].take(),
            },
        )
    } else {
        (None, comms_context(&checkin.board, j)?)
    };
    let typed = typed_context(&checkin.board, j, resolved)?;
    let mut response = json!({
        "assignment": {
            "id": a.id,
            "persona": a.persona,
            "subject_id": a.subject_id,
            "provider": a.provider,
            "model": a.model,
        },
        "persona": ctx.who.persona(),
        "job": {
            "id": j.id,
            "kind": j.kind,
            "subject_id": j.subject_id,
            "round": j.round,
        },
        "objective": objective,
        "cursor": checkin.board.cursor(),
        "records": records,
        "terminal_tools": terminal_tools(j.kind),
        "instructions": format!(
            "{} {}",
            instructions(j.kind, &checkin.ops),
            common_instructions(&checkin.ops)
        ),
        "input_notes": typed.notes,
        "outputs": typed.outputs,
        "interface_requests": typed.requests,
        "tickets": comms.tickets,
        "rulings": comms.rulings,
        "guidance": comms.guidance,
    });
    response["job"]["input"] = input;
    response["inputs"] = typed.inputs;
    if let Some(status) = status {
        response["task_handoff_status"] = status;
        let snapshot = &response["job"]["input"]["task_handoff"];
        let source = &snapshot["task"]["data_source"];
        // A sibling submission can advance the shared publication revision.
        // The resolver compares only this task's declared and service values.
        if j.kind == JobKind::Review
            && let Some(phase) = snapshot["phase"].as_str()
            && let Some(record) = checkin.board.published_for(phase)
            && source["id"] == record.rec.id
            && response["task_handoff_status"]["changes"]
                .as_array()
                .is_some_and(|changes| !changes.iter().any(|field| field == "task.data_hash"))
        {
            response["task_submission"] = json!({
                "data": record.data.submitted.get(&j.subject_id),
                "service": record.data.service.get(&j.subject_id),
            });
        }
    }
    if j.kind == JobKind::Verify
        && let Some(snapshot) = j.input.as_ref().and_then(|i| i.get("verification_handoff"))
    {
        let current = checkin
            .board
            .current_candidate()
            .and_then(|candidate| checkin.board.verification_key(candidate));
        response["verification_handoff_status"] = json!({
            "current_revision": current,
            "matches": current.as_deref().is_some_and(|key| Some(key) == snapshot["revision"].as_str())
        });
    }
    Ok(response)
}

/// Tickets, rulings and guidance, re-read at every checkin.
struct CommsContext {
    tickets: Value,
    rulings: Value,
    guidance: Value,
}

fn comms_context(b: &accord_board::Board, j: &Job) -> Result<CommsContext, ToolError> {
    let phase = b
        .plan()
        .and_then(|p| {
            accord_engine::plan::job_phase(
                p,
                j.kind,
                accord_engine::plan::job_phase_id(j.input.as_ref()),
            )
        })
        .map(|p| p.id.clone())
        .unwrap_or_default();
    let task = task_subject(j).unwrap_or_default();
    Ok(CommsContext {
        tickets: to_json(&b.job_tickets(&j.id))?,
        rulings: if j.kind == JobKind::Consult || phase.is_empty() {
            json!([])
        } else {
            json!(b.rulings_for_phase(&phase))
        },
        guidance: json!(b.guidance_for(&phase, task)),
    })
}

/// The typed-data part of a checkin, re-read at every call.
struct TypedContext {
    inputs: Value,
    notes: Vec<String>,
    outputs: Value,
    requests: Vec<Value>,
}

fn typed_context(
    b: &accord_board::Board,
    j: &Job,
    resolved: Option<accord_board::Inputs>,
) -> Result<TypedContext, ToolError> {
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
    let inputs = if let Some(inputs) = resolved {
        inputs
    } else if j.kind == JobKind::Supply {
        accord_board::Inputs {
            value: json!({ phase.id.clone(): b.phase_published(phase) }),
            notes: Vec::new(),
        }
    } else {
        b.job_inputs(Some(phase), checker)
    };
    if !checker && !matches!(j.kind, JobKind::Supply | JobKind::Select) {
        out.outputs = json!({
            "phase": phase.id,
            "scope": phase.outputs.scope,
            "declared": phase.outputs.declared,
            "builtin": phase.outputs.builtin.fields.keys().collect::<Vec<_>>(),
        });
    }
    for (q, ask) in b.interface_asks() {
        if !ask.for_role(&phase.id, checker) {
            continue;
        }
        let answer = q.data.answer.as_ref();
        let mut record = json!({
            "question_id": q.rec.id,
            "state": q.state,
            "request": ask.request,
            "outcome": ask.outcome,
            "supply_pending": ask.supply_pending(b),
            "text": answer.map(|x| x.text.clone()).unwrap_or_default(),
        });
        let paths = inputs.request_paths(plan, &ask);
        if let Some(first) = paths.first() {
            record["path"] = json!(first);
            record["paths"] = json!(paths);
        }
        out.requests.push(record);
    }
    out.inputs = inputs.value;
    out.notes = inputs.notes;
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
    if stored.actor != ctx.who.receipt_actor() {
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
        Code::Gate if tool == t::COMPLETE_VERIFICATION.name => {
            t::verification_guidance(ctx.can_ask)
        }
        Code::Gate | Code::Conflict if tool == t::SUBMIT_VERDICT.name => {
            "Call accord_checkin. If the assigned revision or commit changed, stop and wait for a new assignment. Otherwise resolve the blocker before submitting again.".to_owned()
        }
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
    let (ticket_blocks, mut blocks, part) = ticket_args(a)?;
    // An answer that blocks nothing names no work; otherwise the task the
    // job works on is the work it concerns.
    if blocks.is_empty()
        && ticket_blocks != Some(TicketBlocks::Nothing)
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
        ticket_blocks,
        part,
        insist: a.trimmed("insist"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::QuestionAsk, "", &p)?],
        BTreeMap::new(),
    )?;
    ticket_accepted(
        &r,
        &j,
        ticket_blocks.unwrap_or_default(),
        "Question recorded for the user",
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
    let (ticket_blocks, _, part) = ticket_args(a)?;
    let p = InterfaceRequestOp {
        ticket_blocks,
        part,
        kind: a.trimmed("kind"),
        from_phase: a.trimmed("from_phase"),
        name: a.trimmed("name"),
        field,
        target: a.trimmed("target"),
        when: a.trimmed("when"),
        max: a.int("max").unwrap_or(0),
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
        Ok(r) => ticket_accepted(
            &r,
            &j,
            ticket_blocks.unwrap_or_default(),
            "Request sent to the user (see interface_requests and inputs in accord_checkin)",
        ),
        Err(e)
            if e.details
                .as_ref()
                .and_then(|d| d.get("kind"))
                .and_then(Value::as_str)
                == Some(accord_engine::typed::ALREADY_AVAILABLE) =>
        {
            let details = e.details.unwrap_or_default();
            Ok(json!({
                "accepted": false,
                "terminal": false,
                "already_available": true,
                "availability": details["availability"],
                "path": details["path"],
                "paths": details["paths"],
                "next": details["next"],
            }))
        }
        Err(e) => Err(e),
    }
}

/// The result of an accepted request: its ticket and what to do next.
fn ticket_accepted(
    r: &Receipt,
    j: &Job,
    blocks: TicketBlocks,
    what: &str,
) -> Result<Value, ToolError> {
    let ticket = ticket_of(r);
    let next = match blocks {
        TicketBlocks::Result => format!(
            "{what}; ticket {ticket}. Keep working on what does not need the answer. You cannot submit your result while it is open: if you cannot go on, call accord_park and stop — your job resumes in this session with the answer."
        ),
        TicketBlocks::Part | TicketBlocks::Nothing => format!(
            "{what}; ticket {ticket}. Keep working; the answer arrives in accord_checkin (tickets). Finish with {}.",
            finish_with(j.kind)
        ),
    };
    let mut v = accepted(r, false, next)?;
    v["ticket"] = json!({"id": ticket, "status": "open", "blocks": blocks});
    Ok(v)
}

fn park(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = JobPark {
        done_so_far: a.s("done_so_far"),
        waiting_on: a.list("waiting_on"),
    };
    let r = report(ctx, a, vec![change(Op::JobPark, "", &p)?], BTreeMap::new())?;
    accepted(
        &r,
        false,
        "Parked: your job waits for the answers and resumes in this session. Stop now.",
    )
}

fn consult(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    let (ticket_blocks, _, part) = ticket_args(a)?;
    let p = ConsultRequest {
        phase: a.trimmed("phase"),
        question: a.s("question"),
        context: a.s("context"),
        ticket_blocks,
        part,
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ConsultRequest, "", &p)?],
        BTreeMap::new(),
    )?;
    ticket_accepted(
        &r,
        &j,
        ticket_blocks.unwrap_or_default(),
        "Consultation sent",
    )
}

fn answer_consult(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let j = job(ctx)?;
    let ruling = match a.opt("ruling").map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => Some(
            r.parse()
                .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?,
        ),
        None => None,
    };
    let p = ConsultAnswer {
        answer: a.s("answer"),
        ruling,
        data: data_arg(a)?,
        consultation: a.trimmed("consultation"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ConsultAnswer, "", &p)?],
        BTreeMap::new(),
    )?;
    if j.kind == JobKind::Consult {
        accepted(&r, true, STOP)
    } else {
        accepted(
            &r,
            false,
            format!("Ruling recorded. Finish with {}.", finish_with(j.kind)),
        )
    }
}

fn manager_reply(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = ManagerReply {
        answer: a.s("answer"),
        based_on: a.list("based_on"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ManagerReply, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(&r, true, STOP)
}

fn manager_answer(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = ManagerAnswer {
        ticket: a.trimmed("ticket"),
        answer: a.s("answer"),
        based_on: a.list("based_on"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ManagerAnswer, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        "Answer recorded as yours. Finish with accord_manager_reply.",
    )
}

fn manager_guide(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = ManagerGuide {
        phase: a.trimmed("phase"),
        task: a.trimmed("task"),
        text: a.s("text"),
        finding: a.bool("finding").unwrap_or(false),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ManagerGuide, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        "Guidance recorded. Finish with accord_manager_reply.",
    )
}

fn manager_note(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = ManagerNoteOp {
        kind: a.trimmed("kind"),
        target: a.trimmed("target"),
        text: a.s("text"),
        merges: a.list("merges"),
        order: a.int("order").unwrap_or(0),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ManagerNote, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        "Note recorded. Finish with accord_manager_reply.",
    )
}

fn manager_approve(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = ManagerApprove {
        question: a.trimmed("question"),
        text: a.s("text"),
    };
    let r = report(
        ctx,
        a,
        vec![change(Op::ManagerApprove, "", &p)?],
        BTreeMap::new(),
    )?;
    accepted(
        &r,
        false,
        "Approval recorded under your ability. Finish with accord_manager_reply.",
    )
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
    let commit = if j.kind == JobKind::Review {
        j.input
            .as_ref()
            .and_then(|v| match v.get("task_handoff") {
                Some(snapshot) => snapshot["task"]["head"].as_str(),
                None => v["commit"].as_str(),
            })
            .unwrap_or_default()
            .to_owned()
    } else {
        String::new()
    };
    let p = ApprovalSubmit {
        target: Ref {
            id: j.subject_id.clone(),
            rev: j.subject_rev,
        },
        candidate_commit: commit,
        verdict: parse(a, "verdict")?,
        rationale: a.trimmed("rationale"),
        conditions: a.list("conditions"),
    };
    let mut expected = BTreeMap::new();
    expected.insert(j.subject_id.clone(), j.subject_rev);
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
    let j = job(ctx)?;
    let criterion_id = a.trimmed("criterion_id");
    let criterion_rev = j
        .input
        .as_ref()
        .and_then(|v| match v.get("verification_handoff") {
            Some(snapshot) => snapshot["criteria"]
                .as_array()?
                .iter()
                .find(|entry| entry["source"]["id"] == criterion_id)?["source"]["rev"]
                .as_i64(),
            None => v["criterion_revisions"][&criterion_id].as_i64(),
        })
        .ok_or_else(|| {
            ToolError::new(
                "invalid",
                "criterion is not part of the assigned verification",
            )
        })?;
    let p = EvidenceRecord {
        criterion_id,
        criterion_rev,
        candidate_id: j.subject_id,
        environment: a.trimmed("environment"),
        procedure: a.s("procedure"),
        command: a.decode("command")?,
        exit_code: a.int("exit_code").and_then(|n| i32::try_from(n).ok()),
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
    accepted(&r, false, t::verification_guidance(ctx.can_ask))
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
