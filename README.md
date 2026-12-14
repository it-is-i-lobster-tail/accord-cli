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

Every connected app gets the same user tools: objectives, the board,
questions, and the plan configuration tools (see [Plans](#plans)).

## Use

Ask the app to start an objective, then follow it on the board and answer the
agents' questions. Main tools and the same operations in the terminal:

| tool | CLI |
|---|---|
| `accord_start_objective` | `accord objective create --title T --description D --repo ~/src/app --criterion "exports all rows" --criterion "optional: streams large files"` |
| `accord_list_objectives`, `accord_board` | `accord objective list`, `accord board <obj> [overview\|design\|decisions\|work\|findings\|acceptance]` |
| `accord_questions`, `accord_answer_question` | `accord questions`, `accord answer <q> --option continue [--text ...] [--value <json>]` |
| `accord_ask_manager` | `accord ask <obj> "how far along are we?"` |
| `accord_decide` | `accord decide <id> --rev N --verdict approve\|challenge --rationale ...` |
| `accord_accept_exception` | `accord exception accept --objective <obj> --criterion <crit> --rationale ...` |
| `accord_report_finding` | `accord finding open --objective <obj> --title ... --route code [--phase <id>]` |
| `accord_dismiss_finding`, `accord_resolve_finding` | `accord finding dismiss <id> --reason ...`, `accord finding resolve <id> [--reason ...]` |
| `accord_update_criterion`, `accord_remove_criterion` | `accord criterion update <id> [--text ...] [--required false]`, `accord criterion remove <id> [--reason ...]` |
| `accord_control` | `accord objective pause\|resume\|cancel <obj>`, `accord retry --objective <obj> <job>` |
| `accord_activity`, `accord_events` | `accord activity <obj>`, `accord events --consumer me --wait 30` |
| `accord_backup` | `accord backup [dir]` |

Output is JSON (`--pretty` for tables). Mutating commands take `--request-id`
(generated and printed when absent); reuse it only to retry the identical call.

## Plans

A plan says which phases an objective runs, which agents do and check each
one, how many review rounds they get and when you are asked. Accord ships
`full`, `standard` and `quick`; your own plans, `selector.yaml` (which plan
and difficulty a new objective gets) and `projects.yaml` (per-repository
defaults) live in a Git repository at `<data>/config`. Every save is a
commit; edits you make there by hand are committed on the next read. Format
and rules: [docs/PLANS.md](docs/PLANS.md).

```sh
accord plan init                    # write the built-ins + a commented selector.yaml to edit
accord --pretty plan list           # name, source, valid, phases, use when
accord plan show standard > my.yaml # edit my.yaml (set name: my), then:
accord plan validate my.yaml        # problems with path, line and column; exit 1 if invalid
accord --pretty plan preview --file my.yaml   # the unsaved plan resolved at each difficulty
accord plan save my.yaml -m "why"   # validate and commit (then: accord plan preview my)
accord --pretty plan history        # commits; plan diff <commit>; plan rollback <commit> [--file F]
accord project set site --repo ~/src/site --plan quick --notes "Static site"
accord selector show                # selector.yaml (save with: accord selector save FILE)
```

**Custom phase kinds.** A plan can define its own kinds under `kinds` for
steps the six built-in kinds do not cover. A kind produces a `document`
(written read-only, checked like a design, handed to later phases) or
`changes` (a commit, reviewed like a task and merged into the candidate):

```yaml
# Fragment: the kinds and phases of a plan (agents and the rest omitted)
kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: List assets, entry points and trust boundaries; rate each threat.
    check_instructions: Reject if a trust boundary has no threat listed.
phases:
  - {id: design, kind: design, agent: architect}
  - {id: threats, kind: threat-model, agent: security, check: {agent: architect}}
  - {id: implement, kind: implement, agent: implementer, check: {agent: reviewer}}
```

**Web editor.** `accord ui` prints `http://127.0.0.1:<port>/ui/#token=…`;
`accord ui --open` opens it. The link carries your user token in the URL
fragment (not sent to the server): anyone with it can change your
configuration, so do not share it. The editor has form and YAML views kept in
step, live validation, a per-difficulty preview, per-project editing and
History with one-click rollback.

**Let the app write plans.** Apps connected to Accord get the configuration
tools (`accord_plan_guide`, `accord_validate_plan`, `accord_preview_plan`,
`accord_save_plan`, …) and the MCP prompt `build_plan`. For Claude, also
install the shipped skill `accord-plan-author`:

```sh
accord skill install          # writes ~/.claude/skills/accord-plan-author/SKILL.md (Claude Code)
accord skill export           # accord-plan-author.zip, to upload in the Claude app (Settings → Capabilities → Skills)
accord skill show             # print it
```

Then ask, e.g., "make me an Accord plan for documentation changes".

**Per-project plans.** Either record the default in Accord (`accord project
set …`, used whenever an objective's repository matches) or tell the app in
its project instructions, e.g. in a Claude or ChatGPT project:

> This project is the repository /Users/me/src/site. When you start Accord
> objectives here, pass `plan: quick` for content edits and `plan: standard`
> for template or build changes. Call `accord_get_project` with the repo path
> first and follow its notes.

A plan given when the objective starts beats the project's entry, which
beats `selector.yaml`.

## How work flows

Researcher (brief with sources) → architect proposes a design baseline →
challenger on another provider approves or challenges it → planner splits it
into tasks covering every required criterion → architect checks the plan →
each task: implementer in its own worktree, reviewer on the other provider →
integrator builds one candidate → tester in a fresh session records evidence
per criterion. Findings go back to the earliest affected stage: code →
corrective task, interface → design, assumption → research, product → you.
When the implementer and its reviewer or tester cannot agree, the architect
rules first and both get one more round; only then are you asked.

Asking never stops an agent: a question, consultation or interface request
returns a ticket, and the agent keeps working on what the answer does not
block; if the answer blocks its result it parks (no attempt is charged) and
resumes in the same session when the answer arrives. Everything waiting on
you is in `accord_questions` (the manager's inbox), result-blocking items
first. The objective's manager answers status questions (`accord ask`)
without interrupting anyone; a plan can let it do more (`manager.can`).

### Working with the manager and the inbox

- `accord_questions` (`accord questions`) lists every open item across
  objectives: agents' questions, approvals, interface requests, the
  acceptance question and plan selections. Each has `options` (only those
  that exist), `blocking.what` (`result`, `objective`, `phase`, `part`,
  `nothing`: what waits for you), `from` (asking agent and phase) and
  `inbox` (`original` words, the manager's `manager_summary`, `merged`
  duplicates answered together, `order`). Result-blocking items come
  first.
- Answer with `accord_answer_question` (`accord answer <q> --option K
  [--text T] [--value JSON]`). An interface request takes `add`,
  `add_and_save`, `answer` (a typed `value`; wrong types are refused) or
  `decline`; a value reaches the agent as `inputs.<phase>.<field>`.
- `accord_ask_manager` (`accord ask`) asks the objective's manager; the
  thin default replies from the board. A plan's `manager.can` lets it
  rewrite and merge inbox items, answer from the record, write digests,
  guide agents or rule disputes; it never accepts work for you.
- `accord_events` announces new inbox items (`record.created` for a
  question), escalations and answers (`record.updated`), so an app can
  wait instead of polling. Plans bound agents' interface requests with
  `max_interface_requests` (default 3 per phase).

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
`profiles` (provider + model + effort), `limits` (rounds, attempts,
concurrency, budgets, timeouts, backoff), `retention`, `verification_envs`,
`allow_same_provider`. Which agent and profile does each phase comes from
the plan (an old `roles` entry is ignored). Objectives can override only
limits and the verification environment. A `script` provider runs any executable as a worker;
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
