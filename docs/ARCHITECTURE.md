# Accord architecture

The behavioural contract of the Rust workspace under `crates/`. Wire names
(JSON fields, record kinds, states, op names, event types, error codes) and the
SQL schema (`crates/accord-store/src/schema.sql`) are the contract between
components. If code and this file disagree, fix one of them in the same change.
What is unproven is in [GAPS.md](GAPS.md).

## Purpose and scope

Accord turns an objective (title, description, acceptance criteria, an existing
local Git repository) into a researched brief, an agreed design, a reviewed
plan, independently reviewed implementation, an integrated candidate and
recorded verification evidence. AI workers (Claude Code, Codex) do the work in
the background; the user directs it from an MCP app or the `accord` CLI.

Accord runs under one developer account on macOS, Linux or a Windows 11
WSL 2 guest. An existing Git checkout needs explicit local trust. The
harness owns any remote session. Accord has no public service, team
permission model, distributed executor or automatic publishing.

## Architecture: everything is an MCP client

```
 Claude / Codex / Hermes┐ (stdio via `accord mcp`, or URL + bearer)
 accord CLI ────────────┼──▶ accordd: MCP over Streamable HTTP, 127.0.0.1, stateless
 Claude Code / Codex ───┘       (rmcp SDK; tools filtered per identity)
   workers (child processes of accordd, attempt-scoped bearer token)
```

- **One service, `accordd`**, built on the official `rmcp` SDK (3.13), serves
  MCP over Streamable HTTP at `http://127.0.0.1:<port>/mcp`: stateless (no MCP
  sessions), JSON responses, no SSE. Default port 7337, else a free port; the
  actual URL is published in `<data>/endpoint.json`. There is no socket or
  private RPC.
- **Instance check**: `endpoint.json` also carries `instance_key`, a fresh
  secret per service start. `GET <url>/instance?nonce=<hex>` (no auth)
  answers `{"proof": sha256("accord-instance-proof\n<key>\n<nonce>")}`. The
  CLI, editor launcher and `accord mcp` bridge require this proof before
  sending the owner token from the home directory. The bridge checks on
  each request. An explicit `--url` must match the published URL exactly
  to use that token. For an older endpoint file without a key, upgrade
  and restart `accordd`. To configure a loopback endpoint manually, supply
  an explicit credential with `--token` or `ACCORD_TOKEN`. Blank values
  are rejected. With both URL and credential set explicitly, the caller
  is responsible for verifying the destination.
- **Clients**, all speaking MCP to that endpoint:
  - apps (Claude Desktop / Claude Code via the stdio bridge `accord mcp`, or
    any host that takes a URL + bearer header);
  - `accord`, the terminal client (every subcommand except `config`,
    `service`, `connect`, `mcp`, `version` is one MCP tool call);
  - workers launched by the scheduler, configured with an MCP server entry
    named `accord` pointing back at the service.
- **Host/Origin**: `Host` must be loopback (`localhost`, `127.0.0.1`, `::1`) or
  listed with `--allow-host`; a request with an `Origin` must match a loopback
  `http://` origin or `--allow-origin` (else 403). Non-loopback bind is refused.
- **A worker's final chat message is not parsed and carries no authority.**
  Only accepted tool calls count.

### Bearer permissions

The service rejects missing or invalid MCP credentials with HTTP 401.
The [tool registry](../crates/accord-mcp/src/tools/mod.rs) filters both
`tools/list` and `tools/call`. The [engine](../crates/accord-engine/src/permission.rs)
checks identity, read scope and permitted operations.

| Credential | Access |
|---|---|
| Owner | All user MCP tools. Only the owner can issue a temporary editor session. The 32-byte owner token lives in `<data>/user.token` (64 hex digits, mode 0600). |
| Full named client | All user MCP tools, including plan edits and starting work in trusted repositories. Named credentials cannot access the editor. |
| Read-only named client (viewer) | Objective lists, boards, snapshots, questions, events, records, activity and evidence. A global viewer also sees service status. A repository viewer sees only objectives pinned to the granted checkout and their referenced evidence. Its event reads require an objective ID. Viewers cannot acknowledge events or change records. |
| Worker attempt | Only its objective and the tools allowed for its job and role. The daemon must own the running attempt, the job must be running and the assignment active. A restart invalidates the token even before recovery. The attempt row stores its SHA-256 hash. |

The [local CLI](OPERATIONS.md#client-access) manages repository trust and named
grants. Each named client request checks the verifier in `client-tokens/<name>`
so one client can be rotated or revoked independently. See the
[repository viewer tests](../crates/accord-mcp/tests/tools.rs) and
[attempt ownership tests](../crates/accord-engine/tests/mcp.rs).

## Inside the service

| component (design name) | where | does |
|---|---|---|
| MCP transport | `accord-mcp` (`http.rs`, `server.rs`, `bridge.rs`, `client.rs`) | Streamable HTTP, bearer auth, Host/Origin checks, per-identity `tools/list`/`tools/call`, stdio bridge, client helper |
| tool registry | `accord-mcp/src/tools` (`user.rs`, `worker.rs`, `schema.rs`) | one table of tools: audience, required ops, JSON Schema, annotations, handler |
| permission manager | `accord-engine/src/permission.rs` | token → identity; `allowed_ops_for(persona, job kind)`; op matrix + job-kind check; approval / implementer / tester rules; read scope |
| check-in protocol | `accord-engine/src/report` | one report = one write transaction (below) |
| validation | `accord-engine/src/validation.rs` | payload validation and gate rules per op |
| workflow engine | `accord-engine/src/workflow` (`mod.rs`, `jobs.rs`, `findings.rs`) | settle: supersede stale approvals/baselines/plans, automatic findings, routing, resolution, escalations, wanted jobs, reconcile job table, objective status |
| persona manager | `accord-engine/src/persona.rs` | role → profile selection, provider independence, assignments, attempt tokens |
| event dispatcher | `accord-engine/src/events.rs` | event pages, cursors, post-commit broadcast, long-poll |
| runtime (scheduler write path) | `accord-engine/src/runtime.rs` | `finish_attempt`, `budget_exhausted`, `exec` |
| judgments and views | `accord-board` | pure functions over a snapshot: approval currency, acceptance, readiness, phase, six views |
| SQLite storage | `accord-store` | records, revisions, events, receipts, cursors, assignments, jobs, attempts, artifact index; artifact files; backup |
| scheduler / executor | `accord-sched` | claim, leases, budgets, recovery, sleep; workspace prep, prompts, launch, outcome; `WorkspaceInspector` |
| providers | `accord-provider` | launch `claude -p`, `codex exec`, script workers with MCP config, sandbox and tool rules |
| worktrees | `accord-worktree` | git worktrees/branches, merges, commits; never pushes; user checkout untouched |
| configuration repository | `accord-config` (`ConfigRepo`), opened once in `accordd/src/config_repo.rs` | `<data>/config` Git repo: plans, selector, projects, skills; validate-then-commit, history, rollback, outside-edit sync; one instance shared (clone) by the MCP tools, the web editor and the engine's plan source |
| configuration tools | `accord-mcp/src/tools/config.rs` | the plan-authoring tools and the `build_plan` prompt over `ConfigRepo` (below) |
| web editor | `accord-ui` (assets + axum router), backend `accordd/src/ui.rs` | `/ui` on the MCP listener: static app + `/ui/api/*` over `ConfigRepo` |

### Crates

| crate | kind | contents |
|---|---|---|
| `accord-core` | lib | records, exec rows (assignment, job, attempt), events, config + data-dir files, ops + payloads, `permitted()`, `terminal_ops()`, error codes, service request/response types, ids, `Clock`, `WorkspaceInspector` |
| `accord-store` | lib | SQLite (rusqlite, bundled): one writer connection (`BEGIN IMMEDIATE`) + read pool, triggers, artifacts, backup |
| `accord-board` | lib | currency, acceptance, readiness, phase, views; plan-aware judgments (round limits, approval subjects, user gates) |
| `accord-engine` | lib | the `Engine` façade and the modules above; `PlanSource` (plan configuration: built-in or the `accord-config` repository) |
| `accord-worktree` | lib | git operations |
| `accord-provider` | lib | provider adapters, process handling (scrubbed env, process group kill, redacted log tee) |
| `accord-sched` | lib | `Scheduler` |
| `accord-plan` | lib | plan/selector/projects file types, validation with located problems, resolution and preview, built-in plans, authoring guide, JSON schemas |
| `accord-config` | lib | `ConfigRepo`: the Git-backed configuration repository (system `git`; process mutex + file lock in `.git`) |
| `accord-ui` | lib | web editor: embedded HTML/JS/CSS, axum router, `ConfigBackend` trait, `UiAuth`, `MemoryBackend` + `accord-ui-dev` binary for UI work |
| `accord-mcp` | lib | transport + tool registry (`EngineBackend`, `with_config`), prompts |
| `accordd` | bin | wiring: data dir, lock, config, token, config repository, engine, HTTP (MCP + `/ui`), scheduler, signals |
| `accord` | bin | CLI over MCP, stdio bridge, trust, doctor, offline checkpoints, connection settings, per-user launchd and systemd registration, plan and project editing, skills and UI |
| `accord-e2e`, `accord-systest` | test | black-box suites against real `accordd`/`accord` processes with fake script workers; `accord-fakeworker` binary |

Conventions: edition 2024, `#![forbid(unsafe_code)]`, tokio; the engine, store
and git calls are synchronous and run on the blocking pool from async code;
time through an injectable `Clock`; IDs deterministic (below).

## Data directory

`$ACCORD_HOME`, else `~/Library/Application Support/Accord` (macOS), else
`$XDG_DATA_HOME/accord` or `~/.local/share/accord`. `accordd --home` overrides.
Directories are created 0700.

| path | contents |
|---|---|
| `accord.sqlite3` (+ `-wal`, `-shm`) | the database (WAL, foreign keys on), 0600 |
| `artifacts/<sha[0:2]>/<sha256>` | content-addressed blobs (index in table `artifacts`), 0600; unreferenced ones pruned after `retention.artifact_days` |
| `config.json` | optional; merged over the defaults |
| `config/` | the configuration repository (Git): `plans/<name>.yaml`, `selector.yaml`, `projects.yaml`, `skills/<name>/SKILL.md` (docs/PLANS.md) |
| `user.token` | user bearer token, 0600, created on first start |
| `client-tokens/` | local client verifiers, excluded from checkpoints |
| `endpoint.json` | `{url, pid, instance_key}` of the running service, 0600; removed on shutdown |
| `accord.lock` | exclusive lock; a second `accordd` on the same directory refuses to start |
| `worktrees/<objective>/` | Task and integration checkouts with original base in `.origin`, task base in `.base.json` and a guard for a recovered integration. Review, verification and read checkouts are disposable. |
| `trust/` | Local grants binding the canonical checkout and its Git metadata to this home |
| `logs/` | `<attempt>.log` worker logs (0600, token redacted); launchd stdout/stderr |
| `backups/<timestamp>/` | backups (`accord backup`; files 0600); retention keeps `retention.keep_backups` automatically named snapshots, including the one just written. Explicit destinations and legacy snapshots without a retention marker are preserved |

Configuration operations, including first-time initialization, require an exclusive
lock on `config/.git/accord.lock`. Keep this file in place. Accord stages
changes in a private index. To commit, it acquires Git’s index lock, verifies
the shared index still matches its starting state, and publishes the new index.
If Git reports a
lock such as `config/.git/index.lock`, allow the writer to finish and retry.
For crash recovery, stop Accord and verify that every Git process or editor
using this repository has exited. Remove only the abandoned lock named by
Git, inspect the repository with `git status`, and retry the operation.

Branches created in the user's repository: `accord/<objective>/<task>`,
`accord/<objective>/integration`. Nothing is pushed.

## Invariants

1. **Single writer.** All writes go through the engine, each in exactly one
   store write transaction (`BEGIN IMMEDIATE` on the single writer
   connection), never nested. The scheduler writes only through
   `Engine::exec`, `finish_attempt`, `budget_exhausted`.
2. **Revisions and events are immutable** (SQL triggers). Every record change
   writes a new revision and at least one event in the same transaction.
3. **One mutation path for the board**: `Engine::report`. Scheduler outcomes
   change jobs/attempts and then settle the objective the same way.
4. **Atomicity.** A report's record changes, events, receipt, cursor ack,
   attempt log, derived changes and jobs commit together or not at all.
5. **Reads never schedule or write** (snapshot, view, record, activity,
   events, status).
6. **Only the workflow engine creates jobs** (`reconcile`, by dedupe key).
7. **Approvals bind to exact content.** An approval is current only while
   its target's content is unchanged since the judged revision (see
   Acceptance); stale approvals are flipped to `reopened`.
