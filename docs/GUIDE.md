# Accord guide

A local coordinator that has AI coding agents (Claude Code, Codex) take an
objective in one of your Git repositories through research, an independently
challenged design, a plan, implementation with cross-provider review,
integration and verification against your acceptance criteria. You direct it
from an MCP client such as Claude, Codex or Hermes, or the `accord` CLI.

Accord runs locally for one developer. The CLI, MCP bridge and browser editor
use the same local service. See the [release checks](READINESS.md) for
the target platforms and the evidence still needed before distribution.

- `accordd` — the service: MCP over loopback HTTP, scheduler, SQLite workspace.
- `accord` — the terminal client (an MCP client of `accordd`) and the stdio
  bridge `accord mcp`.

Design and behaviour: [docs/ARCHITECTURE.md](ARCHITECTURE.md). What is
unproven: [docs/GAPS.md](GAPS.md).

For the Apple Silicon beta, see [How to install](../README.md#how-to-install) and [Homebrew upgrades and removal](../packaging/HOMEBREW.md#upgrades-and-removal).

## Build from source

Clone the repository, check out the version you reviewed and use its pinned
Rust toolchain. For direct installers, Homebrew and APT, see the
[packaging guide](../packaging/README.md). The packaging recipes produce local
test artifacts. Signed installers and stable channels are pending qualification.
On Apple Silicon, use the [private Homebrew formula](../packaging/HOMEBREW.md)
to install a local build and verify both commands with `brew test`.

```sh
cargo build --release --locked -p accord -p accordd --bins
export PATH="$PWD/target/release:$PATH"
```

Rust edition 2024; built and tested with Rust 1.97.0 (no minimum version is
declared; older toolchains are untested). Needs `git` at run time and a C
compiler at build time (SQLite is compiled in via rusqlite's `bundled`
feature). Workers need the `claude` and/or `codex` CLIs installed and logged in.

Review the repository and provider configuration before granting trust.
Worktrees separate edits. Code and workers can still access other files
and services available to the current user.

## Run

On macOS, the first command that needs the default local daemon (including
`accord status` or `accord mcp`) installs and starts a per-user LaunchAgent.
It runs in the background and starts at login. An existing foreground
daemon takes precedence. Help, diagnostics and service management commands
do not trigger automatic installation. A custom data directory, explicit
URL or token also skips it.

On Linux, WSL or with a custom home, first run `accordd` in another
terminal with the same environment or install the service manually.

```sh
accord doctor                # local checks before startup
accord status                # starts the default macOS service on first use
accord doctor --repo ~/src/app
```

`accordd` listens on `127.0.0.1:7337` (then tries up to 999 higher ports if busy) and writes the
actual URL to `<data>/endpoint.json`; the user bearer token is
`<data>/user.token` (0600). The default data directory is
`~/Library/Application Support/Accord` on macOS or `$XDG_DATA_HOME/accord`
on Linux and WSL, falling back to `~/.local/share/accord`. Set
`$ACCORD_HOME` to override it.

For manual registration, stop the foreground daemon first. Use
`accord service install` for a per-user LaunchAgent on macOS or a systemd
user service on Linux. Inspect with `accord service status` and remove
with `accord service uninstall`. On macOS this disables automatic installation
until you run `accord service install`. On WSL 2 and Linux without an active
systemd user manager, use the foreground command. Installing the binaries
does not register a service. The [operations guide](OPERATIONS.md)
covers service paths, diagnostic limits, upgrade and rollback.

## Approve a repository

In a local terminal, use the same Accord home as the daemon. Inspect the
checkout first, including hooks and any setup or build commands. Run the
grant command only if you agree to execute code from that repository.

```sh
accord trust status ~/src/app
accord trust grant ~/src/app
```

The grant belongs to this checkout and its Git metadata. A saved project,
an MCP request and a restored database cannot grant trust. After moving or
replacing a repository, inspect it again before granting access.
To withdraw access, use `accord trust revoke ~/src/app`. Stop active work
before revocation if a worker is already running.

On Windows 11, run Accord inside WSL 2. Keep the checkout, Git metadata
and Accord home on Linux storage, for example under your Linux home.
Windows-mounted paths are unsupported, including through symlinks.
Clone the project into a directory like `~/src` inside the distribution
and grant that checkout separately. Preserve any edits in the original.

## Connect an app

`accord connect` prints the configuration for this machine:

- **Claude Desktop / Claude Code (stdio, preferred)** — runs `accord mcp`, a
  stdio bridge that finds `accordd` via `endpoint.json`, works before the
  service starts and follows it across restarts:

  ```json
  { "mcpServers": { "accord": { "command": "/path/to/accord", "args": ["mcp"] } } }
  ```

  or `claude mcp add accord --scope user -- /path/to/accord mcp`.
- **Codex** — use the generated `codex mcp add` command.
- **Hermes** — merge the generated `mcp_servers.accord` entry into
  `config.yaml` without replacing the other servers.
- **Windows clients** — inside the intended distribution run
  `accord connect --wsl-distro Debian --wsl-user dev`, supplying the
  actual distribution and Linux user. Use the `windows_stdio` command
  and argument array as one MCP server. Keep the token inside WSL.
- **Hosts that take a URL** — use the loopback MCP URL from `accord connect`.
  Run `accord client issue my-app` locally and store the returned token in
  the trusted app's private settings as `Authorization: Bearer <token>`.
  Reissue that name to rotate it or run `accord client revoke my-app` to
  disable it. Named clients default to full user MCP privileges. Issue a status viewer with
  `accord client issue NAME --read-only` and add `--repo PATH` to limit it to one trusted checkout. The URL
  changes if `accordd` has to pick another port.
- **Remote sessions** — use the remote controls of your local harness where
  supported. Keep Accord on loopback and keep its owner token private.
  Check the board and pending questions if notifications are unavailable.

When your harness accepts skills, use the optional
[Accord manager skill](../skills/accord-manager/SKILL.md) from the checkout
to follow an objective in its originating conversation. It describes
ticket replay and alert delivery for hosts that support background tasks.
`accord skill install` continues to install the plan authoring skill.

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
| Local, offline recovery | `accord checkpoint create DIR`, `accord checkpoint inspect DIR`, `accord checkpoint restore DIR --project OLD=NEW` |

`accord backup` saves database history and indexed artifacts online.
An offline checkpoint adds portable configuration, its history and
in-progress task and integration work. Original projects and credentials
remain separate. Protect the files as private source code and review the
[recovery rehearsal](READINESS.md#recovery-rehearsal) before relying on them.

Output is JSON (`--pretty` for tables). Mutating commands take `--request-id`
(generated and printed when absent); reuse it only to retry the identical call.

## Plans

For a planning-only run, use `accord connect` to connect Claude Code, Codex
or Hermes. After approving a test repository, try asking your app this.

> Use Accord's planning plan to research how to add CSV export. Give me a
> reviewed design and a task list. Stop before implementation.

You can also ask the app to copy and adjust the plan. For example, ask it
to give the researcher a required skill, preview the change, then save
the copy for one project. Existing objectives keep their saved plan.


A plan says which phases an objective runs, which agents do and check each
one, how many review rounds they get and when you are asked. Accord ships
`full`, `standard`, `quick` and `planning`; your own plans, `selector.yaml` (which plan
and difficulty a new objective gets) and `projects.yaml` (per-repository
defaults) live in a Git repository at `<data>/config`. Every save is a
commit; edits you make there by hand are committed on the next read. Format
and rules: [docs/PLANS.md](PLANS.md).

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
`accord ui --open` opens it. The link carries a private editor credential
that expires within an hour or when the service restarts. Anyone with the
link can read objective history and change configuration while it is valid.
Open a new link to sign in again. The editor has form and YAML views kept
in step, live validation, a per-difficulty preview, per-project editing and
History with one-click rollback.

Open **Usage** and choose an objective. **Agent lanes** shows time flowing
downward. Each agent assignment has its own column. Follow the colored dot
to the arrowhead to see who sent a message and where it went. Review arrows
point to the author of the reviewed revision. A lone dot marks activity
without a separate recipient. Select a message to read the exchange and
highlight its upstream sources and downstream uses across all lanes. The
trace follows recorded references, revisions, replies and job handoffs,
including links outside your filters. Select the same message again, press
Escape or choose **Clear trace** to restore the filtered timeline. Switch
to **List** for expanded messages. Select a phase
to see messages sent or received there. Search or filter by agent, verdict
or handoff. Switch to **All activity** for scheduler events and state changes.
Select a record or job on an event to trace its revisions and related activity.
**Event details** shows the saved data.
Approval counts include historical verdicts, even if later reopened.
Costs include only USD amounts providers report. Codex reports no USD cost,
so a missing amount does not establish that a run was free.
Refresh to see new activity. This view covers
exchanges recorded by Accord and excludes private provider sessions and raw logs.

**Plan setup.** In **Projects**, choose a repository folder on supported
desktops or enter its absolute path. Saving a path does not grant trust.
The **Selector** starts in fixed mode. Choose **Agent decides** to review
the suggested instructions and rules before saving. Trivial work uses
`quick`, small work uses `standard`, and medium or large work uses `full`.

**Installed skills.** Open **Skills** to search and preview skills from
Claude, Codex and Hermes. In a plan, expand a phase and choose **Tools and
skills → Edit agent skills**. The selection applies to every phase that
uses that agent. Keep editing the original in its app.

Accord looks for `SKILL.md` under `~/.claude/skills`, `~/.agents/skills`,
`~/.codex/skills` and `~/.hermes/skills` in the service user's home.
It respects `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `HERMES_HOME`.
Names include the source, such as `hermes-docs`. A separate `--home`
outside the configured Accord data directory disables discovery.
Accord snapshots required instructions when a plan starts and manager
selections when each job is assigned. Retries reuse the same snapshot.
In **Skill selection**, **Automatic** lets the manager choose up to three
skills for each job. **Only these** locks the list, even if empty.
**Always include** keeps your selections and lets the manager add more.
Agents without a list default to Automatic. Existing nonempty lists stay
locked. Automatic selection may add a paid call per job. The manager sees
available names, and selected Markdown goes to the worker provider. Scripts and supporting files
stay in the original app.

**Local tools.** Open **Local tools** to see whether the service finds
`claude`, `codex` and `hermes` on its PATH. Use **Check again** after
installing a tool or signing in. The editor reuses results for 60 seconds
in the same tab. On your next visit after that, it shows the previous
results while refreshing. The page runs the Claude Code and Codex
login status commands and checks Hermes provider credentials separately.
Filter **Hermes models** by provider or model ID. Listings may include
cached or suggested models and do not guarantee permission to run each one.
The checks may refresh provider catalogs without sending inference prompts.
`accord doctor` only checks executable availability on the terminal PATH.
Claude Code and Codex can run workers. Hermes connects as an MCP client
via the instructions from `accord connect`.

**Editor port.** Run `accord ui set port 8080` to move the editor immediately.
The response shows the preferred and actual ports. Run `accord ui --open`
to open the new address. MCP and running jobs stay on the existing service.
Accord saves the preference in `<data>/ui-port` and retries it at startup.
If busy, it tries consecutive higher ports, up to 1,000 attempts total or
port 65535. A failed move keeps the previous listener and preference.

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
- For harness alerts use `important_only: true` or
  `accord events --important --consumer SESSION --objective ID --wait 30`.
  Follow the [delivery procedure](OPERATIONS.md#manager-and-notifications)
  to acknowledge each page after delivery and recover missed alerts.

Workers are MCP clients of `accordd` with a per-attempt token; only their tool
calls count, and each job ends with exactly one accepted terminal call.
Readiness follows the selected plan. Merging changes records a merge
outcome. If no build ran, the build result is `skipped`. A configured
verification phase needs its own current evidence. Quick acceptance
does not certify omitted checks. Only you change criteria or accept named
exceptions. Work stays on local `accord/...` branches and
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

Each `verify` phase needs an accepted final verification report for the
current candidate. Passing evidence alone leaves the phase open. A retry can
reuse current evidence and submit just the required report and outputs.
Plans without verification keep their configured acceptance rules.

## Test

Install Git, a C compiler and `unzip` for the workspace tests. The browser
suites require Node.js 20 or newer. CI uses Node.js 22.16.0 and the Chromium
build pinned by the Playwright lockfile. On a clean Linux runner, use
`npx playwright install --with-deps chromium` to install system libraries too.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --bins --locked
cargo test --workspace --locked
cargo build --workspace --release --bins --locked
node scripts/check-recovery.mjs
cd crates/accord-ui/tests/browser
npm ci
npx playwright install chromium
npm test
ACCORD_TEST_PROFILE=release npm test
```

Unit, engine, scheduler and black-box suites (real `accordd`/`accord`
processes, fake script workers). The following checks use installed CLIs
and run only when requested.

- `python3 -B scripts/check-codex.py --bin-dir target/release` exercises a
  Codex app-server thread with temporary settings. Build all workspace
  binaries first. It uses the test-only worker to check trust, replay a
  creation receipt and recover a manager ticket and events after a restart.
  This check makes no model calls.
- `ACCORD_TEST_CLAUDE_CLI=1 cargo test -p accord-mcp --test claude_cli` —
  Claude Code connects and lists tools; no model call.
- `ACCORD_LIVE_CLAUDE=1 cargo test -p accord-systest --test live_claude -- --nocapture`
  — one real Claude Code (Haiku) research job. **Spends real model usage.**
