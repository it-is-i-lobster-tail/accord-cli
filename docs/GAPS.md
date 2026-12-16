# Known gaps

The automated suites use scripted workers in disposable repositories.
Live providers and desktop apps need separate checks. See
[READINESS.md](READINESS.md) for the release procedure.

## Platform

| item | status |
|---|---|
| macOS | The Rust workspace builds on macOS with Rust 1.97.0. Bundled SQLite requires a C toolchain. A clean-machine deployment still needs validation. |
| Linux and WSL | The full Rust suite ran in Debian 12 ARM64. Direct and APT package checks ran in Ubuntu and Debian containers on ARM64 and emulated x86-64. Real user systemd activation, native host lifecycle and Windows 11 WSL 2 remain unqualified. |
| launchd | A temporary macOS 27 LaunchAgent survived missing and non-executable replacement paths. A forced bootstrap failure restored the prior plist and restarted the service. Reinstall and removal preserved its data. Verify login startup and sleep on both target versions. |
| Sleep/wake | Wall-clock-gap heuristic (gap > max(2 × tick, 30 s) extends leases), tested with a fake clock only; never on a sleeping Mac. |
| Toolchain | Built with Rust 1.97.0; no `rust-version` is declared and older toolchains are untested. |

## Apps

| route | status |
|---|---|
| [Repository viewers](ARCHITECTURE.md#bearer-permissions) | The [MCP tests](../crates/accord-mcp/tests/tools.rs) cover two trusted checkouts. The viewer reads the granted checkout's objectives and referenced evidence. It cannot read the other checkout, query global status or acknowledge events. An app with filesystem access to the owner's home can still obtain the owner token. |
| Claude Desktop / Claude Code via `accord mcp` (stdio) | Claude Code 2.1.335 connected to the release bridge in a fresh process before and after a daemon restart. Claude Desktop and reconnection from an open session remain untested. |
| Codex and Hermes via stdio | Codex 0.165.0 recovered a manager ticket and event cursor in one app-server thread using a scripted worker. Hermes discovered tools in fresh processes before and after restart. Exercise an open Hermes session and qualify actual conversation delivery on both clients. |
| Hosts that take a URL (loopback Streamable HTTP + bearer) | Scripted clients exercised the daemon. Claude Code passed the HTTP handshake test with a fake backend. Interactive app workflows remain untested. |
| Remote sessions | Remote control belongs to the user's Claude, Codex or Hermes harness. Keep the Accord bridge local. Reconnection, private delivery of manager responses and proactive notifications need separate qualification for each harness. Direct remote access is deferred. |
| `accord-manager` skill | The instructions passed structural validation and a simulated two-conversation review. Codex app-server discovered both skills in a temporary profile. Confirm use in each harness, retention of ticket ownership across a failed delivery and notification of the originating conversation. |
| MCP protocol versions | rmcp 3.13, stateless mode. Tests negotiate via `initialize`; the 2026-07-28 protocol path (`server/discover`) is not exercised. |

## Plans and configuration

| item | status |
|---|---|
| Configuration tools in real apps | **Never used by a real app or model.** The tools, their descriptions and the `build_plan` prompt are exercised only by a hand-written MCP client (`crates/accord-mcp/tests/config_tools.rs`, systest catalogue checks). Whether a model writes a valid plan from the descriptions alone is untested. |
| `accord-plan-author` skill | **Never loaded in the Claude app or Claude Code.** `accord skill install` writes the file and `accord skill export` writes a stored zip that passes `unzip -t`; whether the Claude app accepts that zip, and whether the skill triggers, is unverified. |
| Cross-process locking | Two independent processes saving different projects into one configuration repository preserved both entries and their commits on macOS and Debian ARM64. Hand edits racing a save are committed by whichever operation syncs next. |
| Comments | Saving a plan, selector or the skills keeps the YAML as written. Per-project saves (`accord_save_project`, `accord project set`, the per-project form) rewrite `projects.yaml` from its parsed form, dropping comments in that file. |
| Web editor | Playwright exercised Chromium and installed macOS Chrome with the development server and real daemon. The editor manages configuration only. A stub opener received the temporary link without the owner token. Check the actual system opener, Firefox and Safari on target machines. |
| Custom phase kinds | Exercised with fake workers only (engine, scheduler, e2e and both browser tests). **No real model has written or checked a custom document or changes phase.** Output `data` is free-form JSON unless the phase declares `outputs`. The web editor keeps the YAML order of `kinds` by scanning block-style YAML in the browser (the server returns `agent_order` only for agents), so flow-style `kinds: {…}` may be reordered alphabetically by a form edit. The editor has no field for `check.handoff` (YAML only). |
| Typed data and interface requests | Exercised with fake workers only (engine, scheduler, MCP, e2e and black-box systest over HTTP, stdio and the CLI, including every answer option and idempotent retries). **No real model has filled declared outputs, asked for an interface or answered a supply job.** File and commit checks are skipped when the inspector cannot tell (no worktree yet). Neither the web editor nor the CLI has a dedicated view of interface questions (the board JSON carries the diff); the CLI answers with `--value <json>` or `--text`. Whether saving would lose plan-file comments is stated in the `add_and_save` option's consequences before the user picks. |
| Tickets, consultations and the manager | Fake workers cover inbox ordering and merging, every answer kind, retries, `max_turns` and an unavailable manager. **No real model has run a full objective, parked, consulted, ruled on a dispute or acted as the manager.** Whether a model understands an inbox item from the tool descriptions alone is untested. A [late answer](PLANS.md#late-answers) on a `nothing` ticket neither reruns the job nor detects contradictions. The user or a manager with `guide` must flag conflicts explicitly. The manager reads a board digest and can fetch details with tools. The web editor shows no tickets, consultations or manager activity. |
| Artifact scoping | Worker access uses objective uploads, typed evidence, build log references and attempt logs. Arbitrary text containing a digest confers no access. Deduplication remains global to one owner's store. |
| Idempotent retries after a revision moved | A retried worker report whose subject's revision has since moved is replayed by searching up to four earlier revisions per pinned change (at most 256 combinations); a retry pinned further back gets a `conflict` instead of its stored result. |
| Project form | Covers `name`, `repo`, `plan`, `notes` and selector overrides; `projects.yaml` has no per-project difficulty or skip fields, so neither does the form. |

## Workers

| item | status |
|---|---|
| [Worker environment](ARCHITECTURE.md#worker-environment) | The environment test checks that only Claude inherits `ANTHROPIC_API_KEY`. Explicit environment settings can still supply a credential to any adapter. This filter cannot prevent a worker from reading credentials available through its filesystem permissions. |
| Claude Code | A real `claude` CLI connected to the server and listed the tools (opt-in `ACCORD_TEST_CLAUDE_CLI=1`, no model call). One live run (`ACCORD_LIVE_CLAUDE=1`) had a real Claude Code worker (Haiku) complete a research job as an MCP client via `accord_checkin` + `accord_submit_brief` (~$0.014). **Every other role, and a full objective with real models, is untested.** |
| Claude Code confinement | Allowed `Read`/`Edit`/`Write` rules are not path-scoped and there is no OS sandbox; keeping a Claude worker inside its worktree relies on Claude Code's own working-directory handling. Unverified. |
| Codex | The local CLI can connect to the bridge. Worker configuration and resume flags have scripted coverage. Paid execution, access scope and managed policy still need live qualification. |
| Codex restrictions | No per-command shell allowlist: sandbox mode (read-only / workspace-write), network off, and the shell policy in the prompt. Claude gets explicit allow/deny rules. |
| Codex config isolation | For new and resumed workers, Accord passes `--ignore-user-config` and `--ignore-rules`, and passes `--disable` for each of `apps`, `plugins`, `hooks` and `skill_mcp_dependency_install`. The scripted adapter test checks these arguments. Whether a live worker excludes MCP servers from the user's `config.toml` and how managed policy affects its effective configuration still need live qualification. |
| Codex cost | Codex provides no cost. The board flags potentially incomplete totals with `cost_incomplete`. A dollar limit alone cannot bound this work. Set attempt limits too. |
| Proxies | Worker environments preserve configured proxy exclusions and add local addresses. Check actual client behavior on a managed network. |

## Behaviour

- **Artifact retention** (`retention.artifact_days` > 0) deletes only
  unreferenced blobs; worker logs stay referenced by their attempts, and
  attempts are never deleted, so it rarely frees much. Backups are pruned
  to `keep_backups`, but only when a backup is taken; there are no
  automatic backups.
- **Artifacts** use a single MCP message. The decoded upload limit is
  2 MiB. The transport also bounds the encoded envelope. No streaming.
- **`config.json`** can add or replace providers, profiles and
  verification environments but cannot delete a single default entry (`null`
  clears a whole map).
- **Reviewers** get write access to a disposable checkout so they can build
  and test; anything they change is discarded.