8. **Agreement never overrides a failing check.** Readiness comes from
   evidence; an agent approve in an attempt that opened a blocking finding is
   recorded as a challenge; only a user exception can cover a failing
   required criterion, and the verdict is then `ready_with_accepted_exceptions`.
9. **One terminal result per attempt.** After an attempt's terminal report is
   accepted, its further reports are refused unless they are exact replays.
10. **Commits are observed, not claimed.** Task and candidate commits are read
    from the worktrees by the service.

### Git and database recovery

`accord-engine/src/effects.rs` serializes changes per objective. It rolls back
a preview, journals the requested Git work under `engine.git.<objective>`,
and releases the SQLite writer during task commits, mechanical integration and
interface plan saves. Other objectives and lease renewals can proceed. The
engine records the result and replays the operation with the same identity,
inputs and expected revisions. The accepting transaction clears the journal.
The scheduler holds claims on affected objectives and reconciles interruptions
before normal recovery. An unfinished observation goes through attempt recovery.

An interface proposal identifies the objective plan decision and the SHA-256 of
the reviewed YAML. A save compares the file under the config lock. Conflicts
require another review. A matching proposal message and identical bytes
identify an already committed save on replay. Plan editor renames use a
create-only precondition. For existing names the editor sends the original
file hash. Legacy clients that omit the precondition still use unconditional
saves.

The service checks ancestry on task submission. When integration returns a
conflicting task to its author, the coordinator starts a merge and preserves
the index across retries. The author resolves and stages files before
committing. An unresolved index or missing base ancestry blocks submission.
Service merges report `merged` or `merge_failed`, `build_ran: false` and
`build_result: "skipped"`. Legacy records with a blank build command are
projected as skipped on read. A worker reporting a pass or failure must
provide the build command. A merge can advance a plan that omits the
integrator phase, but it cannot satisfy a required build.

## Identifiers

| object | ID |
|---|---|
| record created by change *i* of report *r* | `<prefix>_<hash16("r/i/sub")>` (`objective.create`: sub 0 objective, k+1 for criterion k) |
| coordinator-authored record | `<prefix>_<hash16("r/derive/n")>` |
| assignment | `asg_<hash16("obj/persona/subject/n")>` |
| job | `job_<hash16("job/<dedupe_key>")>` |
| attempt | `att_<hash16("job/n")>` |
| user request ID (generated) | `req_` + 24 hex |
| worker tool request ID | `wrk:<attempt>:<hash16("tool\n" + canonical args)>` |
| attempt report without a request ID | `att:<attempt>:<hash16(canonical changes)>` |

`hash16` = first 16 hex chars of sha256.

## Check-in protocol (`Engine::report`)

A report is `{request_id, objective_id, expected{id→rev}, changes[{op, id?,
expected_rev?, data}], consumer?, last_processed_seq?, note?}`. One report =
one write transaction:

0. **Request ID.** The user must send one (user tools generate and echo it).
   An attempt that sends none gets `att:<attempt>:<hash16(changes)>`; worker
   tools always derive `wrk:…` and replay a stored receipt of the same actor
   before calling the engine.
1. **Authenticate** inside the transaction: an attempt identity is
   re-validated (attempt, job running; assignment active); its report must
   name its own objective and may only ack its own consumer (= assignment ID).
2. **Idempotency.** If a receipt exists for the request ID: same content hash
   → return it with `replayed=true` (only the cursor ack is applied; nothing
   is dispatched); different hash → `request_id_reuse`. Content hash = sha256
   of canonical JSON `{actor, changes, expected, note, objective_id}` (ack
   fields excluded).
3. **One terminal result.** If the attempt's terminal report was already
   accepted → `gate` ("this job is already complete; stop").
4. **Permissions** for every change, before anything else: the persona matrix
   (`accord_core::ops::permitted`) and, for attempts, the job-kind set
   (`allowed_ops_for`) plus companions (design: `section.put/remove`).
5. **Shape and expected revisions.** `objective.create` must be the only
   change, with no `objective_id` and no `expected`. Otherwise every
   `expected[id]` and `expected_rev` is checked against current revs before
   anything is applied; all stale records are listed in one `conflict`.
   `expected_rev` is ignored on pause/resume/cancel/`job.retry`. Then the
   objective state: cancelled → refused for everyone; failed → refused for
   agents.
6. **Apply** changes in order (validation + gate rules below). An agent
   approve is downgraded if this attempt opened a blocking finding in this or
   an earlier report. `verify.complete` is checked after all changes.
7. **Attempt log** (`meta` key `engine.attempt.<attempt>`): request IDs,
   records created, blocking findings opened, and the first report containing
   a terminal op of the job kind.
8. **Settle**: supersede + advance to a fixpoint (≤ 64 rounds), then store
   phase, readiness, state, reason.
9. `report.accepted` event, receipt, cursor ack, commit; then one post-commit
   notice to subscribers (scheduler wake, event long-polls).

Any error rolls back everything. Tool results: `isError` with JSON
`{code, message, details}`; codes `invalid`, `unauthorized`, `forbidden`,
`not_found`, `conflict`, `request_id_reuse`, `gate`, `internal`, plus
transport codes `invalid_arguments`, `unknown_tool`, `unavailable`.

User-tool conveniences: an edit of an existing record pins the revision read
at call time unless `expected_rev` is given; retrying an already-applied edit
with the same request ID re-pins to the original revision so it replays.

**Events and cursors.** `events` returns events with `seq > cursor` (or
`after`) ascending, ≤ 500 per page, never writes; `wait_seconds` (≤ 50)
long-polls an empty page. `ack`: `last_seq = max(last_seq, min(seq,
newest_seq))`; a cursor's objective scope is fixed when first created. An
agent's consumer is always its assignment ID, scoped to its objective.

