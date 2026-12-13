# Accord in Rust — structure and deltas

Accord is being rebuilt in Rust. `docs/ARCHITECTURE.md` remains the
behavioural specification (records, check-in protocol, gate rules, workflow,
acceptance, recovery). The Go tree (`cmd/`, `internal/`, `test/`) is the
reference implementation to port from and is deleted when the Rust build
reaches parity. This file states what is different. Where the two documents
disagree, this one wins.

## The one architectural change: everything is an MCP client

There is no Unix socket and no private RPC. `accordd` is a single Rust service
built on the official `rmcp` SDK that serves MCP over Streamable HTTP on
loopback. Three kinds of client connect to it, all the same way:

- **Apps** (Claude, ChatGPT) — the user's identity, bearer token = user token.
- **Workers** (Claude Code, Codex) — launched by the scheduler with an MCP
  server entry pointing back at the service and an **attempt-scoped** bearer
  token. Workers check in, read context and submit results by calling tools.
  Their final chat message is not parsed and carries no authority.
- **`accord`** — the terminal client: an MCP client over the same endpoint,
  plus `accord mcp` (a stdio↔HTTP bridge for hosts that only speak stdio).

Consequences:

- **Tool surface is per identity.** `tools/list` and `tools/call` are filtered
  by the permission manager: a reviewer sees review tools, not `submit_task`.
- **Tokens.** User token: random, stored 0600 in `<data>/user.token`. Attempt
  token: random per attempt, only its hash stored, valid while the attempt is
  `running`; it resolves to (assignment, persona, objective, job, attempt).
- **Reports.** Still the single mutation path (`Engine::report`). A worker may
  submit several reports in one attempt (questions, findings, then its result).
  Each job kind has exactly one *terminal* op (brief.put, baseline.propose,
  approval.submit, plan.propose, task.submit / task.block, candidate.record,
  evidence batch + `verify.complete`). An attempt succeeds when its terminal
  report was accepted; a process that exits without one is retried with
  "you did not submit a result" feedback.
  - *Partial results wait.* While a job's latest attempt has not delivered
    its terminal report, `advance` does not act on what the job's attempts
    reported so far: their blocking findings are not routed, their evidence
    derives no coordinator finding and resolves nothing, so no corrective
    task is created and the candidate under verification stays current.
    Everything is processed in the `advance` of the terminal report, or as
    soon as the job stops being queued/running (succeeded, failed for good,
    cancelled). An attempt that ends without a terminal report and is
    retried (retry, rejected, abandoned) keeps its results deferred until the
    retry's terminal report, so they cannot make the retry impossible; the
    queued verify job keeps its key and its input lists only the criteria
    still lacking current evidence. Evidence is immutable and stays recorded.
    Questions are not deferred (they only hold new work).
  - *Tester changes bind to the job's candidate* (the verify job's subject,
    which must be `built`), not to whatever is current: evidence,
    `verify.complete` and the candidate of the tester's `finding.open`. The
    coordinator's "Required criterion X fails on candidate C" finding is
    derived only once the evidence is processed, and only if no blocking
    finding on C already names X, whoever opened it: one failure, one
    finding, one corrective task.
  - *One terminal result per attempt.* After an attempt's terminal report is
    accepted, any further report of that attempt that is not an exact replay
    of an earlier request is refused with `gate` ("this job is already
    complete; stop"), for every job kind (design's `section.put/remove`
    belong in the same report as `baseline.propose`; evidence before
    `verify.complete`).
- **Request IDs.** Tools take an optional `request_id`. When a worker omits
  it, the service derives one from (attempt, tool, canonical arguments), so an
  accidental duplicate call replays the receipt instead of applying twice.
- **Commits are observed, not claimed.** On `submit_task` and
  `record_candidate` the service itself commits the worktree and reads HEAD
  (via the `WorkspaceInspector` trait the scheduler implements). A commit
  supplied by the worker is ignored.
- **Approve + blocking finding** in one attempt is downgraded to a challenge
  by validation (agreement never overrides a failing check).

## Crates (Cargo workspace, `crates/*`)

| crate | contents | ports |
|---|---|---|
| `accord-core` | records, exec rows, events, config, ops + payloads, permission matrix, error codes, service request/response types, small traits (`Clock`, `WorkspaceInspector`) | `internal/model`, `internal/api`, `internal/config` |
| `accord-store` | SQLite (rusqlite, bundled): same schema, revisions/events immutable by trigger, artifacts, backup | `internal/store` |
| `accord-board` | pure judgments and the six views | `internal/board` |
| `accord-engine` | the service core, as modules: `workflow` (advance), `persona` (role assignment, assignments, attempt tokens), `validation` (payload + gate rules), `permission` (identity → allowed ops/tools), `events` (dispatcher: cursors, pages, post-commit subscribers), `report` (check-in protocol), `runtime` (attempt outcomes) | `internal/coord` |
| `accord-worktree` | git worktrees | `internal/worktree` |
| `accord-provider` | launching `claude -p` / `codex exec` / script workers with MCP config, sandbox and tool permissions | `internal/provider` |
| `accord-sched` | scheduler (claims, leases, budgets, recovery, sleep) and executor (workspace prep, prompt, launch, outcome) | `internal/sched` |
| `accord-mcp` | rmcp server: tools, auth, per-identity tool filtering, Streamable HTTP; shared client helper | `internal/mcp`, `internal/rpc` |
| `accordd` | binary: wiring, data-dir lock, signals | `cmd/accordd` |
| `accord` | binary: CLI over MCP, stdio bridge, launchd | `cmd/accord`, `internal/launchd` |

JSON field names, record kinds, states, op names, event types, error codes and
the SQL schema are identical to the Go implementation.

## Conventions

- Rust 2024 edition, stable toolchain. `cargo fmt`, `cargo clippy -- -D warnings`.
- Errors: `accord_core::Error { code, message, details }` across crate
  boundaries; `thiserror` inside crates. No `unwrap`/`expect` outside tests.
- Async: tokio. The store is synchronous (one writer connection behind a
  mutex, a small reader pool); async callers use `spawn_blocking`.
- Time through an injectable `Clock`; IDs deterministic as specified.
- No `unsafe`.
