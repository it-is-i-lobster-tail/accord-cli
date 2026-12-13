# Accord

A shared engineering workspace and coordinator for Claude and Codex.

Accord turns an objective into researched decisions, an agreed design, bounded
implementation tasks and a working prototype with recorded verification. You
direct the work from the Claude or ChatGPT app; the installed CLIs (Claude Code
in programmatic mode, Codex in non-interactive mode) run as background workers.

Scope: one user, one Mac, existing Git repositories. No team features, custom
GUI, distributed execution, public service, or automatic publish/deploy.

- `accordd` — the persistent service (coordinator, scheduler, SQLite workspace)
- `accord` — the small client; `accord mcp` exposes the same tool contract over MCP

The design contract lives in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md);
what is not yet proven is in [docs/GAPS.md](docs/GAPS.md).

## Build

```sh
go build -o bin/ ./cmd/...
go test ./...
```

Requires Go 1.26+ and `git`. SQLite is compiled in (pure Go, no cgo).

## Run

```sh
accord service install        # macOS: user launchd agent, starts at login
# or, anywhere:
accordd                       # foreground
```

Data lives in `~/Library/Application Support/Accord/` (override with
`ACCORD_HOME`): `accord.sqlite3`, `artifacts/`, `config.json`, `worktrees/`,
`logs/`, `backups/`.

## Connect an app

Claude Desktop / Claude Code (local stdio connector):

```json
{ "mcpServers": { "accord": { "command": "/path/to/accord", "args": ["mcp"] } } }
```

Apps that need a URL (loopback Streamable HTTP, bearer token):

```sh
ACCORD_MCP_TOKEN=... accord mcp --http 127.0.0.1:7337
```

ChatGPT and the mobile apps need a public HTTPS URL, so a tunnel you control
must sit in front of that port (`--allow-host`, `--allow-origin`). See
docs/GAPS.md — this route is not verified.

## Use

From an app, ask it to start an objective; the tools are `accord_start_objective`,
`accord_board`, `accord_questions`, `accord_answer_question`, `accord_decide`,
`accord_accept_exception`, `accord_events`/`accord_ack` and friends. The same
operations from a terminal:

```sh
accord objective create --title "Add CSV export" --description "..." \
  --repo ~/src/myapp --criterion "exports all rows" --criterion "optional: streams large files"
accord board <objective> overview      # also: design decisions work findings acceptance
accord questions
accord answer <question-id> --option continue
accord exception accept --objective <id> --criterion <id> --rationale "..."
accord backup ~/accord-backup
```

## How work flows

Researcher (sourced brief) → Architect + Challenger on different providers,
both approving the same exact design baseline → Planner (tasks with criteria,
dependencies, tests; architect checks) → Implementer in an isolated task
worktree + Reviewer from the other provider → Integrator (runnable candidate)
→ System tester in a fresh session. Findings return to the earliest affected
stage: code → corrective task, interface → design, assumption → research,
product ambiguity → you.

An objective is **ready** only with an approved current design, reviewed
implementation, a runnable integrated candidate, current passing evidence for
every required criterion and no blocking findings. Approvals bind to exact
revisions and commits; agreement never overrides a failing check; only you can
change criteria or accept named exceptions.

Accord never pushes, publishes or deploys. Work stays on local `accord/...`
branches and worktrees under the data directory; your checkout is not touched.

## Configure

`config.json` in the data directory, merged over the defaults (`accord config show`):
models by role (`roles`, `profiles`, selection `fixed|manual|random|weighted`),
effort and concurrency limits (`limits`), artifact retention (`retention`) and
verification environments (`verification_envs`). A provider of kind `script`
runs any executable as a worker (invocation JSON on stdin), which is how the
end-to-end tests drive the system deterministically.
