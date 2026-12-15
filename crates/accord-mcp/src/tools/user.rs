//! The user's tools (apps and the `accord` CLI): reads, typed mutations and
//! the raw report, plus `accord_revoke_exception`, `accord_backup`,
//! `accord_put_artifact` and a long-poll `wait_seconds` on `accord_events`.

use std::collections::BTreeMap;
use std::time::Duration;

use accord_core::ops::{FindingOpen, JobRetry, ObjectiveCreate, Reason};
use accord_core::record::{
    Answer, CheckLevel, Criterion, Exception, Kind, Objective, ObjectiveState, QuestionState, Ref,
    Route, Severity, Verdict,
};
use accord_core::service::{
    AckRequest, BackupRequest, EventsRequest, PutArtifactRequest, SnapshotRequest, ViewName,
    ViewRequest, base64,
};
use accord_core::{Change, Error, Identity, Op, ReportRequest};
use accord_engine::Engine;
use serde_json::{Map, Value, json};

use super::schema::{
    array, array_min, boolean, enumeration, integer, integer_range, object, string, strings,
};
use super::{
    Args, Audience, Ctx, DESTRUCTIVE, IDEMPOTENT, MAX_WAIT_SECONDS, READ, Spec, WRITE, bad_args,
    current, engine_err, to_json, user_report,
};
use crate::backend::ToolError;

const REQUEST_ID: &str = "Idempotency key for this change. Omit to have one generated (it is returned). Reuse the same value only to retry the identical call after a timeout/transport error; use a new one for any new or modified change.";
const EXPECTED_REV: &str = "Revision of the record this change was based on. Omit to pin the current revision at call time. A mismatch is rejected as a conflict.";

fn mutation(
    mut props: Vec<(&'static str, Value)>,
    expected_rev: bool,
) -> Vec<(&'static str, Value)> {
    props.push(("request_id", string(REQUEST_ID)));
    if expected_rev {
        props.push(("expected_rev", integer(EXPECTED_REV, 1)));
    }
    props
}

fn checks() -> Vec<&'static str> {
    vec!["system", "unit", "manual"]
}

fn criterion_schema() -> Value {
    object(
        vec![
            (
                "text",
                string(
                    "What must be true when the objective is done, stated so it can be checked.",
                ),
            ),
            (
                "required",
                boolean("Whether the criterion must be satisfied for readiness (default true)."),
            ),
            (
                "check",
                enumeration(
                    "How it is verified: system (end-to-end, default), unit, or manual.",
                    &checks(),
                ),
            ),
        ],
        &["text"],
    )
}

fn view_names() -> Vec<&'static str> {
    ViewName::STRS.to_vec()
}

macro_rules! spec {
    ($name:literal, $title:literal, $needs:expr, $flags:expr, $desc:expr, $schema:expr, $h:expr) => {
        Spec {
            name: $name,
            title: $title,
            audience: Audience::User,
            needs: $needs,
            not_with: &[],
            flags: $flags,
            description: $desc,
            schema: $schema,
            handler: $h,
        }
    };
}

