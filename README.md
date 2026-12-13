# Accord

A local coordinator that has AI coding agents (Claude Code, Codex) take an
objective in one of your Git repositories through research, an independently
challenged design, a plan, implementation with cross-provider review,
integration and verification against your acceptance criteria. You direct it
from an MCP app (Claude Desktop, Claude Code) or the `accord` CLI.

Scope: one user, one Mac, existing Git repositories. No team features, GUI,
distributed execution, public service, or automatic push/publish/deploy.

- `accordd` — the service: MCP over loopback HTTP, scheduler, SQLite workspace.
- `accord` — the terminal client (an MCP client of `accordd`) and the stdio
  bridge `accord mcp`.

Design and behaviour: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). What is
unproven: [docs/GAPS.md](docs/GAPS.md).

## Build

```sh
cargo build --release        # target/release/accordd, target/release/accord
```

Rust edition 2024; built and tested with Rust 1.97.0 (no minimum version is
declared; older toolchains are untested). Needs `git` at run time and a C
compiler at build time (SQLite is compiled in via rusqlite's `bundled`
feature). Workers need the `claude` and/or `codex` CLIs installed and logged in.

## Run

```sh
accordd                      # foreground; data in $ACCORD_HOME or the platform default
accord service install       # macOS: user LaunchAgent (com.accord.accordd), starts at login
accord status
```

`accordd` listens on `127.0.0.1:7337` (or a free port if taken) and writes the
actual URL to `<data>/endpoint.json`; the user bearer token is
`<data>/user.token` (0600). Data directory: `~/Library/Application
Support/Accord` on macOS, `~/.local/share/accord` elsewhere, or `$ACCORD_HOME`.

## Connect an app

`accord connect` prints the configuration for this machine:

- **Claude Desktop / Claude Code (stdio, preferred)** — runs `accord mcp`, a
  stdio bridge that finds `accordd` via `endpoint.json`, works before the
  service starts and follows it across restarts:

  ```json
  { "mcpServers": { "accord": { "command": "/path/to/accord", "args": ["mcp"] } } }
  ```

  or `claude mcp add accord --scope user -- /path/to/accord mcp`.
- **Hosts that take a URL** — `http://127.0.0.1:<port>/mcp` with header
  `Authorization: Bearer <contents of user.token>` (`--show-token` includes
  it). The URL changes if `accordd` had to pick another port.
- **ChatGPT, mobile apps** — need a public HTTPS URL: run a tunnel you control
  in front of the port and start `accordd --allow-host <tunnel host>
  --allow-origin <app origin>`. Unverified; see docs/GAPS.md.

## Use

Ask the app to start an objective, then follow it on the board and answer the
agents' questions. Main tools and the same operations in the terminal:

| tool | CLI |
|---|---|
| `accord_start_objective` | `accord objective create --title T --description D --repo ~/src/app --criterion "exports all rows" --criterion "optional: streams large files"` |
| `accord_list_objectives`, `accord_board` | `accord objective list`, `accord board <obj> [overview\|design\|decisions\|work\|findings\|acceptance]` |
| `accord_questions`, `accord_answer_question` | `accord questions`, `accord answer <q> --option continue [--text ...]` |
| `accord_decide` | `accord decide <id> --rev N --verdict approve\|challenge --rationale ...` |
| `accord_accept_exception` | `accord exception accept --objective <obj> --criterion <crit> --rationale ...` |
| `accord_report_finding` | `accord finding open --objective <obj> --title ... --route code` |
| `accord_control` | `accord objective pause\|resume\|cancel <obj>`, `accord retry --objective <obj> <job>` |
| `accord_activity`, `accord_events` | `accord activity <obj>`, `accord events --consumer me --wait 30` |
| `accord_backup` | `accord backup [dir]` |

Output is JSON (`--pretty` for tables). Mutating commands take `--request-id`
(generated and printed when absent); reuse it only to retry the identical call.

## How work flows

Researcher (brief with sources) → architect proposes a design baseline →
challenger on another provider approves or challenges it → planner splits it
into tasks covering every required criterion → architect checks the plan →
each task: implementer in its own worktree, reviewer on the other provider →
integrator builds one candidate → tester in a fresh session records evidence
per criterion. Findings go back to the earliest affected stage: code →
corrective task, interface → design, assumption → research, product → you.

Workers are MCP clients of `accordd` with a per-attempt token; only their tool
calls count, and each job ends with exactly one accepted terminal call.
An objective is **ready** only with a current approved design and plan, every
task approved at its exact commit, a current built candidate, current passing
evidence for every required criterion, no blocking finding and no open
question. Agreement never overrides a failing check; only you change criteria
or accept named exceptions. Work stays on local `accord/...` branches and
worktrees under the data directory; your checkout is not modified and nothing
is pushed.

## Configure

`config.json` in the data directory, merged over the defaults (`accord config
show`, `accord config validate`): `providers` (`claude`, `codex`, `script`),
`profiles` (provider + model + effort), `roles` per persona (selection
`fixed|random|weighted|manual`), `limits` (rounds, attempts, concurrency,
budgets, timeouts, backoff), `retention`, `verification_envs`,
`allow_same_provider`. Objectives can override roles, limits and the
verification environment. A `script` provider runs any executable as a worker;
the test suites use it.

## Test

```sh
cargo test --workspace
```

Unit, engine, scheduler and black-box suites (real `accordd`/`accord`
processes, fake script workers). Opt-in, against real CLIs:

- `ACCORD_TEST_CLAUDE_CLI=1 cargo test -p accord-mcp --test claude_cli` —
  Claude Code connects and lists tools; no model call.
- `ACCORD_LIVE_CLAUDE=1 cargo test -p accord-systest --test live_claude -- --nocapture`
  — one real Claude Code (Haiku) research job. **Spends real model usage.**