## Tools

### User tools (apps and `accord`)

| tool | ops required | CLI |
|---|---|---|
| `accord_status` | — | `accord status` |
| `accord_list_objectives` | — | `accord objective list` |
| `accord_board` (view: overview, design, decisions, work, findings, acceptance) | — | `accord board <obj> [view]` |
| `accord_snapshot` | — | `accord snapshot` |
| `accord_questions` (each item: record data, `objective_title`, `blocking {what, part, job}`, `from {agent, phase, job, job_kind}`, `inbox`; ordered by `blocking.what` across objectives; merged items folded into their target) | — | `accord questions [obj] [--all]` |
| `accord_events` / `accord_ack` | — | `accord events --consumer C [--wait N] [--ack]` / `accord ack` |
| `accord_record` | — | `accord record`, `accord objective show` |
| `accord_activity` | — | `accord activity` |
| `accord_evidence` | — | `accord artifact get` |
| `accord_put_artifact` | — | `accord artifact put` |
| `accord_backup` | — (user only) | `accord backup [dir]` |
| `accord_start_objective` (optional `plan`, `difficulty`, `skip_phases`) | `objective.create` | `accord objective create\|start [--plan] [--difficulty] [--skip]` |
| `accord_set_plan` | `objective.set_plan` | `accord objective plan <obj> [--plan] [--difficulty] [--skip\|--no-skip] [--reason]` |
| `accord_ask_manager` (`objective_id`, `question`, or `ticket` to fetch a reply; `wait_seconds`) | `manager.ask` | `accord ask <obj> "<question>" [--wait N]` |
| `accord_answer_question` (`option_key`, `text`, typed `value`; plan choice: `plan`, `difficulty`, `skip_phases` for `plan_selection`) | `question.answer` | `accord answer <q> [--option] [--text] [--value <json>]` |
| `accord_add_criterion` / `_update_` / `_remove_` | `criterion.*` | `accord criterion add/update/remove` |
| `accord_decide` | `approval.submit` | `accord decide` |
| `accord_accept_exception` / `accord_revoke_exception` | `exception.accept` / `.revoke` | `accord exception accept/revoke` |
| `accord_report_finding` (optional `phase`) / `_dismiss_` / `_resolve_finding` | `finding.open` / `.dismiss` / `.resolve` | `accord finding open [--phase]/dismiss/resolve` |
| `accord_control` (pause, resume, cancel, retry_job) | `objective.pause/resume/cancel`, `job.retry` | `accord objective pause/resume/cancel`, `accord retry` |
| `accord_report` (raw report, e.g. `objective.update`) | per change | `accord report --file <file\|->` |

### Configuration tools (user only; docs/PLANS.md "Authoring plans")

Offered when the backend has a `ConfigRepo` attached (`EngineBackend::with_config`;
`accordd` always attaches one). No engine ops; workers get `unknown_tool`.
Repository calls run on the blocking pool. Validation failures are tool
errors `invalid` with `details.problems[]` = `{path, message, line, column}`
(line/column located in the YAML); deletions refused for references carry
`details.referrers`. Write tools take `message` and `via` (`app` | `cli`),
recorded as the commit's actor.

| tool | CLI |
|---|---|
| `accord_plan_guide` (skill text, guide, profiles, built-ins, schemas) | `accord skill show` (skill only) |
| `accord_list_plans` / `accord_get_plan` | `accord plan list` / `show` |
| `accord_validate_plan` / `accord_preview_plan` | `accord plan validate` / `preview [name] [--file F\|-]` |
| `accord_save_plan` / `accord_delete_plan` / `accord_init_plans` | `accord plan save` / `delete` / `init` |
| `accord_get_selector` / `accord_save_selector` | `accord selector show` / `save` |
| `accord_list_projects` / `_get_` / `_save_` / `_delete_project` | `accord project list` / `show` / `set` / `delete` |
| `accord_list_skills` / `_get_` / `_save_` / `_delete_skill` | — |
| `accord_config_history` (optionally `diff_commit`) / `accord_config_rollback` | `accord plan history` / `diff` / `rollback` |

MCP prompt `build_plan` (optional argument `work`): the shipped
`skills/accord-plan-author/SKILL.md` plus an instruction to start with
`accord_plan_guide`; the prompts capability is advertised and the bridge
forwards `prompts/list` / `prompts/get`. `accord skill install|export` write
the same file to `~/.claude/skills` or a zip; `accord ui` prints the web
editor link. Neither is a tool call.

### Web editor (`/ui`)

Merged into the MCP HTTP server (`serve_http_with`); paths it does not serve
fall through to the MCP router, so they stay behind the bearer check.
`GET /ui/` and `/ui/assets/*` are public static files (strict CSP, no
external requests). `/ui/api/*` requires the owner or a temporary editor
bearer. Only the owner can issue a session via `POST /ui/api/session`.
The daemon stores a bounded set of session hashes in memory. A session
expires within an hour and cannot authenticate to MCP. The editor
uses the same Host allowlist and Origin rules as `/mcp`, refuses
cross-site state changes and is `no-store`. Routes: `session`; `plans`
(`GET`, `/{name}` `GET|PUT|DELETE`, `validate`, `preview`); `selector`
(`GET|PUT`, `validate`); `projects` (`GET|PUT` whole file, `validate`,
`/{name}` `PUT|DELETE` one entry); `skills`; `profiles`; `schema`;
`history`, `history/{commit}/diff`, `history/{commit}/rollback`; `status`
(files with problems + recent outside edits). Each request first syncs the
repository (committing hand edits). Commits record the actor `web_editor`.
Validation returns `agent_order` so the editor keeps the YAML's agent order.

### Worker tools (attempt identities)

Every worker sees `accord_checkin` (call first: assignment, job
`{id, kind, subject_id, round, input}`, objective, the record kinds its role
needs, cursor, instructions, `terminal_tools`), `accord_board`,
`accord_record`, `accord_events`, `accord_ack`, `accord_evidence`,
`accord_put_artifact` (not the manager), `accord_report_finding`,
`accord_ask_question`,
`accord_request_interface` (`interface.request`; withheld when the phase's
`max_interface_requests` is 0, and for select and supply jobs),
`accord_park` (`job.park`), `accord_consult` (`consult.request`; only when
the phase has `talk_to` targets with `when: anytime` present in the
objective), plus:

| job kind | persona | step tools | terminal tool (op) |
|---|---|---|---|
| select | selector (read-only; no other Accord tools) | — | `accord_select_plan` (`plan.select`) |
| research | researcher | — | `accord_submit_brief` (`brief.put`) |
| design | architect | — | `accord_propose_design` (`section.put`/`section.remove`… + `baseline.propose`, one report) |
| challenge | challenger | — | `accord_submit_verdict` (`approval.submit` on the baseline) |
| plan | planner | — | `accord_submit_plan` (`plan.propose`) |
| plan_check | architect | — | `accord_submit_verdict` (`approval.submit` on the plan) |
| implement | implementer | — | `accord_submit_task` (`task.submit`) or `accord_block_task` (`task.block`) |
| review | reviewer | — | `accord_submit_verdict` (`approval.submit` on the task at its candidate commit) |
| integrate | integrator | — | `accord_record_candidate` (`candidate.record`) |
| verify | tester | `accord_record_evidence` (`evidence.record`, one per criterion) | `accord_complete_verification` (`verify.complete`) |
| custom | author (a custom `document` phase) | — | `accord_submit_output` (`output.submit`: title, summary, body, optional `data` object) |
| custom_check | checker (of a custom `document` phase) | — | `accord_submit_verdict` (`approval.submit` on the output at its current rev) |
| consult | the consulted phase's author agent (its own assignment/session, read-only checkout); may ask the user / consult onward / park as its own phase allows | — | `accord_answer_consult` (`consult.answer`: `{answer, ruling?, data?}`; a dispute needs a ruling) |
| manage | manager (one assignment/session per objective, read-only checkout, reserved slot); read tools `accord_questions` (its inbox), `accord_activity`, board/record/events/evidence; ability-gated `accord_manager_answer`, `accord_manager_guide`, `accord_manager_note`, `accord_manager_approve`, `accord_answer_consult` (`rule_disputes`) | — | `accord_manager_reply` (`manager.reply`: `{answer, based_on}`) |
| supply | the supplying phase's author agent (own assignment/session of that phase, read-only checkout; no other Accord write tools) | — | `accord_supply_field` (`field.supply`: `{name, value}`) |

Every author terminal tool (`accord_submit_brief`, `accord_propose_design`,
`accord_submit_plan`, `accord_submit_task`, `accord_record_candidate`,
`accord_complete_verification`, `accord_submit_output`) takes an optional
`data` object: the phase's declared outputs (see "Typed data"). A refused
`data` comes back as tool error code `validation` with `details.problems`
(`[{path, message}]`, every problem); nothing is recorded and the worker may
retry. `accord_checkin` also returns `inputs` (the phase's resolved inputs,
re-read at every call), `input_notes` (inputs omitted because their phase
was skipped), `outputs` (`{phase, scope, declared, builtin}` for authors) and
`interface_requests` (this phase's requests: request, outcome, `path` to read,
`supply_pending`). `accord_request_interface` answers "already available"
as a successful result `{already_available: true, path}`.