pub(crate) fn specs() -> Vec<Spec> {
    vec![
        spec!(
            "accord_status",
            "Accord service status",
            &[],
            READ,
            "Report Accord service health: version, data directory, whether the scheduler is running, running/queued job counts, open questions and the newest event sequence. Use it to check that Accord is up before other calls.",
            || object(vec![], &[]),
            |ctx, _| ctx
                .engine
                .status(ctx.who)
                .map_err(engine_err)
                .and_then(|s| to_json(&s))
        ),
        spec!(
            "accord_list_objectives",
            "List objectives",
            &[],
            READ,
            "List every objective with its state (active, waiting_input, blocked, paused, failed, completed, cancelled), phase (research → design → planning → implementation → integration → verification → done), readiness and repository. Start here to find objective IDs.",
            || object(vec![], &[]),
            list_objectives
        ),
        spec!(
            "accord_board",
            "View the board",
            &[],
            READ,
            "Render one view of an objective's board as JSON. Views: overview (state, phase, readiness, open questions, what is happening now, the resolved plan, published typed data, plan_decisions: how the plan was chosen), design (research brief, design sections, the current baseline, custom document phases), decisions (approvals and challenges bound to exact revisions, answered questions, consultations with who asked, who answered and the ruling, rulings, the manager's requests, notes, digests and guidance with the ability used), work (plan and tasks with their review state, custom changes phases, tickets: every agent request with what it blocks and its answer, parked jobs), findings (problems found and where they were routed), acceptance (per-criterion status and evidence; the authority on whether the objective is done). Records include id and rev — pass those to accord_decide and other tools.",
            || object(
                vec![
                    ("objective_id", string("Objective ID (obj_...).")),
                    (
                        "view",
                        enumeration("Which view (default overview).", &view_names())
                    ),
                ],
                &["objective_id"],
            ),
            board
        ),
        spec!(
            "accord_snapshot",
            "Snapshot records",
            &[],
            READ,
            "Return the raw records of an objective (optionally only some kinds: objective, criterion, brief, section, baseline, plan, approval, task, finding, evidence, question, candidate, exception) plus assignments, jobs and the matching event cursor. Prefer accord_board for a readable summary; use this when you need exact record data.",
            || object(
                vec![
                    ("objective_id", string("Objective ID.")),
                    (
                        "kinds",
                        array(
                            "Record kinds to include (default all).",
                            enumeration("A record kind.", Kind::STRS),
                        ),
                    ),
                ],
                &["objective_id"],
            ),
            snapshot
        ),
        spec!(
            "accord_questions",
            "Open questions",
            &[],
            READ,
            "The inbox: every item waiting on the user, for one objective or across all active objectives (objective_id omitted), ordered by what each item holds up (result, objective, phase, part, nothing), then objective, then the manager's order. Item kinds (field escalation): absent = an agent's question; interface_request = an agent asks for data or a consultation the plan does not give it (interface carries the request, why, without_it and the plan change as a YAML diff); phase_approval = approve a phase's accepted result (options approve / reject); acceptance = accept the objective's result (accept / reject); plan_selection = choose or confirm the plan (answer with plan, difficulty, skip_phases or option accept); design_rounds, plan_rounds, review_cycles, output_rounds, correction_rounds = author and checker found no accord (accept the latest result, allow more rounds, stop, or text as guidance); job_failed, no_progress, task_blocked, product_finding, manual_model = the service needs a decision. Every item: id, rev, state, objective_id, objective_title, title, context, options [{key, label, consequences}] (exactly the keys you may answer with; empty = free text only), recommendation, subject_id; from {agent (the plan's agent name), phase, job, job_kind, subject} on agents' requests; blocking {what, part?, job?}: what = result (the asking agent cannot submit its result; it parks and resumes in its own session when you answer), objective (the objective waits), phase (a phase waits: an approval or a no-accord step), part (only the named part of the agent's work waits), nothing (no work waits; answer when convenient); inbox {blocks (same as blocking.what), original (the request exactly as asked, unedited), manager_summary (the manager's rewrite, add_context only: show it beside the original), merged (ids of duplicates merged into this item: answering this item answers them, and they are not listed separately), order (1-based place)}. interface_request options are among add, add_and_save (absent when the plan file cannot be amended; the interface data says when saving loses comments), answer and decline. The top-level blocks (record ids) and blocked_work fields are older and kept for compatibility; read blocking instead. Answer with accord_answer_question, only with the user's decision.",
            || object(
                vec![
                    ("objective_id", string("Limit to one objective (optional).")),
                    (
                        "include_closed",
                        boolean("Also include answered and withdrawn questions (default false)."),
                    ),
                ],
                &[],
            ),
            questions
        ),
        spec!(
            "accord_events",
            "Read events",
            &[],
            READ,
            "Read the ordered event log after a named consumer's cursor (or after an explicit seq), in pages. Reading never moves the cursor and never schedules work: after you have processed the events (e.g. told the user), call accord_ack with next_seq to advance the cursor explicitly; unacknowledged events are returned again next time. Use one stable consumer name per app/purpose (e.g. \"claude-app\"); a consumer's objective scope is fixed when first used. With wait_seconds, an empty page waits (long-polls) up to that long for new events. New inbox items are announced: type record.created (or escalated, for items the service raises) with a question record_id (q_...); fetch them with accord_questions. Answers to them are record.updated on that question, the manager's replies record.updated on its manager_request record; every other record, job (job.queued, job.waiting for a parked agent, ...) and objective change (objective.status, objective.phase) is there too.",
            || object(
                vec![
                    ("consumer", string("Cursor name, e.g. \"claude-app\".")),
                    (
                        "objective_id",
                        string("Limit to one objective (fixed when the cursor is first created)."),
                    ),
                    (
                        "after",
                        integer("Peek after this seq instead of the cursor.", 0)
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
                            "If there are no new events, wait up to this many seconds (max 50) for some before returning an empty page.",
                            0,
                            MAX_WAIT_SECONDS,
                        ),
                    ),
                ],
                &["consumer"],
            ),
            events
        ),
        spec!(
            "accord_ack",
            "Acknowledge events",
            &[],
            IDEMPOTENT,
            "Advance a consumer's event cursor to seq after the events up to seq were processed. Cursors never move backwards or past the newest event, so repeating an ack is harmless.",
            || object(
                vec![
                    ("consumer", string("Cursor name used with accord_events.")),
                    (
                        "seq",
                        integer("Last processed event seq (next_seq from accord_events).", 0),
                    ),
                    (
                        "objective_id",
                        string("Objective scope of the consumer, if any.")
                    ),
                ],
                &["consumer", "seq"],
            ),
            ack
        ),
        spec!(
            "accord_record",
            "Get a record",
            &[],
            READ,
            "Fetch one record (any kind) by ID with its current revision, state and data; with history=true also every immutable past revision (who changed what, with which request).",
            || object(
                vec![
                    ("id", string("Record ID.")),
                    ("history", boolean("Include all revisions (default false).")),
                ],
                &["id"],
            ),
            record
        ),
        spec!(
            "accord_activity",
            "Agent activity",
            &[],
            READ,
            "List an objective's agent assignments (persona, provider, model, cost), jobs (kind, state, attempts, errors) and attempts. Use it to see who is working on what, what failed, and to find job IDs for retry.",
            || object(
                vec![("objective_id", string("Objective ID."))],
                &["objective_id"]
            ),
            |ctx, a| {
                ctx.engine
                    .activity(ctx.who, &a.trimmed("objective_id"))
                    .map_err(engine_err)
                    .and_then(|x| to_json(&x))
            }
        ),
        spec!(
            "accord_evidence",
            "Fetch an artifact",
            &[],
            READ,
            "Fetch a stored artifact (verification evidence, build or worker log) by its sha256 from an evidence or candidate record. UTF-8 text up to max_bytes is returned inline; larger or binary content returns its size, type and a short text preview. raw=true returns the complete content base64-encoded (for programs).",
            evidence_schema,
            evidence
        ),
        spec!(
            "accord_start_objective",
            "Start an objective",
            &[Op::ObjectiveCreate],
            WRITE,
            "Start a new objective: Accord's agents work on it in the given local Git repository following a plan (by default the full plan: research, design with an independent challenger, breakdown, implement with independent review, integrate, verify against the acceptance criteria). Confirm the title, repository path and criteria with the user first. Criteria should be concrete and checkable; at least one is required. plan, difficulty and skip_phases choose the plan explicitly: you may choose them from your own project context (for example your project's instructions saying which plan this project uses), or from accord_list_plans (each plan's description and use_when) and accord_get_project (the project's defaults and notes). Given any of them, no selector runs. Otherwise Accord chooses: the project's default plan in projects.yaml, else selector.yaml (a fixed default, a selector agent that judges the difficulty, or a question to the user), else the built-in default (plan full, difficulty medium). With a plan whose `acceptance` is `user`, the objective waits in waiting_input once every phase is done until the user accepts: show them the \"Accept the result\" question from accord_questions and answer it with accord_answer_question, option_key `accept` (or `reject` with text to reopen the last authoring phase), only with the user's decision. Returns the new objective_id.",
            || object(
                mutation(
                    vec![
                        ("title", string("Short title of the objective.")),
                        (
                            "description",
                            string(
                                "What the user wants and why, with any constraints or context the agents need."
                            ),
                        ),
                        (
                            "repo_path",
                            string(
                                "Absolute path of an existing local Git repository on the user's machine."
                            ),
                        ),
                        (
                            "base_branch",
                            string(
                                "Branch to start from (default: the repository's current branch)."
                            ),
                        ),
                        (
                            "criteria",
                            array_min("Acceptance criteria.", criterion_schema(), 1)
                        ),
                        (
                            "plan",
                            string("Plan name (accord_list_plans); omit to let Accord choose.")
                        ),
                        (
                            "difficulty",
                            enumeration(
                                "trivial, small, medium or large (chooses agent levels and, with the selector's rules, the plan).",
                                &["trivial", "small", "medium", "large"]
                            )
                        ),
                        (
                            "skip_phases",
                            strings("Ids of optional phases of the plan to skip.")
                        ),
                    ],
                    false,
                ),
                &["title", "description", "repo_path", "criteria"],
            ),
            start_objective
        ),
        spec!(
            "accord_ask_manager",
            "Ask the objective's manager",
            &[Op::ManagerAsk],
            WRITE,
            "Put a question or a status request to the objective's manager, the single point of contact between you and the working agents. It reads the board and replies with answer and based_on (the record ids its reply rests on); no working agent is interrupted. The reply may come from a thin manager (the default: it only reports and passes items on) or from one whose plan widens its role; either way it cannot approve, accept, change criteria or plans for you. Waits up to wait_seconds (default 30, max 50) for the reply; otherwise returns status pending and the ticket (a manager_request record id): call again with ticket to fetch the reply, or watch accord_events. Result: {ticket, objective_id, status: pending | answered | failed, question, answer?, based_on?, board?}. status failed means the manager cannot answer (turned off, its run failed, out of turns, no profile): answer then says why and board carries the plain overview, and items for you are still in accord_questions unedited. For a completed, cancelled, failed or paused objective it fails at once that way.",
            || object(
                mutation(
                    vec![
                        (
                            "objective_id",
                            string("Objective ID (not needed with ticket).")
                        ),
                        ("question", string("The question, or a status request.")),
                        (
                            "ticket",
                            string(
                                "A ticket an earlier call returned: fetch its reply instead of asking."
                            )
                        ),
                        (
                            "wait_seconds",
                            integer(
                                "How long to wait for the reply (0 returns the ticket at once).",
                                0
                            )
                        ),
                    ],
                    false,
                ),
                &[],
            ),
            ask_manager
        ),
        spec!(
            "accord_answer_question",
            "Answer a question",
            &[Op::QuestionAnswer],
            IDEMPOTENT,
            "Answer an open inbox item (accord_questions) on the user's behalf with the option the user chose (option_key: one of the item's options keys) and/or free text (for agents' questions the text reaches the asking agent with the answer; on approvals, acceptance and no-accord items it is guidance, and text alone rejects an approval or acceptance). Only answer with the user's actual decision; if they have not decided, show them the options and recommendation first. interface_request items take one of these option keys: add (add the field or consultation to this objective's plan only), add_and_save (also save the change to the plan file in the configuration repository and commit it; offered only when the file can be amended), answer (give the value directly instead; the plan is not changed), decline (refuse; text optionally says why, and the same request is not asked again). With answer, value is JSON of the requested field type (a number for int, true/false for bool, an array for list, ...); without value the text is the value for text-like types and is parsed as JSON for the others; value alone implies answer. The value is checked against the field: a wrong type is refused with code validation and the path of every problem, and nothing is recorded. It lands in the asking agent's inputs as inputs.<supplying phase>.<field> (and in its ticket's answer, with path). An answer to an item that merged duplicates answers them too. Failures: invalid_arguments (unknown option_key, nothing given), validation (a value that does not fit), conflict (expected_rev is not the current revision), gate (the item is no longer open), request_id_reuse (the request_id was used for a different answer; retrying the identical call replays its result). Returns {request_id, receipt}.",
            || object(
                mutation(
                    vec![
                        ("question_id", string("Question ID (q_...).")),
                        ("option_key", string("Key of the chosen option.")),
                        (
                            "text",
                            string(
                                "Answer or guidance. You can omit option_key when the inbox item has accepts_text_only set to true."
                            )
                        ),
                        (
                            "value",
                            serde_json::json!({
                                "description": "interface_request questions, option answer: the value as JSON of the requested field type (text is used when omitted)."
                            })
                        ),
                        (
                            "plan",
                            string("plan_selection questions only: the plan to run instead.")
                        ),
                        (
                            "difficulty",
                            enumeration(
                                "plan_selection questions only: the difficulty.",
                                &["trivial", "small", "medium", "large"]
                            )
                        ),
                        (
                            "skip_phases",
                            strings("plan_selection questions only: optional phases to skip.")
                        ),
                    ],
                    true,
                ),
                &["question_id"],
            ),
            answer
        ),
        spec!(
            "accord_set_plan",
            "Change an objective's plan",
            &[Op::ObjectiveSetPlan],
            DESTRUCTIVE,
            "Re-plan a running objective: give a plan, a difficulty and/or optional phases to skip (omitted fields keep the current plan's). Results of phases still in the plan are kept; queued and running work of removed phases is cancelled. Recorded as a decision. Confirm with the user first.",
            || object(
                mutation(
                    vec![
                        ("objective_id", string("Objective ID.")),
                        ("plan", string("Plan name (accord_list_plans).")),
                        (
                            "difficulty",
                            enumeration(
                                "trivial, small, medium or large.",
                                &["trivial", "small", "medium", "large"]
                            )
                        ),
                        ("skip_phases", strings("Ids of optional phases to skip.")),
                        ("reason", string("Why (kept on the decision record).")),
                    ],
                    false,
                ),
                &["objective_id"],
            ),
            set_plan
        ),
        spec!(
            "accord_add_criterion",
            "Add an acceptance criterion",
            &[Op::CriterionAdd],
            IDEMPOTENT,
            "Add an acceptance criterion to an objective. Adding criteria after design has started reopens the design (the baseline pins criteria), so confirm with the user.",
            || object(
                mutation(
                    vec![
                        ("objective_id", string("Objective ID.")),
                        (
                            "text",
                            string("What must be true, stated so it can be checked.")
                        ),
                        (
                            "required",
                            boolean("Must be satisfied for readiness (default true).")
                        ),
                        (
                            "check",
                            enumeration("Verification level (default system).", &checks())
                        ),
                    ],
                    false,
                ),
                &["objective_id", "text"],
            ),
            add_criterion
        ),
        spec!(
            "accord_update_criterion",
            "Update an acceptance criterion",
            &[Op::CriterionUpdate],
            IDEMPOTENT,
            "Change an acceptance criterion's text, required flag or check level; omitted fields keep their current value. This creates a new revision: existing evidence for it becomes stale and the design baseline is reopened.",
            || object(
                mutation(
                    vec![
                        ("criterion_id", string("Criterion ID (crit_...).")),
                        ("text", string("New text.")),
                        ("required", boolean("New required flag.")),
                        ("check", enumeration("New verification level.", &checks())),
                    ],
                    true,
                ),
                &["criterion_id"],
            ),
            update_criterion
        ),
        spec!(
            "accord_remove_criterion",
            "Remove an acceptance criterion",
            &[Op::CriterionRemove],
            DESTRUCTIVE,
            "Remove an acceptance criterion (only the user can). The design baseline is reopened. Confirm with the user first.",
            || object(
                mutation(
                    vec![
                        ("criterion_id", string("Criterion ID.")),
                        ("reason", string("Why it is removed (kept in history).")),
                    ],
                    true,
                ),
                &["criterion_id"],
            ),
            |ctx, a| by_id(ctx, a, "criterion_id", Op::CriterionRemove, Kind::Criterion)
        ),
        spec!(
            "accord_decide",
            "Approve or challenge",
            &[Op::ApprovalSubmit],
            IDEMPOTENT,
            "Record the user's approval or challenge of an exact revision of a design baseline, plan, task candidate or integrated candidate. target_rev must be the revision the user actually reviewed (from accord_board/accord_record); if the target has changed since, the decision is rejected as a conflict so it never applies to content the user did not see. A challenge needs a rationale the agents can act on. Only record the user's own decision.",
            || object(
                mutation(
                    vec![
                        (
                            "target_id",
                            string(
                                "ID of the baseline (base_...), plan (plan_...), task (task_...) or candidate (cand_...)."
                            ),
                        ),
                        ("target_rev", integer("Exact revision being judged.", 1)),
                        (
                            "verdict",
                            enumeration("approve or challenge.", Verdict::STRS)
                        ),
                        (
                            "rationale",
                            string("Why; for a challenge, what must change.")
                        ),
                        ("conditions", strings("Conditions attached to an approval.")),
                        (
                            "candidate_commit",
                            string(
                                "Commit being judged (tasks/candidates; default: the target's current commit at target_rev)."
                            ),
                        ),
                    ],
                    false,
                ),
                &["target_id", "target_rev", "verdict", "rationale"],
            ),
            decide
        ),
        spec!(
            "accord_accept_exception",
            "Accept named gaps",
            &[Op::ExceptionAccept],
            IDEMPOTENT,
            "Record the user's explicit acceptance of specific unmet criteria and/or open findings, letting the objective complete as ready_with_accepted_exceptions. It never turns a failing check into a pass; it names the gap as accepted. Only do this when the user explicitly accepts these exact items.",
            || object(
                mutation(
                    vec![
                        ("objective_id", string("Objective ID.")),
                        ("criteria", strings("Criterion IDs accepted as unmet.")),
                        ("findings", strings("Finding IDs accepted.")),
                        (
                            "rationale",
                            string("The user's reason for accepting these gaps.")
                        ),
                    ],
                    false,
                ),
                &["objective_id", "rationale"],
            ),
            accept_exception
        ),
        spec!(
            "accord_revoke_exception",
            "Revoke an accepted exception",
            &[Op::ExceptionRevoke],
            DESTRUCTIVE,
            "Revoke an exception the user accepted earlier: the named gaps count against readiness again (routed findings are routed again). Confirm with the user first.",
            || object(
                mutation(
                    vec![
                        ("exception_id", string("Exception ID (exc_...).")),
                        ("reason", string("Why it is revoked.")),
                    ],
                    true,
                ),
                &["exception_id"],
            ),
            |ctx, a| by_id(ctx, a, "exception_id", Op::ExceptionRevoke, Kind::Exception)
        ),
        spec!(
            "accord_report_finding",
            "Report a finding",
            &[Op::FindingOpen],
            IDEMPOTENT,
            "Report a problem the user found. route sends it to the earliest affected stage: code (a bug → corrective task), interface (design problem → design reopens), assumption (wrong premise → research again), product (ambiguity → a question to the user). phase sends a blocking finding to a custom phase of the plan instead (that phase reopens).",
            || object(
                mutation(
                    vec![
                        ("objective_id", string("Objective ID.")),
                        ("title", string("One-line summary.")),
                        (
                            "detail",
                            string(
                                "What is wrong, how to reproduce, what was expected. Optional; give it whenever the title does not say it all."
                            )
                        ),
                        (
                            "route",
                            enumeration("Earliest affected stage.", Route::STRS)
                        ),
                        (
                            "severity",
                            enumeration(
                                "blocking (prevents readiness, default) or non_blocking.",
                                Severity::STRS,
                            ),
                        ),
                        ("criteria", strings("Criterion IDs affected.")),
                        ("task_id", string("Task the finding concerns, if any.")),
                        (
                            "phase",
                            string(
                                "The id of a custom phase of the objective's plan whose result is wrong (a blocking finding reopens that phase); empty otherwise."
                            )
                        ),
                    ],
                    false,
                ),
                &["objective_id", "title", "route"],
            ),
            report_finding
        ),
        spec!(
            "accord_dismiss_finding",
            "Dismiss a finding",
            &[Op::FindingDismiss],
            DESTRUCTIVE,
            "Dismiss a finding the user judges invalid or irrelevant (only the user can). Its corrective work stops counting toward readiness. Confirm with the user.",
            || object(
                mutation(
                    vec![
                        ("finding_id", string("Finding ID (find_...).")),
                        ("reason", string("Why it is dismissed.")),
                    ],
                    true,
                ),
                &["finding_id", "reason"],
            ),
            |ctx, a| by_id(ctx, a, "finding_id", Op::FindingDismiss, Kind::Finding)
        ),
        spec!(
            "accord_resolve_finding",
            "Resolve a finding",
            &[Op::FindingResolve],
            IDEMPOTENT,
            "Mark a finding resolved by the user's judgement (for example, fixed outside Accord). Normally Accord resolves findings itself once corrective work is verified.",
            || object(
                mutation(
                    vec![
                        ("finding_id", string("Finding ID.")),
                        ("reason", string("How it was resolved.")),
                    ],
                    true,
                ),
                &["finding_id"],
            ),
            |ctx, a| by_id(ctx, a, "finding_id", Op::FindingResolve, Kind::Finding)
        ),
        spec!(
            "accord_control",
            "Pause, resume, cancel or retry",
            &[
                Op::ObjectivePause,
                Op::ObjectiveResume,
                Op::ObjectiveCancel,
                Op::JobRetry
            ],
            DESTRUCTIVE,
            "Control execution: pause an objective (running work stops being scheduled), resume it, cancel it (permanent), or retry_job to re-queue a failed or cancelled job with a fresh attempt budget (job_id from accord_activity). Cancelling cannot be undone — confirm with the user.",
            || object(
                mutation(
                    vec![
                        ("objective_id", string("Objective ID.")),
                        (
                            "action",
                            enumeration("What to do.", &["pause", "resume", "cancel", "retry_job"]),
                        ),
                        ("job_id", string("Job ID for retry_job.")),
                        ("reason", string("Reason (pause/cancel).")),
                    ],
                    false,
                ),
                &["objective_id", "action"],
            ),
            control
        ),
        spec!(
            "accord_backup",
            "Back up Accord",
            &[],
            IDEMPOTENT,
            "Write a consistent backup of Accord's database and artifacts to a directory (default: a new timestamped directory under the data directory's backups/). Returns the directory and sizes.",
            || object(
                vec![(
                    "dest_dir",
                    string(
                        "Absolute destination directory (optional; must not exist or be empty)."
                    ),
                )],
                &[],
            ),
            |ctx, a| {
                let req = BackupRequest {
                    dest_dir: a.trimmed("dest_dir"),
                };
                ctx.engine
                    .backup(ctx.who, &req.dest_dir)
                    .map_err(engine_err)
                    .and_then(|r| to_json(&r))
            }
        ),
        spec!(
            "accord_put_artifact",
            "Store an artifact",
            &[],
            IDEMPOTENT,
            "Store a file (log, screenshot, report) content-addressed and get back its artifact reference {sha256, name, media_type, size} to attach to evidence or a candidate. Give the content as UTF-8 text (content) or base64 (content_base64).",
            put_artifact_schema,
            put_artifact
        ),
        spec!(
            "accord_report",
            "Submit a raw report",
            &[],
            WRITE,
            "Low-level: submit a raw Accord report (request_id, objective_id, expected revisions, typed changes such as objective.update, exception.revoke, or approval.submit). Prefer the typed tools; use this only for operations they do not cover. Each change is {op, id?, expected_rev?, data}.",
            || object(
                mutation(
                    vec![
                        (
                            "objective_id",
                            string("Objective ID (empty only for objective.create).")
                        ),
                        (
                            "expected",
                            json!({"type": "object", "description": "Record ID → revision the report was computed against.", "additionalProperties": {"type": "integer"}}),
                        ),
                        (
                            "changes",
                            array_min(
                                "Typed changes.",
                                json!({
                                    "type": "object",
                                    "properties": {
                                        "op": {"type": "string", "description": "Operation, e.g. objective.update.", "enum": Op::STRS},
                                        "id": {"type": "string", "description": "Target record ID (empty for creations)."},
                                        "expected_rev": {"type": "integer", "description": "Expected current revision of the target.", "minimum": 1},
                                        "data": {"type": "object", "description": "Operation payload."}
                                    },
                                    "required": ["op"],
                                    "additionalProperties": false
                                }),
                                1,
                            ),
                        ),
                        ("note", string("Free-text summary kept in history.")),
                        (
                            "consumer",
                            string("Cursor to acknowledge with last_processed_seq.")
                        ),
                        (
                            "last_processed_seq",
                            integer("Event seq to acknowledge for consumer.", 0)
                        ),
                    ],
                    false,
                ),
                &["changes"],
            ),
            raw_report
        ),
    ]
}

