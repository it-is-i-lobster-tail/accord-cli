# Accord architecture

Implements "Accord: High-Level Design v1.0". This file is the binding contract
between packages. Types live in `internal/model` and `internal/api`; the
schema in `internal/store/schema.sql`. If code and this file disagree, fix one
of them in the same change.

## Processes

- `accordd` — the one persistent service. Owns the SQLite DB and artifact
  store, runs the coordinator and scheduler, listens on a Unix socket
  (`<data>/accord.sock`, mode 0600) and holds an exclusive lock on
  `<data>/accord.lock` (a second instance refuses to start). On macOS it is
  supervised by a user launchd agent (`accord service install`).
- `accord` — the small internal client. Subcommands map 1:1 to `api.Service`.
  `accord mcp` is the MCP wrapper (stdio, and loopback HTTP for apps that need
  a URL) exposing the same tool contract.
- Worker CLIs (`claude -p`, `codex exec`) are child processes of `accordd`.

Data dir: `~/Library/Application Support/Accord/` on macOS,
`$XDG_DATA_HOME/accord` (or `~/.local/share/accord`) elsewhere, overridable by
`ACCORD_HOME`. Contains `accord.sqlite3` (WAL), `artifacts/`, `config.json`,
`accord.sock`, `accord.lock`, `worktrees/`, `logs/`, `backups/`.

## Packages (dependency order; no cycles)

| package | owns |
|---|---|
| `internal/model` | types only |
| `internal/api` | `Service` interface, ops, permission matrix, errors, `WorkerOutput` |
| `internal/store` | SQLite: records, revisions, events, receipts, cursors, assignments, jobs, attempts; `artifact` store; backup |
| `internal/board` | pure functions over a snapshot: approval currency, acceptance, readiness, the six views |
| `internal/coord` | implements `api.Service`: check-in protocol, permissions, phase gates, role assignment, workflow `advance`, finding routing |
| `internal/provider` | provider adapters: `claude`, `codex`, `script` |
| `internal/worktree` | git worktrees per task / integration / verification |
| `internal/sched` | scheduler (claims, attempts, leases, budgets, recovery) and executor (prompt, launch, translate result into a report) |
| `internal/rpc` | Unix-socket JSON transport: server over `api.Service`, client implementing `api.Service` |
| `internal/mcp` | MCP server over an `api.Service` client |
| `internal/config` | data-dir resolution, config load/save/merge |
| `cmd/accordd`, `cmd/accord` | wiring |

## Invariants

1. **Single writer.** Only `coord` opens write transactions (`BEGIN IMMEDIATE`).
   The scheduler mutates jobs/attempts through store methods invoked via
   coordinator-owned transactions (`coord.Exec`), never around it.
2. **Revisions and events are immutable** (enforced by SQL triggers). Every
   record change writes exactly one revision row and at least one event, in
   the same transaction.
3. **One mutation path.** All board changes are `api.Service.Report`.
4. **Atomicity.** An accepted report's record changes, events, receipt, cursor
   ack, derived state changes and resulting jobs commit in one transaction, or
   none do.
5. **Reads never schedule.** `Snapshot`, `Events`, `View`, `GetRecord`,
   `Activity` open read-only transactions and never call `advance`.
6. **Only the coordinator schedules.** Jobs are inserted only by `advance`.
7. **Approvals bind to exact revisions.** Nothing is "approved" unless an
   approval's target rev (and commit) equals the current one.
8. **Agreement never overrides a failing check.** Readiness is computed from
   evidence; no approval, exception-free path or agent verdict can turn a
   failing required criterion into satisfied.

## Check-in protocol (`coord.Report`)

Inside one `BEGIN IMMEDIATE` transaction:

