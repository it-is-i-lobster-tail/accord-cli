# Known gaps

Everything here is unproven or missing in the Rust build, not merely untidy.
Everything else in [ARCHITECTURE.md](ARCHITECTURE.md) is exercised by
`cargo test --workspace` on Linux with fake script workers.

## Platform

| item | status |
|---|---|
| macOS | **Never compiled or run.** All builds and tests ran on Linux. The macOS-only code (the `launchctl` calls in `crates/accord/src/launchd.rs`) has never been compiled; the macOS data-dir path is unit-tested only as a string. rusqlite's `bundled` SQLite needs a C toolchain on the Mac (Xcode command-line tools). |
| launchd | `accord service install/uninstall/status` only have their plist rendering tested. |
| Sleep/wake | Wall-clock-gap heuristic (gap > max(2 × tick, 30 s) extends leases), tested with a fake clock only; never on a sleeping Mac. |
| Toolchain | Built with Rust 1.97.0; no `rust-version` is declared and older toolchains are untested. |

## Apps

| route | status |
|---|---|
| Claude Desktop / Claude Code via `accord mcp` (stdio) | Implemented; exercised by a hand-written MCP client over stdio. **Not run inside the real apps.** |
| Hosts that take a URL (loopback Streamable HTTP + bearer) | Implemented; exercised by a hand-written MCP client over HTTP. Not run inside an app. |
| ChatGPT desktop, Claude / ChatGPT mobile | **Gap.** Need a public HTTPS URL, i.e. a tunnel the user runs in front of `accordd` plus `--allow-host` / `--allow-origin`. Unverified. ChatGPT connectors may not accept a static bearer token (OAuth or no auth only), in which case this route does not work. |
| MCP protocol versions | rmcp 3.13, stateless mode. Tests negotiate via `initialize`; the 2026-07-28 protocol path (`server/discover`) is not exercised. |

## Workers

| item | status |
|---|---|
| Claude Code | A real `claude` CLI connected to the server and listed the tools (opt-in `ACCORD_TEST_CLAUDE_CLI=1`, no model call). One live run (`ACCORD_LIVE_CLAUDE=1`) had a real Claude Code worker (Haiku) complete a research job as an MCP client via `accord_checkin` + `accord_submit_brief` (~$0.014). **Every other role, and a full objective with real models, is untested.** |
| Claude Code confinement | Allowed `Read`/`Edit`/`Write` rules are not path-scoped and there is no OS sandbox; keeping a Claude worker inside its worktree relies on Claude Code's own working-directory handling. Unverified. |
| Codex | **Never run.** The MCP config keys were checked against the installed CLI's help and `codex mcp get`. UNVERIFIED (see `crates/accord-provider/src/codex.rs`): that `default_tools_approval_mode="approve"` auto-approves Accord tool calls under `approval_policy="never"`; whether `codex exec resume` honours `-s`/`-C` given before `resume`; the JSONL event layout; `web_search="live"`; accepted `model_reasoning_effort` values. |
| Codex restrictions | No per-command shell allowlist: sandbox mode (read-only / workspace-write), network off, and the shell policy in the prompt. Claude gets explicit allow/deny rules. |
| Codex config isolation | `--ignore-user-config` is not used, so the user's own `config.toml` (including other MCP servers) is loaded into Codex workers. |
| Codex cost | Codex reports no cost; its attempts record $0, so `max_objective_cost_usd` does not account for Codex work. |
| Proxies | Workers inherit `HTTPS_PROXY`/`NO_PROXY` from the service but Accord does not add loopback to `NO_PROXY`; in a proxied environment a worker may need `NO_PROXY=127.0.0.1,localhost` to reach the service. |

## Behaviour

- **Completion is not deferred.** Partial results of a running attempt are
  held back until its terminal report, but readiness is not: if readiness
  already holds (e.g. a tester's partial pass evidence covers every required
  criterion), the objective is marked `completed` and queued jobs are
  cancelled while that tester attempt is still running. Its later reports are
  still accepted, and `completed` is not a final state: a report that breaks
  readiness moves the objective back to active.
- **Artifact retention is not applied.** `retention.artifact_days`
  (default 0 = keep forever) is validated, but setting it does nothing:
  nothing calls the store's prune (`Store::prune_artifacts`);
  artifacts are kept forever. (Worker logs stay referenced by their attempts,
  so it would rarely delete anything anyway.) Backups are pruned to
  `keep_backups`, but only when a backup is taken; there are no automatic
  backups.
- **Artifacts** travel base64 inside one MCP message; no streaming and no
  explicit size cap in Accord.
- **`config.json`** can add or replace providers, profiles, roles and
  verification environments but cannot delete a single default entry (`null`
  clears a whole map).
- **Reviewers** get write access to a disposable checkout so they can build
  and test; anything they change is discarded.
- **Abandoned attempts** (found by recovery) are re-queued regardless of
  `max_attempts_per_job`; only `max_objective_attempts` bounds repeated
  abandonment.
- **Test flakiness**: under a full `cargo test --workspace` run,
  `accord-systest --test app` `bridge_starts_before_the_daemon_and_survives_its_restarts`
  failed once (`unauthorized` instead of `unavailable` after the daemon
  stopped) and passed when re-run alone — most likely another test's daemon
  reusing the port the bridge still pointed at.