pub(crate) fn evidence_schema() -> Value {
    object(
        vec![
            ("sha256", string("Artifact sha256 (64 hex chars).")),
            (
                "max_bytes",
                integer_range(
                    "Inline text limit (default 65536, max 1048576).",
                    1,
                    1 << 20,
                ),
            ),
            (
                "raw",
                boolean(
                    "Return the full content base64-encoded as content_base64 (default false).",
                ),
            ),
        ],
        &["sha256"],
    )
}

pub(crate) fn put_artifact_schema() -> Value {
    object(
        vec![
            ("name", string("File name, e.g. test-output.txt.")),
            ("content", string("The content as UTF-8 text.")),
            (
                "content_base64",
                string("The content as standard base64 (for binary files)."),
            ),
            (
                "media_type",
                string(
                    "MIME type (default: text/plain for content, application/octet-stream for content_base64).",
                ),
            ),
        ],
        &["name"],
    )
}

// ---------------------------------------------------------------- reads

fn list_objectives(ctx: &Ctx<'_>, _: &Args) -> Result<Value, ToolError> {
    let recs = ctx.engine.list_objectives(ctx.who).map_err(engine_err)?;
    let mut out = Vec::with_capacity(recs.len());
    for r in &recs {
        out.push(objective_summary(r)?);
    }
    Ok(json!({ "objectives": out }))
}