1. Authenticate: empty credential = user; otherwise assignment must exist, be
   active, and `sha256(token)` must equal `token_hash`. Tokens are
   HMAC-derived from a service secret and the assignment ID; only the
   executor holds them (it reports on the worker's behalf), workers never
   receive them. The actor's persona is the assignment's persona; its
   objective must equal `ObjectiveID`.
2. Idempotency: look up `receipts[request_id]`. If present and the content
   hash matches → return the stored receipt with `Replayed=true` (still apply
   the cursor ack, which is monotonic). If present with a different hash →
   `request_id_reuse`. The content hash is sha256 over canonical JSON of
   `{actor, objective_id, expected, changes, note}`.
3. Expected revisions: every `Expected[id]` and every `Change.ExpectedRev`
   must equal the current rev → else `conflict` with details; nothing applied.
   On pause/resume/cancel and `job.retry` `ExpectedRev` is advisory (ignored).
4. For each change: check `api.Permitted`, validate payload, enforce the gate
   rules below, apply (new revision + event). New record IDs are
   `<prefix>_<first 16 hex of sha256(request_id + "/" + change_index + "/" + sub_index)>`.
5. Derive: reopen approvals whose targets changed, supersede baselines/plans,
   recompute phase/status/readiness, then run `advance` (below) which may
   create coordinator-authored records, assignments and jobs.
6. Write `report.accepted` event, the receipt, the cursor ack; commit.

Cursors: `cursors.last_seq = max(last_seq, min(seq, newest_event_seq))`.
An agent may only use the consumer named by its assignment ID. A cursor's
objective scope is fixed at creation. `Events` filters by scope and returns
events with `seq > cursor` ascending, limited; it never writes.

## Gate rules (per op)

- `objective.create`: repo path must be an existing git repo; ≥1 criterion;
  creates objective (phase research, state active) + criteria.
- `criterion.*`: user only. Update/remove creates a new revision, which makes
  evidence for older revisions stale and supersedes the baseline (design
  reopens) because baselines pin criterion revisions.
- `brief.put`: researcher. A changed brief after a baseline exists supersedes
  the baseline only if it came from an assumption-routed finding.
- `section.put/remove`, `baseline.propose`: architect, only while phase is
  design (or design has been reopened). `baseline.propose` pins every current
  section and active criterion and auto-records the architect's approval of
  it. At least one section is required.
- `approval.submit` on a baseline: challenger (assignment's provider must
  differ from the architect's unless `allow_same_provider`), target must be
  the latest baseline at its current rev and state `proposed`. Approve →
  baseline `approved`; challenge → `challenged` (dissent kept).
- `plan.propose`: planner, requires a current approved baseline. Every active
  required criterion must be covered by ≥1 task; deps must be acyclic and
  refer to tasks in the plan. Creates task records (state `planned`) and a
  plan record. Any non-cancelled earlier task whose key+content match is
  carried over, not recreated; the other earlier tasks are cancelled.
- `approval.submit` on a plan: architect. Approve → plan `approved`, tasks
  `planned` → `pending`.
- `task.submit`: the task's implementer assignment; task must be
  `implementing`; commit must be non-empty and differ from the base commit
  (`Task.BaseCommit`: set by the coordinator for corrective tasks, else
  reported by the executor). → `in_review`.
- `task.block`: → `blocked`; coordinator raises a user question.
- `approval.submit` on a task: the task's reviewer assignment; target rev and
  `candidate_commit` must equal the task's current ones; task must be
  `in_review`. Approve → `approved`. Challenge → `implementing` with
  `review_cycles+1`; at `max_review_cycles` → `escalated` + user question.
- `candidate.record`: integrator; every non-cancelled task must be `approved`
  and listed with its approved commit. Previous candidates → `superseded`
  (only a newer `candidate.record` supersedes a candidate; a candidate that
  stops being current because of new work stays `built`).
- `evidence.record`: tester; criterion must be active; candidate is the one
  the verify job is for (its subject) and must be `built`. Evidence is
  immutable.
- `finding.open`: anyone. Routed by `advance`. A tester's finding names the
  verify job's candidate.
- After an attempt's terminal report is accepted, any other report of that
  attempt (not an exact replay) is refused with `gate`.
- `question.answer`, `exception.accept`, `finding.dismiss`,
  `finding.resolve`, `job.retry`, pause/resume/cancel: user only.
- No op lets an agent remove a criterion or lower `Check`.

## Workflow (`advance`), run at the end of every accepted report

`advance` is a deterministic function of the objective's records. It is
idempotent: jobs are inserted with unique `dedupe_key`s (`INSERT OR IGNORE`):
`research:<obj>:<round>`, `design:<obj>:<round>`, `challenge:<baseline>`,
`plan:<obj>:<round>:<baselineID>`, `plan_check:<plan>`,
`implement:<task>:<cycle>`, `review:<task>:<commit>`,
`integrate:<obj>:<hash of task@commit>:<n candidates>`,
`verify:<cand>:<hash of lacking criterion id@rev>`; implement/review keys
gain `:a<n>` once n answered questions name the task. A succeeded job that
is still wanted re-runs only if the user answered a question since its last
attempt (or its last report changed records and attempts remain); otherwise
a `no_progress` escalation.
It does nothing when the objective is paused, cancelled, failed or completed,
and creates no new jobs while an objective-wide question is open
(`waiting_input`).

An attempt may report several times; its partial results are not acted on
until it delivers its terminal report. While a queued or running job's
latest attempt has no accepted terminal report, the records its attempts
created are *deferred*: their blocking findings are not routed (step 7),
their evidence derives no automatic finding and resolves no finding, so the
candidate under verification is not made non-current. They are processed in
the `advance` of the terminal report, or once the job is no longer queued or
running. A retried attempt (no terminal report) keeps them deferred until the
retry's terminal report; the live verify job keeps its key and its queued
input lists only the criteria still lacking current evidence.

1. **Research** — no brief → job `research`.
2. **Design** — brief exists, no current approved baseline:
   - no baseline, or latest is `challenged`/`superseded` → job `design`
     round n+1 (input carries the challenge rationale and open
     interface findings). If n ≥ `max_design_rounds` → escalate.
   - latest is `proposed` → job `challenge` for that baseline rev.
3. **Planning** — approved baseline, no current approved plan:
   - no plan or latest `challenged`/`superseded` → job `plan` (bounded by
     `max_plan_rounds`); latest `proposed` → job `plan_check`.
4. **Implementation** — for each task `pending` whose deps are all
   `approved`: assign implementer (random between providers once per task by
   default) and reviewer (the other provider), set `implementing`, job
   `implement` (round = review_cycles). Task `in_review` → job `review`
   keyed by candidate commit. Task `implementing` after a challenge → job
   `implement` next round, same assignment and session.
5. **Integration** — all non-cancelled tasks `approved`, and no current
   candidate that includes exactly those commits → job `integrate`.
6. **Verification** — current candidate `built` with required criteria
   lacking current evidence → job `verify` with a NEW tester assignment
   (fresh session). `build_failed` → coordinator opens a blocking `code`
   finding. A failing required criterion (evidence no longer deferred) with
   no blocking finding on that candidate naming it, by anyone → coordinator
   opens one blocking `code` finding for it.
7. **Findings** (open → routed):
   - `code` → coordinator creates a corrective task (`pending`,
     `corrects_finding` set, criteria copied, no deps, `base_commit` = the
     commit of the finding's candidate, else of the newest built/build_failed
     candidate, else empty = base branch head) → flows through 4–6 again; its
     worktree starts from that commit, which already contains every other
     task, so integration merges it cleanly. Bounded by
     `max_correction_rounds` → escalate.
   - `interface` → baseline superseded; phase back to design.
   - `assumption` → brief invalidated; job `research` round n+1, then design.
   - `product` → coordinator asks the user a question (objective-wide).
   A routed blocking finding becomes `resolved` when its corrective task is
   approved AND a later candidate has passing current evidence for every
   criterion the finding names (or, for non-code routes, when the reopened
   stage has a newly approved artifact).
8. **Completion** — `board.Readiness`. Ready ⇒ state `completed`, phase
   `done`. An accepted exception covering every remaining gap ⇒
   `ready_with_accepted_exceptions`.

Escalation = coordinator-authored question with `escalation` set + state
`waiting_input`. Kinds: `design_rounds`, `plan_rounds`, `review_cycles`,
`correction_rounds`, `product_finding`, `manual_model`, `job_failed`,
`no_progress`, `task_blocked`. The user's answer (option keys `continue`,
`stop`, `retry`, or a persona-specific choice) resets the relevant bound,
retries or cancels.

Worker questions (no `escalation`): answering one asked by persona P re-runs
P's stage job with the answer while that stage's artifact is not approved —
a baseline or plan proposed in the same run is superseded (design/plan round
n+1, input carries the answers), a task the implementer submitted goes back
to `implementing`; a run that produced nothing has its job re-queued. Once
the artifact is approved (or has no approval step: brief, candidate,
evidence) the answer only flows downstream. Prompts of every persona carry
the answered questions that are objective-wide or name the job's task or
criteria (title, chosen option + consequences, free text); the tester gets
only objective-wide worker/`product_finding` answers. Process escalations
reach no prompt.

Role assignment: `coord` resolves config (service ⊕ objective overrides),
picks a profile per `RoleConfig.Selection`, enforces provider independence
(challenger ≠ architect, reviewer ≠ implementer) by filtering candidates, and
stores an `Assignment` whose token is HMAC-derived (only the hash is
stored; the executor obtains the token through `coord`'s in-process
`AssignmentToken` API and never passes it to the worker). Assignments
persist through retries. Random choices use a seed derived from the
objective and subject IDs so a replay makes the same choice.

## Acceptance (`board`)

Per active criterion, in priority order:

| status | when |
|---|---|
| `blocked` | a linked task is `blocked`/`escalated`, or an open question blocks it |
| `failed` | newest evidence for the current criterion rev on the newest non-superseded `built` candidate is `fail` (and no newer built candidate passes it) — also while corrective work makes that candidate non-current; Reason names the candidate and any corrective task in progress |
| `missing_work` | no linked task, or a linked task is not `approved`, or no current built candidate |
| `stale_evidence` | evidence exists but none is for the current criterion rev AND current candidate |
| `missing_evidence` | work is integrated but there is no evidence at all |
| `satisfied` | newest current evidence is `pass` |

Ready ⇔ current approved baseline ∧ current approved plan ∧ every
non-cancelled task approved at its current commit ∧ current `built`
candidate ∧ every required active criterion `satisfied` ∧ no open/routed
blocking finding ∧ no open question. Ready-with-exceptions ⇔ same, except
each unsatisfied required criterion and each blocking finding is named by an
`accepted` exception.

## Scheduler / executor

- Claim: `queued` jobs with `not_before <= now`, objective `active`, under
  `max_concurrent_jobs` and per-provider limits, and within objective budgets
  (`max_objective_attempts`, `max_objective_cost_usd`; exceeding → objective
  `failed` with reason). Claiming creates an `Attempt` with a pre-allocated
  `request_id` and a lease; a heartbeat renews the lease.
- Execute: prepare workspace (task worktree for implement, branched from
  `Task.BaseCommit` when set, else from the base branch head plus the
  dependencies' approved commits; disposable writable detached checkout of
  the candidate commit for review, diff stat against the task base;
  integration worktree for integrate; fresh worktree of the candidate commit
  for verify), build the prompt from the snapshot (scoped context), launch
  the provider with persona permissions and an explicit session ID where the
  CLI supports it (Codex assigns its own thread ID, which is recorded and
  resumed), store raw output as an artifact, parse
  `api.WorkerOutput`, translate to a report, submit with the attempt's
  `request_id` and the assignment credential.
- Outcomes: accepted → attempt/job `succeeded`. `conflict`/`gate` → job
  re-queued with fresh context (new attempt, new request ID). Provider
  error / invalid output → retry with backoff up to `max_attempts`, then job
  `failed` + coordinator question to the user.
- Recovery (startup and lease expiry): `running` attempts owned by another
  instance or with expired leases → `uncertain`. Reconcile each before any
  retry: if a receipt exists for its `request_id` → `succeeded`; else inspect
  external effects (worktree HEAD moved past base → commits are kept and the
  retry resumes the same session in the same worktree) → `abandoned`, job
  re-queued. Never assume a CLI ran exactly once.
- Sleep: if the scheduler tick observes a wall-clock gap > 2× tick, it emits
  `service.resumed` and extends live leases by the gap instead of expiring
  them.

## Permissions by persona

| persona | filesystem | shell | notes |
|---|---|---|---|
| researcher | read-only repo | read-only cmds, web | |
| architect, challenger, planner | read-only repo | read-only cmds | |
| implementer | write in task worktree only | build/test/git commit; no push | |
| reviewer | writable disposable checkout of candidate (discarded) | build/test | other provider than implementer |
| integrator | write in integration worktree | build/test/git merge; no push | |
| tester | write in fresh verify worktree | build/test/run | new session every time |

No persona may `git push`, publish or deploy. Credentials are never passed in
prompts or stored in reports; the executor redacts the assignment token from
captured output.

## Not in scope (design non-goals)

Team features, a custom GUI board, distributed execution, a public service,
automatic publish/deploy.