A custom `changes` phase reuses implement/review: its task (key
`phase-<id>`, `phase` = the phase id) is run by the phase's agent as
implementer and checked by its check agent as reviewer. Custom jobs carry
`{"phase": <id>}` in their input. Document authors and checkers see `output`
records at check-in. Task jobs receive selected document fields in `inputs`.
`accord_report_finding` takes an optional `phase` (a custom phase id) to send
a finding back to that phase.

`accord_ask_question` is withheld (MCP list, engine, provider deny list
and prompt) when the job's phase has `questions: forbidden`; the check-in
instructions name only the finding, question and park tools the identity
has. Agents' free text may not contain control characters other than tab
and newline (`invalid`, except artifact content). `accord_evidence` by an
agent reads only uploads for its own objective, structured evidence and
build log references from that objective, or its attempt logs. The same
access check precedes attaching a reference to a report. Quoting a hash
in ordinary text grants no access. A worker retry with the
same request ID replays the stored result, including after the subject's
revision moved.

Worker tools take no record IDs, commits or request IDs: the target is the
job's subject (verdicts pin its current rev; review verdicts its
`candidate_commit`), commits are observed, the request ID is derived. Defaults:
findings of implement/review jobs name the job's task; agents' questions are
tickets of the asking job (see "Communication"). Errors carry a hint (re-check in, fix arguments, stop).

## Communication: tickets, consultations, the manager

docs/PLANS.md "Who a phase may talk to" and "Manager". Engine:
`accord-engine/src/tickets.rs`, `consult.rs`, `manager.rs`; board:
`accord-board/src/comms.rs`; prompts: `accord-sched/src/comms.rs`.