/// A compact objective entry.
pub(crate) fn objective_summary(r: &accord_core::Record) -> Result<Value, ToolError> {
    let o: Objective = r.decode().map_err(engine_err)?;
    let rv = to_json(r)?;
    let mut v = json!({
        "id": r.id,
        "rev": r.rev,
        "state": r.state,
        "title": o.title,
        "phase": o.phase,
        "readiness": o.readiness,
        "repo_path": o.repo_path,
        "updated_at": rv["updated_at"],
    });
    if !o.status_reason.is_empty() {
        v["status_reason"] = json!(o.status_reason);
    }
    if !o.base_branch.is_empty() {
        v["base_branch"] = json!(o.base_branch);
    }
    Ok(v)
}

fn board(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let view: ViewName = a
        .opt("view")
        .unwrap_or("overview")
        .parse()
        .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?;
    ctx.engine
        .view(
            ctx.who,
            ViewRequest {
                objective_id: a.trimmed("objective_id"),
                view,
            },
        )
        .map_err(engine_err)
}

fn snapshot(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let mut kinds = Vec::new();
    for k in a.list("kinds") {
        kinds.push(k.parse::<Kind>().map_err(|e| bad_args(e.to_string()))?);
    }
    let s = ctx
        .engine
        .snapshot(
            ctx.who,
            SnapshotRequest {
                objective_id: a.trimmed("objective_id"),
                kinds,
            },
        )
        .map_err(engine_err)?;
    to_json(&s)
}

