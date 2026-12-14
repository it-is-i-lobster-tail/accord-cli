# Known gaps

Everything here is unproven or missing in the Rust build, not merely untidy.
Everything else in [ARCHITECTURE.md](ARCHITECTURE.md) is exercised by
`cargo test --workspace` on Linux with fake script workers (in-process
engine tests, plus black-box suites `accord-e2e` and `accord-systest` that
drive real `accordd`/`accord` processes over HTTP, stdio and the CLI).
"Exercised" means behaviour with fake workers, not that a model can use it.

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

## Plans and configuration

| item | status |
|---|---|
| Configuration tools in real apps | **Never used by a real app or model.** The tools, their descriptions and the `build_plan` prompt are exercised only by a hand-written MCP client (`crates/accord-mcp/tests/config_tools.rs`, systest catalogue checks). Whether a model writes a valid plan from the descriptions alone is untested. |
| `accord-plan-author` skill | **Never loaded in the Claude app or Claude Code.** `accord skill install` writes the file and `accord skill export` writes a stored zip that passes `unzip -t`; whether the Claude app accepts that zip, and whether the skill triggers, is unverified. |
| Cross-process locking | `ConfigRepo` serialises with a process mutex plus a file lock in `.git`; two processes on one repository (e.g. `accordd` and a test opening the same home) are untested. Hand edits racing a save are committed by whichever operation syncs next. |
| Comments | Saving a plan, selector or the skills keeps the YAML as written. Per-project saves (`accord_save_project`, `accord project set`, the per-project form) rewrite `projects.yaml` from its parsed form, dropping comments in that file. |
| Web editor | Tested only in headless Chromium (Playwright) against `accord-ui-dev` and against a real `accordd`; not in Safari or Firefox, and never on a Mac. It edits configuration only: no tickets, consultations or manager activity. `accord ui --open` (`open` / `xdg-open`) is not tested. |
| Custom phase kinds | Exercised with fake workers only (engine, scheduler, e2e and both browser tests). **No real model has written or checked a custom document or changes phase.** Output `data` is free-form JSON unless the phase declares `outputs`. The web editor keeps the YAML order of `kinds` by scanning block-style YAML in the browser (the server returns `agent_order` only for agents), so flow-style `kinds: {…}` may be reordered alphabetically by a form edit. The editor has no field for `check.handoff` (YAML only). |
| Typed data and interface requests | Exercised with fake workers only (engine, scheduler, MCP, e2e and black-box systest over HTTP, stdio and the CLI, including every answer option and idempotent retries). **No real model has filled declared outputs, asked for an interface or answered a supply job.** File and commit checks are skipped when the inspector cannot tell (no worktree yet). Neither the web editor nor the CLI has a dedicated view of interface questions (the board JSON carries the diff); the CLI answers with `--value <json>` or `--text`. Whether saving would lose plan-file comments is stated in the `add_and_save` option's consequences before the user picks. |
| Tickets, consultations and the manager | Exercised with fake workers only (engine, scheduler, MCP, e2e and black-box systest: inbox ordering and merging, every answer kind, retries, `max_turns`, a manager that cannot run). **No real model has run a full objective, parked, consulted, ruled on a dispute or acted as the manager.** Whether a model understands an inbox item from the tool descriptions alone is untested. A contradiction between a late answer and already submitted work is not detected automatically: the user or the manager (`guide` with `finding`) has to raise it. The manager's prompt carries a digest of the board, not the whole record; it reads the rest with its tools. The web editor shows no tickets, consultations or manager activity (the board JSON carries them). |
| Artifact scoping | An agent reads only artifacts its objective's records, revisions or attempt logs refer to; the check is a text search of those rows, so an artifact an agent stored but has not attached yet is not readable by it. Artifacts themselves are global (content-addressed); the user reads any. |
| Idempotent retries after a revision moved | A retried worker report whose subject's revision has since moved is replayed by searching up to four earlier revisions per pinned change (at most 256 combinations); a retry pinned further back gets a `conflict` instead of its stored result. |
| Project form | Covers `name`, `repo`, `plan`, `notes` and selector overrides; `projects.yaml` has no per-project difficulty or skip fields, so neither does the form. |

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

- **Artifact retention** (`retention.artifact_days` > 0) deletes only
  unreferenced blobs; worker logs stay referenced by their attempts, and
  attempts are never deleted, so it rarely frees much. Backups are pruned
  to `keep_backups`, but only when a backup is taken; there are no
  automatic backups.
- **Artifacts** travel base64 inside one MCP message; no streaming and no
  explicit size cap in Accord.
- **`config.json`** can add or replace providers, profiles and
  verification environments but cannot delete a single default entry (`null`
  clears a whole map).
- **Reviewers** get write access to a disposable checkout so they can build
  and test; anything they change is discarded.