- **Tickets.** `question.ask`, `interface.request` and `consult.request`
  from an agent return at once; the record carries a `ticket`
  (`{blocks: nothing|part|result, part, job_id, insist}`, default
  `result`). `accord_checkin` returns `tickets` (state and typed answer),
  `rulings` (on the phase's disputes) and `guidance` (the manager's). A
  terminal op is refused with `gate` (`details: {open_tickets, park: true}`)
  while a result-blocking ticket of the job is open. `job.park
  {done_so_far, waiting_on}` (or an attempt that ends with such a ticket
  open and no terminal report) ends the attempt `parked`: the job turns
  `waiting`, `attempt_base` is raised so no attempt is charged, and when
  every result-blocking ticket is answered the same job is queued again,
  so it resumes in the same assignment (provider session) with "Where you
  left off" and the answers in its prompt. Other jobs run on. A ticket
  question never holds the objective (`objective_wide_question_open`
  ignores it) and is never revisited by `revisit_asker`. A `nothing`
  ticket adds no task to the question's `blocks`, shows no `blocked_work`,
  is not a readiness gap and does not keep the objective in
  `waiting_input` or delay the acceptance question. Answering it after
  submission records the decision without rerunning the job. The user or
  an authorized manager must [report a contradiction](PLANS.md#late-answers)
  explicitly.
- **Consultations.** `consult.request {phase, question, context, blocks}`
  is allowed for the phase's `talk_to` targets with `when: anytime`
  present in the objective (per-target `max` per objective; an accepted
  `talk_to` interface request adds one for the rest of the objective). It
  creates a `consultation` record (`chain`: the phases that asked; a chain
  never visits a phase twice; deeper than `MAX_CONSULT_DEPTH` → a user
  question, consultation `redirected`). The workflow adds a `consult` job
  (`consult:<id>`) on the target phase author's assignment; it answers with
  `consult.answer`, which the asker's ticket delivers. A consultation never
  approves anything.
- **Disputes.** When a check runs out of rounds, the phase's effective
  `on_no_accord` chain (`ResolvedPlan::effective_no_accord`, normalized) is
  walked: step *k* = number of earlier disputes of the same subject. A
  `{consult: …}` step opens a dispute consultation (both positions in
  `dispute`) and waits; its answer needs a `ruling`
  (`side_with_author|side_with_checker|guidance`), recorded as a `decision`
  (subject `ruling`) and shown to both sides; each ruled dispute adds one
  round to the bound (`consult::ruled`). The next exhaustion takes the next
  step; `ask_human`/`accept`/`fail` behave as before; past the end →
  `ask_human`. A ruling never overrides failing evidence: readiness still
  needs passing checks.
- **Manager.** Items for the user are its inbox: `accord_questions` adds
  `inbox` per question (`Board::inbox`, ordered by `inbox_rank`: result,
  objective, phase, part, nothing). A question merged by `add_context`
  into an open one is left out (`Board::merged_away`); answering the
  target answers each merged question the same answer validates for
  (not interface requests). `manager.ask`
  creates a `manager_request` (`trigger: ask`). Explicit asks receive
  separate turns and tickets. Internal triggers can share a turn. The manager step
  (`Wtx::manager_step`, every settle, never held by open questions) also
  raises requests for inbox items its abilities cover, finished phases
  (`digest`) and disputes naming it, keeps at most one `manage` job per
  objective (`manage:<first pending request>`, input `requests`), and fails
  pending requests with the reason when the manager cannot run (disabled,
  no agent, out of `max_turns`, objective finished or paused) or its job
  failed (no question is raised). A running or waiting manage job counts
  as live even at `max_turns`; a queued retry past `max_turns` is
  cancelled. The default agent runs on profile `claude`, or the first
  phase author's profile when `claude` is not configured (`apply_plan`).
  Ungranted manager tools are not listed (`unknown_tool`). Ability-gated ops check the plan's `can`
  and record a `manager_note` naming the ability; manager answers and
  approvals mark the question `manager: {ability, based_on, job_id}`. The
  manager persona's allowed ops are only `manager.*` and `consult.answer`,
  so evidence, approvals as a checker, exceptions, criteria, acceptance,
  plan ops and repository writes are refused by the permission layer.
- **Views.** `overview.plan_decisions` lists plan selections and re-plans
  only (decision subject `plan`), not rulings. `decisions` adds `consultations`, `rulings` and `manager`
  (requests and notes); `work` adds `tickets` and `waiting_jobs`.

## Gate rules (per op)

| op | who | rule |
|---|---|---|
| `objective.create` | user | title; ≥ 1 criterion with text; valid overrides; `repo_path` inside a git work tree (stored as its top level); base branch = given (must resolve to a commit) or the current branch (detached HEAD is an error); an explicit plan/difficulty/skips must resolve (unknown plan → `not_found`, illegal skip or difficulty → `invalid`). Creates objective + criteria and decides the plan (see Plans) |
| `objective.set_plan` | user | objective not completed/cancelled; ≥ 1 of plan, difficulty, skip_phases (missing fields keep the current plan's; skips are kept only for the same plan); resolves like an explicit choice, records a decision, cancels jobs and releases assignments the new plan does not have, keeps results of phases still present |
| `plan.select` | selector (select job) | the objective waits for its selector job; rationale; difficulty valid; skips only optional phases the selector may skip |
| `objective.update` | user | non-blank title if given; valid overrides |
| `objective.pause` | user | from active, waiting_input or blocked |
| `objective.resume` | user | from paused or failed → active |
| `objective.cancel` | user | → cancelled, queued and active jobs revoked, scheduler stops their worker groups |
| `criterion.add/update/remove` | user | text required; update/remove only an active criterion. A new revision makes evidence for older revisions stale and the baseline non-current (design reopens) |
| `brief.put` | researcher | summary; every source titled; creates or updates the objective's single brief (state current). A changed brief does not by itself supersede a baseline |
| `section.put` / `section.remove` | architect (design attempt) | design open: a current brief and no current approved baseline. Put = create/replace by key (unchanged content writes nothing); remove needs a current section |
| `baseline.propose` | architect | design open; rationale; ≥ 1 current section. Pins every current section, every active criterion and the brief; round = latest + 1; records the architect's approve |
| `approval.submit` | see right | target exists at exactly `target.rev` (else conflict); judge by kind: baseline → challenger (provider ≠ architect's unless `allow_same_provider`) or user; plan → architect or user; task → that task's reviewer assignment (provider ≠ implementer's) or user; candidate → user only. Challenge needs a rationale |
| — on a baseline | | latest baseline, state proposed → approved / challenged |
| — on a plan | | latest plan, state proposed → approved (its `planned` tasks → `pending`) / challenged |
| — on a task | | state in_review and `candidate_commit` equals the task's → approved; challenge → implementing with `review_cycles+1`, or escalated at `max_review_cycles × (1 + continue grants)` |
| — on a candidate | | optional commit must match; recorded only (no effect on readiness) |
| — on an output | | the phase's checker assignment (subject `<obj>:<phase>`; provider ≠ the author's when the check has `independent_provider`) or user; output proposed → approved (`accepted_round` = round) / challenged. The approval binds to the exact output revision |
| `output.submit` | the phase's author (custom job) | the job's phase is a custom `document` phase (`phase`, if given, must match); title and body non-blank; `data`, if given, a JSON object, validated against the phase's declared outputs when it declares any (free-form otherwise; see "Typed data"); the phase's output (record `out_…`, key = phase id) not proposed or approved. Creates it or writes a new revision: round + 1, `submitted_rev`, state proposed |
| `interface.request` | any agent of an agent job (not select/supply) | the job's phase allows requests (`max_interface_requests` > 0, else `forbidden`); `why` non-blank; `kind` field (`from_phase`, `name`, `field` = a field declaration) or talk_to (`target` or `from_phase`, `when`, `max`); not a repeat of a declined request (same kind, supplier/target, asker, name); not the same request already open (`gate`); fewer than `max_interface_requests` earlier requests of this phase reached the user; `accord_plan::propose_interface` on the objective's resolved plan and the plan file (at the objective's config commit vs now) accepts it. Refusals: `invalid` with `details.kind = "validation"`; nothing to change: `invalid` with `details.kind = "already_available"` and `details.path`. Otherwise an `interface_request` question (see "Typed data") |
| `field.supply` | the supply job's agent | `name` = the job's field; the value fits the field's declaration (and its repository checks); stored in the phase's `published.supplied` (a new revision of the published record; the phase's result and approvals are untouched); the request is marked supplied |
| `plan.propose` | planner | current approved baseline and no current approved plan; ≥ 1 task; unique keys (no `~r`), titles; criteria active; deps name other plan tasks, acyclic; every active required criterion covered. A live non-corrective earlier task with the same key and content is carried over; other live non-corrective tasks are cancelled; new tasks `planned` (key suffixed `~r<round>` if taken) |
| `task.submit` | the task's implementer | task implementing; commit, base and branch from the inspector (worker values ignored; payload used only if the worktree does not exist); commit non-empty and ≠ base when the base is known → in_review |
| `task.block` | the task's implementer | reason; task implementing → blocked (a `task_blocked` question follows) |
| `candidate.record` | integrator | commit/branch observed; the integration HEAD must contain every approved task commit (`gate` otherwise); every live task approved at its current commit and listed exactly once at that commit, nothing else listed; environment defaults to the objective's. pass → built, fail → build_failed; all earlier non-superseded candidates → superseded |
| `evidence.record` | tester | procedure; criterion active (`criterion_rev`, if given, must be current); candidate = the verify job's subject, which must be built (`candidate_id`, if given, must match); valid artifact sha256s. Immutable |
| `verify.complete` | tester | every required active criterion lacking current evidence on the job's candidate before this attempt has evidence from this attempt, or is named by a finding or question of this attempt (an objective-wide question covers all) |
| `finding.open` | anyone | title; criteria active; task exists; `phase`, if given, names a custom phase of the plan. Candidate = the verify job's subject for a tester, else the current candidate |
| `finding.resolve` / `finding.dismiss` | user | finding open or routed; its unapproved corrective task is cancelled and its open product question withdrawn |
| `question.ask` | agents | title; no options (free-text question) or ≥ 2, keys/labels unique and non-blank; `blocks` name tasks or criteria of the objective (empty = objective-wide; for implement/review jobs the tool fills in the job's task unless the ticket blocks `nothing`) |
| `question.answer` | user | question open; an existing option key or text; escalations with options need a key (except `task_blocked`, `product_finding`). `interface_request`: `add`, `add_and_save` (only when offered), `answer` (text, or `value` = JSON of the field type, validated; `value` alone implies `answer`) or `decline` (optional text). Merged duplicates (`add_context`) get the same answer |
| `exception.accept` | user | rationale; names ≥ 1 active criterion or existing finding; covered routed findings' corrective tasks are cancelled |
| `exception.revoke` | user | exception accepted → revoked; covered routed findings whose corrective task was cancelled return to open |
| `job.retry` | user | a failed or cancelled job of the objective: re-queued with a fresh attempt budget; open `job_failed`/`no_progress` questions on it answered `retry`; a failed objective → active |

No op lets an agent add, change or remove criteria, answer questions, accept
exceptions or dismiss/resolve findings.

## Plans

Every objective runs from its **resolved plan** (`docs/PLANS.md`), stored on
the objective record (`plan`: the `accord_plan::ResolvedPlan` plus the
configuration commit) when it is decided and never re-read from YAML.
Objectives without one (created before plans) run the built-in `full` at
`medium`. `Engine::set_plan_source` installs the configuration (`accordd`:
the `accord-config` repository; default: built-in plans, no selector, i.e.
`full`/`medium`).

- **Decision** (`objective.create`, `objective.set_plan`): `accord_plan::decide`
  → *resolved* (applied; a `decision` record keeps plan, difficulty, source,
  rationale), *needs selector job* (phase `selecting`; one `select` job,
  persona selector, read-only, reports `plan.select`; the rules map its
  difficulty), or *needs user* (`plan_selection` question: accept the
  proposal, `plan:<name>`, or a plan/difficulty/skips answer). No phase job
  is created before the plan is resolved.
- **Absent phases**: no research → no brief required; no design → plans pin
  no baseline; no breakdown → the coordinator initially writes one task over every
  active criterion and approves the work plan ("no breakdown in plan"). Adding
  required criteria without a redesign keeps approved tasks and creates a
  dependent task for the remaining criteria. No
  integrate → the service merges approved task commits
  (`WorkspaceInspector::integrate`) into a coordinator candidate, a conflict
  makes a `build_failed` candidate plus a blocking code finding ("Merge
  conflict…") whose task restarts on the partial merge; no verify → no
  evidence (acceptance `user` or `none`).
- **Checks**: no `check` → the coordinator approves ("no check in plan");
  `max_rounds` from the plan (else the config limit); `independent_provider`
  per check. `on_no_accord`: `ask_human` (continue / accept latest / stop /
  free-text guidance), `fail` (objective failed), `{consult: <phase>|manager}`
  (see "Communication"), `accept` (latest result
  approved by the coordinator; open objections become non-blocking findings;
  for correction rounds the findings are accepted and a still-failing
  required criterion leaves the objective `blocked`). A human correction
  exception covers only the failed required criteria and findings listed in
  the question. The question pins their revisions and the candidate, if any.
  A changed revision or missing scope requires a fresh decision.
- **User gates**: `human` (`approve: always|never|when` + `when`
  conditions; `human.approve: true|false` still reads as always/never) is
  evaluated with `accord_plan::human_required` when the phase's result is
  accepted (`Board::human_needed`): facts = the objective's difficulty, the
  phase's declared outputs (per-task arrays for task-scoped phases), the
  check rounds it used, and `consulted` (`Board::phase_consulted`: one of
  the phase's agents consulted another phase, or a dispute in the phase was
  put to a consulted agent or the manager). Required → a `phase_approval` question once the
  phase's result is approved (reject + text reopens the phase with the text
  as guidance). For implementation and custom changes, the subject includes
  the approved task revision and commit. Resubmitting at the same commit
  needs a new approval. With `acceptance: user`, the final question binds
  the result to every active required criterion and its revision. Older
  decisions missing these revisions require confirmation when the objective
  next settles. With `acceptance: none`, completion follows the last phase.
- **Findings** go to the earliest present phase at or after the one they
  affect (code → implement, interface → design, assumption → research);
  beyond implement → the user. A finding naming a custom `phase` goes to
  that phase: a document is reopened (the author writes a new revision; the
  finding resolves when a newer revision is approved), a changes phase gets
  a corrective task tagged with the phase (based on its latest commit).
  Code findings in a plan without `implement` get a corrective task in the
  last changes phase.
- `on_attempts_exhausted: fail` fails the objective when a job fails for
  good instead of raising `job_failed`.
- **Custom phase kinds** (`kinds:`; each resolved phase carries its kind
  definition, so the content hash changes with it). Phases run in plan
  order: a custom phase starts when every earlier phase is done (generic
  ordered-phase rule) and its result is its record — `document`: the
  `output` record approved at its latest round; `changes`: its phase task
  approved. Prompts get the kind's `instructions` (author) or
  `check_instructions` (checker) after the persona role and before the
  agent's instructions; kind `network: true` opens the network for both.
  Later phases receive approved earlier documents (all by default; with an
  explicit `handoff`, only the listed phase ids), `data` as JSON. A changes
  phase task starts `pending` on every approved task (its worktree merges
  them) and is merged into the candidate like any task; without an
  `implement` phase it covers every active criterion and the service
  integrates after the last changes phase. Rounds: `check.max_rounds`, else
  `max_design_rounds` (documents) / `max_review_cycles` (changes); a
  document beyond it raises `output_rounds` (or applies `on_no_accord`).
  `acceptance: user|none` completes after the last phase, custom ones
  included.

- **Typed data** (`docs/PLANS.md` "Typed inputs and outputs"; engine
  `typed.rs`, board `published.rs` / `interface.rs`):
  - *Declared outputs* are validated on the terminal report with
    `accord_plan::validate_outputs` (missing required, unknown, wrong type;
    paths prefixed `data.`), then `deferred_output_checks` run through the
    `WorkspaceInspector` (`file_exists` in the job's workspace,
    `commit_exists` in the repository; skipped when the inspector cannot
    tell). A worker value for a built-in (service-filled) name is refused.
    A phase with required outputs and no `data` is refused. Scope: per task
    for implement and `changes` phases (`data` on `task.submit`), per phase
    otherwise. Reports by the user or the coordinator are not checked.
  - *Storage*: one `published` record per phase (`pub_…`, key = phase id):
    `submitted` (declared values per submission subject: brief, baseline,
    plan, task or candidate id), `service` (per-task `files`, observed at
    `task.submit` with `WorkspaceInspector::changed_files`) and `supplied`
    (fields added later by supply jobs). Documents keep their declared
    values on the output's `data`. Supplying a new value leaves existing
    phase approvals intact. A task review checks its own submitted values
    even when a sibling has advanced the shared publication revision.
  - *Published JSON* (`Board::phase_published`, the one function used by
    prompts, checkin, conditions and views): research `brief {summary,
    body}`; design `baseline {round, sections: [keys]}`; breakdown
    `tasks [{id, title, criteria, deps}]`; implement / changes `tasks: {<task
    id>: {branch, worktree, base, head, files, …declared}}` for approved
    tasks; integrate `branch`, `head`, `merged` (task commits) + declared;
    verify `criteria: {<criterion id>: {result, command, exit_code}}` +
    declared; document `title`, `summary`, `body` + declared; every phase
    adds its `supplied` fields. `<phase>.<field>` of a per-task (or
    per-criterion) field is `{id: value}`. Only accepted results publish. Verification publishes evidence for the
    current criterion revision, candidate and verification environment. Optional
    command and exit code observations each publish as `null` when unknown.
  - *Inputs* (`Board::job_inputs`): the phase's normalised `inputs` (the
    check's for checkers): `<phase>` = everything published, `<phase>.<field>`
    = that field; built-in items are rendered as before. Without a list:
    everything every earlier phase published, except that the tester (a
    `verify` phase) gets nothing from breakdown or implement (fresh eyes).
    Missing optional values are omitted; each phase skipped for the
    objective adds a one-line note; values the user answered directly to
    this phase's interface requests are added under `<from>.<name>`. The
    scheduler resolves the inputs once for both the prompt and links to
    interface answers. `accord_checkin` returns the full selected values.
  - *Implementation and review.* The scheduler and `accord_checkin` use
    `Board::task_handoff`. At dispatch, `job.input.task_handoff` captures
    the assigned role, task and criterion revisions, commits, upstream
    fields, omissions and board cursor. The prompt includes this snapshot
    once and previews short scalar inputs. It leaves document bodies for
    check-in. Use `accord_record` with `history=true` to read a specific
    source by ID and revision. Reviewers also receive `task_submission`
    when the captured submission still matches.
    `task_handoff_status` identifies changed dependencies, newly supplied
    or missing inputs, decisions and updates since dispatch. Its `legacy`
    flag identifies references reconstructed for an older job. The latest
    `job.input.answers`, tickets, rulings and guidance follow the live
    check-in cursor. The service rejects a verdict on a stale review.
  - *Interface requests*: `interface.request` raises an `interface_request`
    question (subject `<asking phase>:<n>`, source = the asking agent, a
    ticket of the asking job; `blocks` names the task for implement/review
    jobs unless the ticket blocks `nothing`) carrying the
    request, the amended `ResolvedPlan`, the YAML diff (the plan file's when
    it can be amended, else the affected phases'), whether saving is offered
    (and whether comments would be lost) and whether the supplier had
    finished. Answers: `add` → the amended plan becomes a new revision of the
    objective's plan (decision record, source user); `add_and_save` → also
    `PlanSource::save_plan` (accord-config `ConfigRepo::save_plan`, actor =
    the user, message naming the objective, phase and agent; the engine never
    writes files); `answer` → the value (validated against the field) is
    delivered to the asker as input `<from>.<name>`, no plan change; `decline`
    → refusal (+ text). The answer reaches the asking job through its
    ticket (a parked job is queued again; it is not revisited). If the
    supplier had finished
    when the user answered `add`/`add_and_save`, a `supply` job (key
    `supply:<question>`) runs first and the asker's phase waits for it; an
    unfinished supplier publishes the field as part of its (now required)
    outputs. `talk_to` requests only amend the plan (with the request's
    `max`, if given).

## Workflow (`advance`)

Run in every accepted report and every attempt outcome. Nothing happens for
paused, cancelled or failed objectives. Each round: supersede, then at most one
record-changing step, repeated to a fixpoint:

1. **Supersede**: stale approvals → `reopened` (`approval.reopened`);
   baselines/plans that are not the latest or no longer current → `superseded`.
2. **Completion check**: if readiness ≠ not_ready, nothing else runs (see
   Acceptance) and, unless a verify attempt on the current candidate is in
   flight (running, no terminal report yet), queued jobs are cancelled.
3. **Automatic findings** (coordinator, blocking, route code): the latest
   candidate is `build_failed` and no finding names it; or a required,
   non-excepted criterion is `failed` on the current candidate and no blocking
   finding on that candidate names it (one failure, one finding).
4. **Route** one open blocking finding not covered by an exception:
   - `code` → corrective task (`pending`, `corrects_finding`, criteria copied
     (else the named task's), no deps, `base_commit` = the finding's
     candidate commit, else the newest built/build_failed candidate's, else
     empty = base branch head). Correction rounds are counted per distinct
     candidate; beyond `max_correction_rounds × (1 + grants)` → escalate;
   - `interface` → every baseline superseded (design reopens);
   - `assumption` → brief invalidated and baselines superseded (research
     round n+1, then design);
   - `product` → objective-wide user question (`product_finding`).
   Non-blocking findings stay open for the user.
5. **Resolve** routed findings: code — corrective task approved and a newer
   current candidate includes it and every named criterion is satisfied;
   interface/assumption — an approved baseline newer than the finding;
   product — its question answered.
6. **Task questions**: escalated task → `review_cycles` question; blocked
   task → `task_blocked` question (blocks the task).
7. While an objective-wide question is open, no jobs are created.
8. **Jobs wanted** (first matching stage):

| stage | condition | job (dedupe key) | input |
|---|---|---|---|
| research | no current brief | `research:<obj>:<1+times invalidated>` | round, assumption findings, objective-wide answers |
| challenge | latest baseline proposed | `challenge:<baseline>` | baseline ref, round |
| design | otherwise, no approved baseline | `design:<obj>:<round>`; escalate `design_rounds` when rounds since the last challenger/user approval ≥ `max_design_rounds × (1+grants)` | previous baseline, rationale, challenges, interface findings, answers |
| plan_check | latest plan proposed on the approved baseline | `plan_check:<plan>` | plan, baseline |
| plan | otherwise, no approved plan | `plan:<obj>:<round>:<baseline>`; escalate `plan_rounds` when plans on this baseline ≥ `max_plan_rounds × (1+grants)` | baseline, previous plan + challenges, answers |
| implement | task pending with all deps approved → assign implementer and reviewer, task → implementing; task implementing | `implement:<task>:<review_cycles>[:a<n>]` | task, round, answers naming it, review challenges, corrected finding |
| review | task in_review | `review:<task>:<commit>[:a<n>]` | task, commit, round, answers |
| integrate | all live tasks approved, no non-superseded candidate (built or build_failed) with exactly those commits | `integrate:<obj>:<hash16(task@commit…)>:<n candidates>` | task commits |
| custom (document) | every earlier phase done; the phase's output is missing, challenged or reopened | `custom:<obj>:<phase>:<round>`; escalate `output_rounds` at the round limit | `{phase}` |
| custom_check | the phase has a check and its output is proposed | `custom_check:<output>:<submitted_rev>` | `{phase}` |
| custom (changes) | every earlier phase done, no live phase task → create task `phase-<id>`; then implement/review as above | as implement/review | `{phase}` |
| verify | current candidate with a required criterion lacking current evidence | `verify:<cand>:<hash16(crit@rev…)>` (a live verify job for the candidate keeps its key) | candidate, commit, all lacking criteria, environment |

   Tasks blocked by an open question get no jobs. `:a<n>` = n answered
   questions naming the task.

9. **Reconcile** the job table: queued jobs no longer wanted → cancelled;
   missing → inserted (`max_attempts = max_attempts_per_job`) unless a
   running job of the same kind and subject exists; cancelled → re-queued;
   a queued verify job gets the current lacking list as input; succeeded but
   still wanted → re-queued if the user answered a question since its last
   attempt, or its last report changed records and attempts remain, else a
   `no_progress` escalation.
10. **Status**: ready and no verify attempt in flight on the current
    candidate → `completed`, phase `done`, reason = readiness (ready with
    one in flight → `active`, see "Partial results wait");
    objective-wide question open, or open questions and no queued/running job
    → `waiting_input`; an impossible assignment → `blocked` (reason e.g.
    `no_independent_provider`, `no_profile_configured_for_<persona>`); else
    `active`. Paused, cancelled, failed are kept. `completed` is not kept: a
    later accepted report that breaks readiness moves the objective back.

**Partial results wait.** While a queued or running job's latest attempt has
not delivered its terminal report, the records created by that job's attempts
since its last terminal report are *deferred*: their blocking findings are not
routed, their failing evidence derives no automatic finding and resolves
nothing (so no corrective task is created and the candidate under verification
stays current). They are processed in the `advance` of the terminal report, or
once the job is no longer queued/running (succeeded, failed for good,
cancelled). An attempt that ends without a terminal report and is retried
keeps them deferred until the retry's terminal report. Evidence stays recorded;
questions are not deferred.

**Verification.** A current, accepted `verify.complete` is mandatory even
when the plan declares no outputs or required criteria. Its request ID and
input hash are recorded with the phase's published data in the same
transaction as the receipt. The hash covers the candidate ID, commit,
verification phase and active criterion revisions. The board reads this
marker directly. Passing evidence without a report keeps the objective open.
A retry carries the remaining checks, possibly none. Current failures, blocking
findings and required user decisions remain independent gates. A changed
verification report also changes the subject of human approval.

**Escalations** (coordinator questions with `escalation`; at most one open per
kind and subject):

| escalation | options | effect of the answer |
|---|---|---|
| `design_rounds`, `plan_rounds`, `correction_rounds` | continue, accept, stop (or text) | continue or text grants another full bound (text reaches the author); accept takes the latest result (objections → non-blocking findings; correction rounds → an exception); stop cancels the objective |
| `review_cycles` | continue, accept, stop (or text) | continue: task escalated → implementing (another bound); accept approves the task as the user |
| `plan_selection` | accept, `plan:<name>` (or plan/difficulty/skips) | the plan is resolved and the phases start |
| `phase_approval` | approve, reject (or text = reject) | approve: the next phase starts; reject: the phase reopens |
| `acceptance` | accept, reject (or text = reject) | accept: completed; reject: work reopens with the text |
| `task_blocked` | continue (guidance text), stop | task → implementing, blocker cleared, answer passed to the implementer |
| `output_rounds` | continue, accept, stop (or text) | as `design_rounds`, for one custom document phase (subject `<obj>:<phase>`) |
| `job_failed`, `no_progress` | retry, stop | retry: job re-queued with a fresh attempt budget |
| `product_finding` | none (text) | finding resolved with the answer |
| `manual_model` | one per eligible profile | assignment created on the chosen profile |

**Worker questions** (no `escalation`): an agent's question is a ticket of
the asking job (see "Communication"): the answer is delivered to that job
(a parked job is queued again and resumes in its session); the asker's
stage is not re-run. A question without a ticket (older records) asked by
persona P re-runs P's stage while its artifact is not approved. Prompts carry answered
questions that are objective-wide or name the job's task or criteria (title,
chosen option and consequences, free text); the tester gets only
objective-wide worker/`product_finding` answers; process escalations reach no
prompt.

## Role assignment and model selection

- The plan names the agent of each phase (author, and checker of its
  `check`); the agent's `profile` (reduced by difficulty when it is a map)
  picks entries of `profiles[name] = {provider, model, effort, args}`,
  `providers[name] = {kind: claude|codex|script, binary, args, env}`:
  one profile → fixed; a list → deterministic choice seeded by sha256 of
  `objective/persona/subject`; `ask` → `manual_model` question. The
  assignment records the plan's agent name. The selector job uses the
  selector's `agent.profile`.
- Provider independence (unless `allow_same_provider`, and only where the
  plan's check says `independent_provider`): challenger ≠ architect's
  provider, reviewer ≠ the task implementer's (enforced when the assignment
  is created — candidates filtered — and again at `approval.submit`); plan
  checker ≠ planner's (at assignment). No eligible profile → objective `blocked`.
- Assignment subjects: the objective (researcher, architect, challenger,
  planner, integrator), the task (implementer, reviewer; also the agents of
  a custom changes phase), the candidate (tester), `<obj>:<phase>` (author
  and checker of a custom document phase). An active assignment is reused across rounds and retries (same
  provider session); the tester gets a fresh assignment for every new verify
  job. Implementer and reviewer are assigned together when a task starts.
- Built-in `full`: researcher, architect, planner, integrator `claude`;
  challenger, implementer, reviewer, tester a pick from `claude`/`codex`
  (with the independence filter).
- Prompts and invocations carry the plan's agent instructions, skills
  (`<config>/skills/<name>/SKILL.md` under "Skills"; a missing file fails
  the job), the phase's `handoff` (what context the prompt includes),
  `tools` (Claude allowed tools; stated for Codex), `tools_deny` (denials
  win) and `network`.

## Acceptance and readiness (`accord-board`)

**Approval currency** (content, not rev equality): an approval is current iff
it is `recorded`, its target exists with the same kind, `1 ≤ target.rev ≤
current rev`, and the target's content is unchanged — baseline: not
superseded and every pinned section/criterion still current at the pinned rev
with the same sets; plan: not superseded, its baseline current when present,
its task set = the live non-corrective implementation tasks, and without a
baseline its tasks cover every active required criterion; task: `candidate_commit` equals the task's and
the task is not planned/pending/cancelled; candidate: not superseded and the
commit matches. Gate judgments: approved baseline = state approved, current,
with current approves from architect-or-user and challenger-or-user (one user
approve fills both); approved plan = on the approved baseline, current,
approve from architect or user; task approved = state approved with a current
reviewer-or-user approve for its commit. A current candidate can be
`merged` or `built` and must include exactly the live tasks, each approved
at its current commit. A service merge with no build records `skipped`.
Current evidence = for the criterion's current rev and the current candidate
(ID and commit).

**Per active criterion**, first match wins:

| status | when |
|---|---|
| `blocked` | a linked task is blocked/escalated, or an open question names the criterion or a linked task (objective-wide questions are a separate gap) |
| `failed` | newest evidence (current criterion rev) on the newest `built` candidate is `fail` — also while corrective work makes that candidate non-current |
| `missing_work` | no linked task, a linked task not approved, or no current candidate |
| `stale_evidence` | evidence exists but none is current |
| `missing_evidence` | integrated, no evidence |
| `satisfied` | newest current evidence is `pass` |

**Readiness** = list of gaps: no approved baseline; no approved plan; a live
task not approved at its current commit; no current candidate; any open
question (except agents' tickets that block `nothing`); a missing current final verification report when verification is configured; a required active criterion not satisfied; an open/routed blocking
finding. `ready` ⇔ no gaps. `ready_with_accepted_exceptions` ⇔ every gap is a
criterion or finding gap named by an accepted exception. Else `not_ready`.

**Phase**: research (no current brief) → design (no approved baseline) →
planning (no approved plan) → implementation (a live task not approved) →
integration (no current candidate) → verification (not ready) → done. A
custom phase in progress shows as phase `custom` with the objective's
`phase_id`. Outputs: current while approved at their latest round and not
reopened; an unapproved document of a present phase is a readiness gap. The
board lists outputs (Design view: documents before the first code-producing
phase, Work view: later ones) and phase tasks with their `phase`; the
overview's plan summary lists the custom phases and the objective's
interface `amendments`; the overview's `published` holds every phase's
published data (by phase id); an open `interface_request` question carries
`interface` (request, why, diff, whether saving is offered and loses
comments, whether the supplier had finished, the outcome and any commit);
`accord_record` / `accord_snapshot` show the `published` records.

## Scheduler and executor (`accord-sched`)

**Claim** (each tick, on every commit notice and on wake; default tick 2 s):
queued jobs with `not_before ≤ now` whose objective is `active` or
`waiting_input`; at most one running/uncertain attempt per job and per
workspace (`task:<task>`, `review:<task>`, `integration:<obj>`,
`verify:<cand>`, `read:<assignment>`); under `max_concurrent_jobs` and
`max_concurrent_per_provider` (running and uncertain attempts, service-wide).
One manager may use a reserved slot above these limits. Additional managers
use ordinary capacity. All jobs remain within the objective's
budgets (`max_objective_attempts`, `max_objective_cost_usd`, 0 = unlimited —
exceeding fails the objective and cancels its queued jobs). Claiming creates
attempt `n = max(job.attempts, prior n) + 1` owned by this instance with a
lease (`lease_duration`), the assignment's session ID or a new UUID, sets the
job running, appends `job.started` and issues the attempt token (kept only in
executor memory). A heartbeat renews the lease every lease/3; a lost lease
cancels the executor and leaves the attempt to recovery.

The scheduler checks a fingerprint of the assigned profile and provider
before launch and reads skills at the recorded configuration commit. Changed
launch inputs fail the job so the user can restore the configuration or
reassign it. Manager jobs can finish outstanding phase digests after completion
within the configured turn limit. A completed objective accepts no new user
requests for manager work.

**Workspace per job kind**:

| job | directory | checkout | access |
|---|---|---|---|
| research, design, challenge, plan, plan_check | `read-<assignment>` | detached at base branch head | read-only; network per resolved agent |
| implement | `task-<task>`, branch `accord/<obj>/<task>` | first run: base branch head + merged approved dependency commits (or `Task.base_commit` for corrective tasks); later runs keep the worktree; base recorded in `task-<task>.base.json` | write |
| review | `review-<task>` | detached at the candidate commit, recreated each run, removed afterwards; diff stat vs task base | write (discarded) |
| integrate | `integration`, branch `accord/<obj>/integration` | from base branch head; the executor merges approved task commits in dependency order and leaves conflicts to the integrator | write |
| verify | `verify-<cand>` | detached at the candidate commit, recreated each run; verification env `setup` commands run first (failure → retry), env vars set | write |
| custom, custom_check | `read-<assignment>` | detached at base branch head | read-only; network when the kind says so |
| supply | `read-<assignment>` | detached at base branch head | read-only |

Read, review and verification checkouts are disposable. Verification setup
uses a restricted environment, the worker deadline and cancellation token.
Its raw output is discarded. Before releasing a new child, Accord durably
records its process group under `logs/<attempt>.pgid`. An uncertain attempt
holds its workspace until that group has stopped. If a surviving implementer
was observed, inspect the checkout before explicitly retrying the failed job.

**Executor** (one task per attempt): context (job subject must still be
actionable, else `Rejected`/gate) → workspace (errors → `Retry`) → prompt
(persona system prompt with must-nots, trust boundary and the reporting
contract; scoped task prompt; how the previous attempt ended, e.g. "you did
not submit a result") → launch with the MCP endpoint, session/resume, model,
effort, access, network, shell rules, `job_timeout`. If a resume produced no
output, one fresh session is tried. Afterwards the log is stored redacted
(capped at 8 MiB, head + tail) as an artifact. The provider buffers the rolling
tail until the invocation closes. An abrupt scheduler process kill may lose this
buffered tail. The local file stays redacted and capped. On retry, the cap
applies to the retained log plus the new invocation’s output.

**Commits** are observed via `WorkspaceInspector` (implemented by the
scheduler, registered with the engine): on `task.submit` /
`candidate.record` the service commits anything uncommitted in the task /
integration worktree (author "Accord implementer"/"Accord integrator",
`accord@localhost`) and reads HEAD, base and branch.

**Outcome is decided by the terminal report** (`Engine::attempt_terminal`),
not by exit code or chat:

| outcome | when | job |
|---|---|---|
| `Succeeded` | terminal report accepted | succeeded |
| `Retry` | exited or timed out without one | re-queued after `retry_backoff_base × 2^(n−1)` (≤ `retry_backoff_max`); failed when attempts are spent |
| `Rejected` | subject no longer actionable before launch | re-queued now; failed when attempts are spent |
| `Abandoned` | recovery found no terminal report | re-queued now (same session and worktree resume); does not count against `max_attempts_per_job`, but the 5th abandoned attempt since the last user retry fails the job (`attempt abandoned 5 times …`) |
| `Failed` | binary missing, provider config error, unknown provider | failed |

A failed job raises `job_failed` (retry/stop). On a cancelled or failed
objective a re-queue becomes a cancellation. Attempt cost and session are
added to the attempt and assignment; the token is revoked.

**Recovery** (startup and every tick): running attempts not executing here
become `uncertain` — at startup all of them; later those owned by this
instance or with expired leases. Each uncertain attempt is reconciled before
any retry. An accepted terminal report implies success. Unless a surviving implementer needs inspection, missing reports imply abandonment (the
`attempt.reconciled` event describes worktree effects; commits and
uncommitted work are kept, the retry resumes the same session in the same
worktree). Uncertain attempts cannot authenticate. On shutdown, provider runs
are cancelled and their attempts left running for the next start.

**Sleep**: a wall-clock gap between ticks > max(2 × tick, 30 s) extends this
instance's live leases by the gap and appends `service.resumed`.

## Permissions by persona and provider

| persona | workspace / access | network | allowed shell prefixes (beyond read-only inspection) |
|---|---|---|---|
| researcher | read-only checkout | web | — |
| architect, challenger, planner | read-only checkout | — | — |
| implementer | task worktree, write | — | build/test tools, `git status/diff/log/show`, `git add`, `git commit` |
| reviewer | disposable checkout, write | — | build/test tools, git read |
| integrator | integration worktree, write | — | build/test tools, git read, `git add/commit/merge` |
| tester | fresh verify checkout, write | — | build/test tools, git read |
| author, checker (custom document phase) | read-only checkout | kind `network` | — |

Build/test tools: `go build/test/vet/run`, `gofmt`, `make`, `npm test/run/ci`,
`npx`, `yarn`, `pnpm`, `cargo build/test/run/check`, `pytest`,
`python(3) -m pytest`, `swift build/test`, `xcodebuild`, `./gradlew`,
`gradle`, `mvn`, `bundle exec`, `rake`. Read-only inspection (Claude): `ls`,
`cat`, `head`, `tail`, `wc`, `grep`, `rg`, `pwd`, `tree`, `file`, `stat`,
`diff`, `git status/log/diff/show/ls-files/rev-parse/blame/grep/cat-file`.
Always denied: `git push`, `git remote add/set-url`, `gh pr create/merge`,
`gh release`, `gh repo`, `npm/yarn/pnpm/cargo publish`, `gem push`,
`twine upload`, `poetry publish`, `docker push`.

| provider | how restrictions are applied |
|---|---|
| Claude Code (`claude -p --output-format json`) | `--permission-mode dontAsk --permission-prompts none`; `--allowedTools` Read, Grep, Glob, TodoWrite, ToolSearch, `mcp__accord__*`, Edit/Write/NotebookEdit only with write access, `Bash(<prefix>:*)` per allowed prefix, WebFetch/WebSearch only with network; `--disallowedTools` the rest and the hard-deny list. `--mcp-config` (0600 temp file holding the token) + `--strict-mcp-config`; `--session-id` / `--resume`; system instructions and skills via a private 0600 [prompt file](https://code.claude.com/docs/en/cli-reference#system-prompt-flags) with `--append-system-prompt-file` and `--system-prompt-snapshot off` for fresh instructions on resume; `ENABLE_TOOL_SEARCH=false` |
| Codex (`codex exec --json`) | `-s read-only` or `-s workspace-write` with `approval_policy="never"`. The resolved plan controls `web_search` and the network flag for writable sandboxes. Accord sets `url`, `bearer_token_env_var` and `default_tools_approval_mode="approve"` under `mcp_servers.accord` and passes the token in `ACCORD_MCP_TOKEN`. The adapter puts the shell policy in the prompt and supplies no per-command allowlist or cost report. Accord stores the thread ID for `exec resume`. |
| script | any executable; invocation JSON (without env and token) on stdin; `ACCORD_PROVIDER`, `ACCORD_MCP_URL`, `ACCORD_MCP_TOKEN` in env; used by the test suites |

Each provider runs in its own process group. Timeout or cancellation sends
SIGTERM then SIGKILL. Accord keeps the attempt token out of argv and prompts
and redacts it from logs. No persona may push, publish or deploy.

### Worker environment

The [environment filter and its `build_env_scrubs` test](../crates/accord-provider/src/process.rs)
define what a worker inherits from the daemon. All adapters inherit the
specific system, XDG, proxy and certificate variables in `PASS_ENV` plus
`LC_*`. Only Claude inherits `ANTHROPIC_API_KEY` and the other names in
`CLAUDE_ENV`. Only Codex inherits `OPENAI_API_KEY` and the other names in
`CODEX_ENV`. Scripts inherit neither set. A matching prefix alone does
not pass a key such as `CODEX_REMOTE_ENDPOINT`.

Explicit provider `env` and then invocation `env` can add or override names
outside these lists. Codex and script adapters set their Accord connection
variables last. When a proxy is configured, Accord adds loopback addresses to
the proxy exclusions.

## Configuration

`config.json` in the data directory, merged over the defaults (`accord config
show` prints the result; `accord config validate` checks it). Unknown fields
are rejected. Map entries (`providers`, `profiles`,
`verification_envs`) replace the default entry with the same key; a single
default entry cannot be deleted (`null` clears a whole map). `limits` and
`retention` fields override individually. Validation: ≥ 1 provider; profiles
name existing providers; (a legacy `roles` key is ignored: plans assign agents);
limits positive; a `default` verification environment.

| key | default |
|---|---|
| `limits.max_design_rounds` / `max_plan_rounds` / `max_review_cycles` / `max_correction_rounds` | 4 / 3 / 4 / 3 |
| `limits.max_attempts_per_job` | 3 |
| `limits.max_concurrent_jobs` / `max_concurrent_per_provider` | 3 / 2 |
| `limits.max_objective_attempts` / `max_objective_cost_usd` | 120 / 0 (unlimited) |
| `limits.job_timeout` / `lease_duration` | 45m / 2m |
| `limits.retry_backoff_base` / `retry_backoff_max` | 15s / 5m |
| `retention.artifact_days` / `keep_backups` | 0 (keep) / 7 |
| `verification_envs.default` | `{description, setup[], env{}}` |
| `allow_same_provider` | false |

Artifact retention: with `artifact_days` > 0, `accordd` (with or without the
scheduler) prunes at start and then daily: blobs whose file is older than
`artifact_days` and that are not *referenced* are deleted and unindexed.
Referenced = the sha256 appears (as any 64-hex token) in a record's current
data, in any revision's data, or as an attempt's log, so evidence
artifacts and worker logs of existing attempts are kept; re-storing a blob
refreshes its age. The scan and deletion run in one write transaction.

Per-objective overrides (`objective.create` / `objective.update`):
non-zero `limits` (a plan's own round limits win), `verification_env` (name). `limits.max_concurrent_jobs`
and `limits.max_concurrent_per_provider` are service-wide: only
`config.json` sets them, and an override that sets either is rejected. Durations use Go syntax
(`2s`, `45m`). `accordd` flags: `--home`, `--bind`, `--allow-host`,
`--allow-origin`, `--no-scheduler`, `--tick`, `-v`; log filter `ACCORD_LOG`.