pub(crate) fn questions(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let include_closed = a.bool("include_closed").unwrap_or(false);
    let mut objs: Vec<String> = Vec::new();
    // The manager sees its own objective's inbox only.
    let only = match ctx.who.objective_id() {
        Some(o) => o.to_owned(),
        None => a.trimmed("objective_id"),
    };
    if !only.is_empty() {
        objs.push(only);
    } else {
        for r in ctx.engine.list_objectives(ctx.who).map_err(engine_err)? {
            if r.state == ObjectiveState::Completed.as_str()
                || r.state == ObjectiveState::Cancelled.as_str()
            {
                continue;
            }
            objs.push(r.id);
        }
    }
    let mut out: Vec<(usize, usize, Value)> = Vec::new();
    for id in objs {
        let Some(board) = ctx
            .engine
            .inbox_board(ctx.who, &id, include_closed)
            .map_err(engine_err)?
        else {
            continue;
        };
        let title = board.objective_data().title.clone();
        let inbox: std::collections::HashMap<String, (usize, accord_board::InboxItem)> = board
            .inbox()
            .into_iter()
            .enumerate()
            .map(|(i, (q, item))| (q.rec.id.clone(), (i, item)))
            .collect();
        for q in board.questions() {
            let r = &q.rec;
            if r.kind != Kind::Question
                || (!include_closed && r.state != QuestionState::Open.as_str())
                || (q.state == QuestionState::Open && !inbox.contains_key(&r.id))
            {
                continue;
            }
            let mut info = question_info(r, &title);
            info["accepts_text_only"] = json!(q.data.accepts_text_only());
            let from = asker(&board, q);
            if !from.is_null() {
                info["from"] = from.clone();
            }
            let (rank, order) = match inbox.get(&r.id) {
                Some((i, item)) => {
                    let mut blocking = json!({"what": item.blocks});
                    if let Some(t) = item.affected.first() {
                        if !t.part.is_empty() {
                            blocking["part"] = json!(t.part);
                        }
                        if !t.job.is_empty() {
                            blocking["job"] = json!(t.job);
                        }
                    }
                    if !item.merged.is_empty() {
                        blocking["affected"] = json!(item.affected);
                    }
                    info["blocking"] = blocking;
                    let mut entry = json!({
                        "blocks": item.blocks,
                        "original": r.data,
                        "manager_summary": item.manager_summary,
                        "merged": item.merged,
                        "order": i + 1,
                    });
                    if !from.is_null() {
                        entry["from"] = from;
                    }
                    info["inbox"] = entry;
                    (accord_board::inbox_rank(&item.blocks), *i)
                }
                None => (usize::MAX, usize::MAX),
            };
            out.push((rank, order, info));
        }
    }
    // Across objectives too: what each item blocks first (result,
    // objective, phase, part, nothing), then the objective, then its
    // inbox order.
    out.sort_by(|x, y| {
        x.0.cmp(&y.0)
            .then_with(|| {
                x.2["objective_id"]
                    .as_str()
                    .cmp(&y.2["objective_id"].as_str())
            })
            .then(x.1.cmp(&y.1))
    });
    Ok(json!({ "questions": out.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>() }))
}

/// Who asked: the plan's agent name, the phase id and the role of the job
/// behind an agent's request (null for the service's own questions).
fn asker(board: &accord_board::Board, q: &accord_board::Question) -> Value {
    let Some(t) = &q.data.ticket else {
        return Value::Null;
    };
    let Some(job) = board.jobs().iter().find(|j| j.id == t.job_id) else {
        return Value::Null;
    };
    let phase_input = accord_engine::plan::job_phase_id(job.input.as_ref());
    let mut v = json!({"job": job.id, "job_kind": job.kind});
    if let Some(plan) = board.plan() {
        if let Some(ph) = accord_engine::plan::job_phase(plan, job.kind, phase_input) {
            v["phase"] = json!(ph.id);
        }
        if let Some(ag) = accord_engine::plan::job_agent(plan, job.kind, phase_input) {
            v["agent"] = json!(ag.name);
        }
    }
    if !job.subject_id.is_empty() {
        v["subject"] = json!(job.subject_id);
    }
    v
}

fn question_info(r: &accord_core::Record, objective_title: &str) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(r.id));
    m.insert("rev".into(), json!(r.rev));
    m.insert("state".into(), json!(r.state));
    m.insert("objective_id".into(), json!(r.objective_id));
    if !objective_title.is_empty() {
        m.insert("objective_title".into(), json!(objective_title));
    }
    if let Value::Object(d) = &r.data {
        for (k, v) in d {
            m.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    Value::Object(m)
}

fn events_request(who: &Identity, a: &Args) -> EventsRequest {
    let mut consumer = a.trimmed("consumer");
    let mut objective_id = a.trimmed("objective_id");
    // Workers: their consumer is their assignment, their scope their objective.
    if let (Some(asg), Some(obj)) = (who.assignment_id(), who.objective_id()) {
        if consumer.is_empty() {
            consumer = asg.to_owned();
        }
        if objective_id.is_empty() {
            objective_id = obj.to_owned();
        }
    }
    EventsRequest {
        consumer,
        objective_id,
        after: a.int("after"),
        important_only: a.bool("important_only").unwrap_or(false),
        limit: a.int("limit").unwrap_or(0),
    }
}

pub(crate) fn events(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let req = events_request(ctx.who, a);
    let page = ctx.engine.events(ctx.who, req).map_err(engine_err)?;
    to_json(&page)
}

fn wait_duration(a: &Args, default: i64) -> Duration {
    let seconds = a
        .int("wait_seconds")
        .unwrap_or(default)
        .clamp(0, MAX_WAIT_SECONDS);
    Duration::from_secs(u64::try_from(seconds).unwrap_or(0))
}

pub(super) async fn wait_events(
    engine: &Engine,
    who: &Identity,
    a: &Args,
) -> Result<Value, ToolError> {
    let page = engine
        .wait_events(who, events_request(who, a), wait_duration(a, 0))
        .await
        .map_err(engine_err)?;
    to_json(&page)
}

pub(crate) fn ack(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let req = events_request(ctx.who, a);
    let r = ctx
        .engine
        .ack(
            ctx.who,
            AckRequest {
                consumer: req.consumer,
                objective_id: req.objective_id,
                seq: a.int("seq").unwrap_or(0),
            },
        )
        .map_err(engine_err)?;
    to_json(&r)
}

pub(crate) fn record(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let r = ctx
        .engine
        .get_record(
            ctx.who,
            accord_core::service::GetRecordRequest {
                id: a.trimmed("id"),
                history: a.bool("history").unwrap_or(false),
            },
        )
        .map_err(engine_err)?;
    to_json(&r)
}

const DEFAULT_INLINE: usize = 64 << 10;
const PREVIEW: usize = 2048;

pub(crate) fn evidence(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let sha = a.trimmed("sha256").to_ascii_lowercase();
    let (bytes, meta) = ctx
        .engine
        .get_artifact_with_metadata(ctx.who, &sha)
        .map_err(engine_err)?;
    let mut out = json!({ "sha256": sha, "size": bytes.len() });
    if !meta.name.is_empty() {
        out["name"] = json!(meta.name);
    }
    if !meta.media_type.is_empty() {
        out["media_type"] = json!(meta.media_type);
    }
    if a.bool("raw").unwrap_or(false) {
        out["content_base64"] = json!(base64::encode(&bytes));
        return Ok(out);
    }
    let max = a
        .int("max_bytes")
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(DEFAULT_INLINE)
        .clamp(1, 1 << 20);
    match std::str::from_utf8(&bytes) {
        Ok(text) if bytes.len() <= max => {
            out["text"] = json!(text);
        }
        _ => {
            let head = utf8_prefix(&bytes, PREVIEW.min(max));
            if looks_textual(&bytes) {
                out["preview"] = json!(head);
                out["truncated"] = json!(true);
                out["note"] = json!(format!(
                    "Text artifact of {} bytes exceeds the inline limit of {max} bytes; showing the first {} bytes. The user can save it with `accord artifact get {sha} -o FILE`.",
                    bytes.len(),
                    head.len()
                ));
            } else {
                out["binary"] = json!(true);
                out["note"] = json!(format!(
                    "Binary artifact ({} bytes); not shown inline. The user can save it with `accord artifact get {sha} -o FILE`.",
                    bytes.len()
                ));
            }
        }
    }
    Ok(out)
}

/// Whether the first bytes decode as UTF-8 (allowing a cut rune at the end).
fn looks_textual(b: &[u8]) -> bool {
    let n = b.len().min(PREVIEW);
    match std::str::from_utf8(&b[..n]) {
        Ok(s) => !s.contains('\0'),
        Err(e) => e.error_len().is_none() && e.valid_up_to() + 4 > n,
    }
}

/// The longest valid UTF-8 prefix of at most `n` bytes.
fn utf8_prefix(b: &[u8], n: usize) -> String {
    let b = &b[..b.len().min(n)];
    match std::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(e) => String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned(),
    }
}

pub(crate) fn put_artifact(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    use accord_core::service::MAX_UPLOAD_BYTES;
    let (content, default_type) = match (a.opt("content"), a.opt("content_base64")) {
        (Some(_), Some(_)) => return Err(bad_args("give content or content_base64, not both")),
        (Some(t), None) => (t.as_bytes().to_vec(), "text/plain; charset=utf-8"),
        (None, Some(b)) => (
            base64::decode(b.trim()).map_err(|e| bad_args(format!("content_base64: {e}")))?,
            "application/octet-stream",
        ),
        (None, None) => return Err(bad_args("give content (text) or content_base64")),
    };
    if content.len() > MAX_UPLOAD_BYTES {
        return Err(bad_args(format!(
            "artifact exceeds {MAX_UPLOAD_BYTES} bytes"
        )));
    }
    let media_type = match a.trimmed("media_type") {
        m if m.is_empty() => default_type.to_owned(),
        m => m,
    };
    let r = ctx
        .engine
        .put_artifact(
            ctx.who,
            PutArtifactRequest {
                name: a.trimmed("name"),
                media_type,
                content,
            },
        )
        .map_err(engine_err)?;
    to_json(&r)
}

// ---------------------------------------------------------------- mutations

fn value<T: serde::Serialize>(v: &T) -> Result<Option<Value>, ToolError> {
    to_json(v).map(Some)
}

fn change(op: Op, id: &str, rev: Option<i64>, data: Option<Value>) -> Change {
    Change {
        op,
        id: id.to_owned(),
        expected_rev: rev,
        data,
    }
}

/// Normalises a criterion argument (check defaults to system, required to
/// true).
fn criterion_arg(v: &Value) -> Result<Criterion, ToolError> {
    let text = v["text"].as_str().unwrap_or_default().trim().to_owned();
    if text.is_empty() {
        return Err(bad_args("criterion text is required"));
    }
    let check = match v["check"].as_str() {
        None | Some("") => CheckLevel::System,
        Some(s) => s
            .parse()
            .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?,
    };
    Ok(Criterion {
        text,
        required: v["required"].as_bool().unwrap_or(true),
        check,
    })
}

fn start_objective(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let mut criteria = Vec::new();
    for (i, c) in a.0["criteria"].as_array().into_iter().flatten().enumerate() {
        criteria.push(criterion_arg(c).map_err(|e| {
            bad_args(format!(
                "criterion {}: {}",
                i + 1,
                e.message
                    .trim_end_matches(". Fix the arguments and call the tool again.")
            ))
        })?);
    }
    if criteria.is_empty() {
        return Err(bad_args(
            "criteria must list at least one acceptance criterion",
        ));
    }
    let p = ObjectiveCreate {
        title: a.trimmed("title"),
        description: a.s("description"),
        repo_path: a.trimmed("repo_path"),
        base_branch: a.trimmed("base_branch"),
        criteria,
        overrides: None,
        plan: a
            .opt("plan")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        difficulty: a
            .opt("difficulty")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        skip_phases: a
            .0
            .get("skip_phases")
            .is_some_and(|v| !v.is_null())
            .then(|| a.list("skip_phases")),
    };
    let req = ReportRequest {
        changes: vec![change(Op::ObjectiveCreate, "", None, value(&p)?)],
        ..Default::default()
    };
    let mut out = user_report(ctx, a, req)?;
    out["objective_id"] = out["receipt"]["objective_id"].clone();
    Ok(out)
}

/// Pins `expected_rev` (the argument's, else the current revision).
fn pinned(a: &Args, rec: &accord_core::Record) -> i64 {
    a.int("expected_rev").unwrap_or(rec.rev)
}

fn expect_kind(rec: &accord_core::Record, kind: Kind) -> Result<(), ToolError> {
    if rec.kind != kind {
        return Err(engine_err(Error::invalid(format!(
            "{} is a {}, not a {kind}",
            rec.id, rec.kind
        ))));
    }
    Ok(())
}

fn answer(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let ans = Answer {
        option_key: a.trimmed("option_key"),
        text: a.s("text"),
        value: a.0.get("value").filter(|v| !v.is_null()).cloned(),
        plan: a.trimmed("plan"),
        difficulty: a.trimmed("difficulty"),
        skip_phases: a
            .0
            .get("skip_phases")
            .is_some_and(|v| !v.is_null())
            .then(|| a.list("skip_phases")),
    };
    if ans.option_key.is_empty()
        && ans.text.trim().is_empty()
        && ans.value.is_none()
        && ans.plan.is_empty()
        && ans.difficulty.is_empty()
        && ans.skip_phases.is_none()
    {
        return Err(bad_args("give option_key, text or value"));
    }
    let rec = current(ctx, &a.s("question_id"))?;
    expect_kind(&rec, Kind::Question)?;
    let keys: Vec<String> = rec.data["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["key"].as_str().map(str::to_owned))
        .collect();
    // A value with no option answers an interface request directly.
    let mut ans = ans;
    if ans.option_key.is_empty() && ans.value.is_some() && keys.iter().any(|k| k == "answer") {
        "answer".clone_into(&mut ans.option_key);
    }
    if !ans.option_key.is_empty() && !keys.is_empty() && !keys.contains(&ans.option_key) {
        return Err(bad_args(format!(
            "option_key {:?} is not one of the question's options: {}",
            ans.option_key,
            keys.join(", ")
        )));
    }
    let req = ReportRequest {
        objective_id: rec.objective_id.clone(),
        changes: vec![change(
            Op::QuestionAnswer,
            &rec.id,
            Some(pinned(a, &rec)),
            value(&ans)?,
        )],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

/// Ask once or read a ticket. This part runs on the blocking pool.
fn ask_manager(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let ticket = a.trimmed("ticket");
    let (id, request_id) = if ticket.is_empty() {
        let question = a.s("question");
        if question.trim().is_empty() {
            return Err(bad_args("give question (or ticket)"));
        }
        let req = ReportRequest {
            objective_id: a.trimmed("objective_id"),
            changes: vec![change(
                Op::ManagerAsk,
                "",
                None,
                value(&accord_core::ops::ManagerAsk { question })?,
            )],
            ..Default::default()
        };
        let r = user_report(ctx, a, req)?;
        let id = r["receipt"]["records"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (id, r["request_id"].clone())
    } else {
        (ticket, Value::Null)
    };
    let rec = current(ctx, &id)?;
    expect_kind(&rec, Kind::ManagerRequest)?;
    manager_reply_json(ctx, &rec, request_id)
}

/// Subscribe before the first read. Follow-up calls only carry the ticket,
/// so a wakeup can never resubmit a question. Each read rechecks the grant.
pub(super) async fn wait_manager<F>(
    engine: &Engine,
    args: Args,
    run: impl Fn(Args) -> F,
) -> Result<Value, ToolError>
where
    F: Future<Output = Result<Value, ToolError>>,
{
    use tokio::sync::broadcast::error::RecvError;
    use tokio::time::{Instant, timeout_at};
    let deadline = Instant::now() + wait_duration(&args, 30);
    let mut changes = engine.subscribe();
    let first = run(args).await?;
    if first["status"] != "pending" || Instant::now() >= deadline {
        return Ok(first);
    }
    let ticket = Args(Map::from_iter([("ticket".into(), first["ticket"].clone())]));
    loop {
        let finished = match timeout_at(deadline, changes.recv()).await {
            Err(_) | Ok(Err(RecvError::Closed)) => true,
            Ok(Err(RecvError::Lagged(_))) => false,
            Ok(Ok(change)) => {
                if !change.objective_id.is_empty()
                    && first["objective_id"] != change.objective_id
                    && Instant::now() < deadline
                {
                    continue;
                }
                false
            }
        };
        // A final read covers a missed notification or a revoked grant.
        let mut reply = run(ticket.clone()).await?;
        if finished || reply["status"] != "pending" || Instant::now() >= deadline {
            if let Some(id) = first.get("request_id") {
                reply["request_id"] = id.clone();
            }
            return Ok(reply);
        }
    }
}

fn manager_reply_json(
    ctx: &Ctx<'_>,
    rec: &accord_core::Record,
    request_id: Value,
) -> Result<Value, ToolError> {
    let d = &rec.data;
    let mut out = json!({
        "ticket": rec.id,
        "objective_id": rec.objective_id,
        "status": rec.state,
        "question": d["question"],
    });
    if !request_id.is_null() {
        out["request_id"] = request_id;
    }
    match rec.state.as_str() {
        "answered" => {
            out["answer"] = d["answer"].clone();
            out["based_on"] = d["based_on"].clone();
        }
        "failed" => {
            let why = d["failure"].as_str().unwrap_or_default();
            out["answer"] = json!(format!(
                "The manager cannot answer: {why}. The board status follows; items for you are in accord_questions as they are."
            ));
            out["board"] = ctx
                .engine
                .view(
                    ctx.who,
                    ViewRequest {
                        objective_id: rec.objective_id.clone(),
                        view: ViewName::Overview,
                    },
                )
                .map_err(engine_err)?;
        }
        _ => {
            out["note"] = json!(
                "The manager has not replied yet: call accord_ask_manager with this ticket later, or watch accord_events."
            );
        }
    }
    Ok(out)
}

fn add_criterion(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let c = criterion_arg(&a.value())?;
    let req = ReportRequest {
        objective_id: a.trimmed("objective_id"),
        changes: vec![change(Op::CriterionAdd, "", None, value(&c)?)],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn update_criterion(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    if a.opt("text").is_none() && a.bool("required").is_none() && a.opt("check").is_none() {
        return Err(bad_args("give at least one of text, required, check"));
    }
    let rec = current(ctx, &a.s("criterion_id"))?;
    expect_kind(&rec, Kind::Criterion)?;
    let mut v = rec.data.clone();
    if let Some(t) = a.opt("text") {
        v["text"] = json!(t);
    }
    if let Some(r) = a.bool("required") {
        v["required"] = json!(r);
    }
    if let Some(c) = a.opt("check") {
        v["check"] = json!(c);
    }
    let c = criterion_arg(&v)?;
    let req = ReportRequest {
        objective_id: rec.objective_id.clone(),
        changes: vec![change(
            Op::CriterionUpdate,
            &rec.id,
            Some(pinned(a, &rec)),
            value(&c)?,
        )],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

/// An op on an existing record carrying a [`Reason`].
fn by_id(ctx: &Ctx<'_>, a: &Args, id_arg: &str, op: Op, kind: Kind) -> Result<Value, ToolError> {
    let rec = current(ctx, &a.s(id_arg))?;
    expect_kind(&rec, kind)?;
    let reason = Reason {
        reason: a.trimmed("reason"),
    };
    let req = ReportRequest {
        objective_id: rec.objective_id.clone(),
        changes: vec![change(op, &rec.id, Some(pinned(a, &rec)), value(&reason)?)],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn decide(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let verdict: Verdict = a
        .s("verdict")
        .parse()
        .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?;
    let target_rev = a.int("target_rev").unwrap_or(0);
    if target_rev <= 0 {
        return Err(bad_args(
            "target_rev is required (the exact revision being judged)",
        ));
    }
    let rec = current(ctx, &a.s("target_id"))?;
    if !matches!(
        rec.kind,
        Kind::Baseline | Kind::Plan | Kind::Task | Kind::Candidate
    ) {
        return Err(engine_err(Error::invalid(format!(
            "{} is a {}; only a baseline, plan, task or candidate can be approved or challenged",
            rec.id, rec.kind
        ))));
    }
    if rec.rev != target_rev {
        let mut stale = BTreeMap::new();
        stale.insert(
            rec.id.clone(),
            accord_core::error::ConflictDetail {
                expected: target_rev,
                actual: rec.rev,
            },
        );
        return Err(engine_err(Error::conflict_revisions(
            format!("{} is now at rev {}, not rev {target_rev}", rec.id, rec.rev),
            &stale,
        )));
    }
    let mut commit = a.trimmed("candidate_commit");
    if commit.is_empty() {
        commit = match rec.kind {
            Kind::Task => rec.data["candidate_commit"].as_str().unwrap_or_default(),
            Kind::Candidate => rec.data["commit"].as_str().unwrap_or_default(),
            _ => "",
        }
        .to_owned();
    }
    let p = accord_core::ops::ApprovalSubmit {
        target: Ref {
            id: rec.id.clone(),
            rev: target_rev,
        },
        candidate_commit: commit,
        verdict,
        rationale: a.trimmed("rationale"),
        conditions: a.list("conditions"),
    };
    let mut expected = BTreeMap::new();
    expected.insert(rec.id.clone(), target_rev);
    let req = ReportRequest {
        objective_id: rec.objective_id.clone(),
        expected,
        changes: vec![change(Op::ApprovalSubmit, "", None, value(&p)?)],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn accept_exception(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let ex = Exception {
        criteria: a.list("criteria"),
        findings: a.list("findings"),
        rationale: a.trimmed("rationale"),
    };
    if ex.criteria.is_empty() && ex.findings.is_empty() {
        return Err(bad_args("name at least one criterion or finding"));
    }
    let req = ReportRequest {
        objective_id: a.trimmed("objective_id"),
        changes: vec![change(Op::ExceptionAccept, "", None, value(&ex)?)],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn report_finding(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let p = FindingOpen {
        title: a.trimmed("title"),
        detail: a.s("detail"),
        route: a
            .s("route")
            .parse()
            .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?,
        severity: match a.opt("severity") {
            None | Some("") => Severity::Blocking,
            Some(s) => s
                .parse()
                .map_err(|e: accord_core::ParseEnumError| bad_args(e.to_string()))?,
        },
        criteria: a.list("criteria"),
        task_id: a.trimmed("task_id"),
        phase: a.trimmed("phase"),
    };
    let req = ReportRequest {
        objective_id: a.trimmed("objective_id"),
        changes: vec![change(Op::FindingOpen, "", None, value(&p)?)],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn control(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let obj = a.trimmed("objective_id");
    let reason = Reason {
        reason: a.trimmed("reason"),
    };
    let ch = match a.s("action").as_str() {
        "pause" => change(Op::ObjectivePause, &obj, None, value(&reason)?),
        "resume" => change(Op::ObjectiveResume, &obj, None, None),
        "cancel" => change(Op::ObjectiveCancel, &obj, None, value(&reason)?),
        "retry_job" => {
            let job_id = a.trimmed("job_id");
            if job_id.is_empty() {
                return Err(bad_args("job_id is required for retry_job"));
            }
            change(Op::JobRetry, "", None, value(&JobRetry { job_id })?)
        }
        _ => {
            return Err(bad_args(
                "action must be pause, resume, cancel or retry_job",
            ));
        }
    };
    let req = ReportRequest {
        objective_id: obj,
        changes: vec![ch],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn set_plan(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let obj = a.trimmed("objective_id");
    let opt = |k: &str| {
        a.opt(k)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let p = accord_core::ops::ObjectiveSetPlan {
        plan: opt("plan"),
        difficulty: opt("difficulty"),
        skip_phases: a
            .0
            .get("skip_phases")
            .is_some_and(|v| !v.is_null())
            .then(|| a.list("skip_phases")),
        reason: a.trimmed("reason"),
    };
    if p.plan.is_none() && p.difficulty.is_none() && p.skip_phases.is_none() {
        return Err(bad_args("give plan, difficulty or skip_phases"));
    }
    let req = ReportRequest {
        objective_id: obj.clone(),
        changes: vec![change(Op::ObjectiveSetPlan, &obj, None, value(&p)?)],
        ..Default::default()
    };
    user_report(ctx, a, req)
}

fn raw_report(ctx: &Ctx<'_>, a: &Args) -> Result<Value, ToolError> {
    let req: ReportRequest =
        serde_json::from_value(a.value()).map_err(|e| bad_args(format!("invalid report: {e}")))?;
    if req.changes.is_empty() {
        return Err(bad_args("changes must contain at least one change"));
    }
    user_report(ctx, a, req)
}
