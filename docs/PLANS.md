# Orchestration plans and the selector

Orchestration is data. A **plan** is one YAML file that bundles the phases an
objective goes through, the agent for each phase, the tools and skills each
agent gets, how information is handed from phase to phase, how agreement is
checked, and where the human is involved. The **selector** decides, per
objective, which plan runs, which of its phases are skipped and which agent
level is used. The user can always override the selector.

The engine has no fixed pipeline. It reads the objective's *resolved plan*
and derives the next jobs from it.

Terms: "plan" means an orchestration plan (this document). The planner's task
breakdown is the **work plan**, produced by a phase of kind `breakdown`.

## Files

Everything that configures orchestration lives in one local Git repository,
`<data>/config/`, created on first start:

| path | content |
|---|---|
| `plans/<name>.yaml` | user plans; `<name>` must equal the file's `name` |
| `selector.yaml` | selector configuration (optional) |
| `projects.yaml` | per-project defaults (optional) |
| `skills/<name>/SKILL.md` | skills that plans may reference |

Built-in plans `full`, `standard` and `quick` are compiled into the service; a
user file with the same name replaces the built-in. `accord plan init` writes
the built-ins and a commented `selector.yaml` into the repository for
editing. Files are read when an objective is created or re-planned, never
while it runs: the objective stores the resolved plan it was started with.

### History and rollback

- Every change made through Accord (a tool, the CLI or the web editor) is
  validated first and then committed, one commit per save, with a message
  naming what changed and who changed it (user, app, web editor).
- A file edited by hand is committed as "edited outside Accord" the next
  time Accord reads the repository, so history has no holes. An invalid
  hand edit is still committed, and reported; plans that fail validation are
  not offered for selection.
- Rollback restores one file, or the whole repository, to its content at a
  chosen commit and records that as a new commit. History is never rewritten.
- The repository is local. Accord never adds a remote or pushes.

## Plan file

```yaml
version: 1
name: full
description: Research, dual design approval, cross-provider review, integration and system testing.
use_when: Changes that cross components or whose design is not obvious.   # shown to apps and the selector

# Difficulty levels are fixed and ordered: trivial < small < medium < large.

acceptance: evidence        # evidence | user | none   (how the objective completes)

defaults:                   # applied to every phase unless the phase overrides
  questions: allowed        # allowed | forbidden       (may agents ask the user)
  on_attempts_exhausted: ask_human   # ask_human | fail

agents:                     # named agents; phases refer to them by name
  architect:
    description: Owns the design.
    instructions: |         # appended to the built-in instructions for the phase role
      Prefer the smallest design that meets every criterion.
    profile:                # a profile name, a list (deterministic pick), "ask", or a map by difficulty
      default: claude-high
      large: claude-max
    tools: [WebSearch]      # provider tools added to what the phase role already gets
    skills: [house-style]   # names under config/skills
    network: false
  challenger:
    profile: [codex-high, claude-high]
  ...

phases:                     # ordered; ids unique; each built-in kind at most once
  - id: research
    kind: research
    agent: researcher
    optional: true          # the selector or the user may skip it
    handoff: [objective, criteria, decisions]
  - id: design
    kind: design
    agent: architect
    handoff: [objective, criteria, brief, decisions, findings]
    check:
      agent: challenger
      independent_provider: true
      max_rounds: 3
      on_no_accord: ask_human     # ask_human | fail | accept
    human:
      approve: false              # true: the user must approve the result before the next phase
  - id: breakdown
    kind: breakdown
    agent: planner
    check: {agent: architect, max_rounds: 3, on_no_accord: ask_human}
  - id: implement
    kind: implement
    agent: implementer
    tools: ["Bash(cargo test:*)"]   # phase-level additions for the author
    check:
      agent: reviewer
      independent_provider: true
      max_rounds: 4
      on_no_accord: ask_human
  - id: integrate
    kind: integrate
    agent: integrator
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 3
    on_no_accord: ask_human       # what happens when corrections run out
```

### Phase kinds

The kind fixes what a phase produces and which Accord tools its agents use.
Everything else is configuration. These six are built in; a plan can define
more (see Custom phase kinds).

| kind | author produces | check verdict on | if the phase is absent |
|---|---|---|---|
| `research` | brief | – | no brief is required anywhere |
| `design` | design sections + baseline | baseline | no baseline is required; tasks are not bound to one |
| `breakdown` | work plan + tasks | work plan | the service creates one task covering every criterion |
| `implement` | a commit per task | the task candidate | no code is produced; `integrate` and `verify` are invalid |
| `integrate` | integration candidate | – | the service merges approved task commits itself; a conflict becomes a finding on the conflicting task |
| `verify` | evidence per criterion | – | no evidence is recorded; `acceptance: evidence` is invalid |

- `check` absent: the author's result is accepted as submitted. The service
  records the approval itself, marked "no check in plan".
- `check.max_rounds`: number of author submissions the checker may reject.
  When round `max_rounds` is rejected, `on_no_accord` applies:
  `ask_human` raises a question whose options are *accept the author's
  latest result*, *allow N more rounds*, *stop the objective*, plus free text
  that is handed to the author as guidance; `fail` fails the objective;
  `accept` accepts the author's latest result and records the open
  objections as non-blocking findings.
- `check.independent_provider: true`: the checker's profile must be on a
  different provider from the author's. No eligible profile blocks the
  objective with a question.
- `human.approve: true`: after the phase result is accepted (by check or
  without one) the user must approve that exact revision; a rejection with
  text reopens the phase with the text as guidance.
- A blocking finding is routed to the earliest *present* phase it affects.
  If that phase is not in the resolved plan it goes to the next present one.
- An agreement never overrides a failing check, in any plan.

### Custom phase kinds

Accord ships the six kinds above. A plan can define more under `kinds` and
use them in `phases` like any other kind:

```yaml
kinds:
  threat-model:
    description: Threat model for the change.
    produces: document          # document | changes
    instructions: |             # what the author must do
      List assets, entry points and trust boundaries. Rate each threat.
    check_instructions: |       # what the checker must judge (when the phase has a check)
      Reject if a trust boundary in the design has no threat listed.
    network: false
  docs:
    description: User-facing documentation for the change.
    produces: changes
    instructions: Update README and guides to match the implemented behaviour.

phases:
  - {id: design, kind: design, agent: architect, check: {agent: challenger}}
  - id: threats
    kind: threat-model
    agent: security
    check: {agent: architect, max_rounds: 2, on_no_accord: ask_human}
    human: {approve: true}
  - {id: implement, kind: implement, agent: implementer, check: {agent: reviewer}}
  - {id: docs, kind: docs, agent: writer, check: {agent: reviewer}}
  - {id: verify, kind: verify, agent: tester}
```

| `produces` | the author | the check judges | downstream |
|---|---|---|---|
| `document` | works in a read-only checkout and submits one document (title, summary, body, optional `data` JSON object) with `accord_submit_output` | that document revision | handed to later phases as `handoff` item `<phase id>` (with `data` as JSON); included by default in every later phase |
| `changes` | works in a writable worktree like an implementer; the service observes the commit | the commit, like a task review | merged into the integration candidate with the task commits; must come before `integrate` and `verify` |

- Everything a built-in phase has applies unchanged: `agent`, `check` with
  round limit and `on_no_accord`, `human.approve`, `tools`, `skills`,
  `handoff`, `optional`, skipping by the selector, findings routed to it.
- Order: phases run in the order listed. A custom phase starts when every
  earlier phase in the resolved plan is done, and the next phase waits for
  it. The six built-in kinds must still keep their relative order; a custom
  kind may sit anywhere between them (a `changes` kind only before
  `integrate`). A custom kind may be used by more than one phase.
- A new accepted revision of a `document` (after a finding reopened the
  phase) is handed to later phases that have not finished; finished phases
  are not redone on its account. A blocking finding is how a later phase is
  sent back.
- Agents of a custom phase get check-in, findings, questions and the one
  submit tool for what the kind produces. A custom kind cannot grant other
  Accord tools: it can never record evidence, approve, change criteria or
  accept exceptions.
- Kind names follow the name rule and may not reuse a built-in name. Kinds
  are defined per plan; a kind wanted in several plans is repeated in each.
- The agents of a `changes` phase run as implementer and reviewer of the
  phase's task; the agents of a `document` phase as author and checker.
  `network: true` applies to both agents of the phase.
- Round limit when `check.max_rounds` is absent: the configured design
  round limit for documents, the review cycle limit for changes.
- The board shows each custom phase with its document or commit, verdicts
  and approvals, under Design (documents before the first phase that
  produces code) or Work.
- The web editor has a Kinds section in the plan form; the kind menu of a
  phase lists built-in and custom kinds.

### Acceptance

| value | the objective completes when |
|---|---|
| `evidence` | every required criterion has passing current evidence (needs a `verify` phase) |
| `user` | all phases are done and the user accepts the result (a question) |
| `none` | all phases are done |

Agents can never remove a criterion or accept an exception, in any plan.

### Agents, tools and skills

- An agent's Accord tools come from the phase kind and its role (author or
  checker) and cannot be widened by a plan.
- `tools` (agent level, plus phase level and `check.tools`) add provider
  tools: for Claude Code they are appended to the allowed-tools list; for
  Codex, which has no per-tool allowlist, they are stated in the prompt and
  `network` selects the sandbox network setting.
- `tools_deny` removes tools the role would otherwise get.
- `skills` are resolved under `<data>/config/skills`; a missing skill is a
  validation error. Each skill's `SKILL.md` is delivered to the agent with
  its instructions.
- `profile` names entries of `profiles` in `config.json` (provider, model,
  effort). A list is a deterministic pick seeded by objective and subject,
  filtered by provider independence. `ask` raises a question. A map chooses
  by difficulty with `default` as fallback; this is how agent level follows
  difficulty.
- `handoff` lists what is placed in the agent's prompt: `objective`,
  `criteria`, `brief`, `design`, `decisions`, `work_plan`, `task`, `diff`,
  `findings`, `evidence`, `answers`. A missing key means the default set for
  the kind. An item that does not exist in the objective is omitted.

### Validation

A plan is rejected, with the path of every problem, when: the version is
unknown; a field is unknown; ids or kinds repeat; a phase names an undefined
agent; a profile does not exist; `integrate`, `verify` or `breakdown` is
present without `implement`; phases are out of kind order (research, design,
breakdown, implement, integrate, verify); `acceptance: evidence` has no
`verify`; a round limit is below 1; there are no phases.

## Selector

```yaml
version: 1
mode: agent               # agent | fixed | ask
default_plan: full
default_difficulty: medium
agent:
  profile: claude-fast
  instructions: |
    Judge by blast radius and uncertainty, not by line count.
confirm: never            # never | always | large   (ask the user to confirm the selection)
agent_levels: true        # false: every agent uses its `default` profile
may_skip_optional: true   # the selector agent may skip phases marked optional
rules:
  trivial: {plan: quick}
  small:   {plan: standard}
  medium:  {plan: full, skip: [research]}
  large:   {plan: full}
```

- `mode: fixed` — no selector job; `default_plan` at `default_difficulty`.
  This is the behaviour when `selector.yaml` is absent (plan `full`).
- `mode: agent` — the first job of an objective is `select`. The selector
  agent reads the objective and the repository read-only and reports a
  difficulty, a rationale and, when allowed, optional phases to skip, with
  `accord_select_plan`. The rules, not the agent, map difficulty to plan and
  skips.
- `mode: ask` — the user is asked for the plan and difficulty.
- `confirm` — the selection becomes a question the user answers with
  *accept* or a different plan/difficulty/skips.
- A rule may only skip phases that exist in its plan; skipping must leave a
  valid plan.

### Projects

A project is a Git repository Accord works on. `projects.yaml` gives a
project its own defaults:

```yaml
version: 1
projects:
  - name: accord
    repo: /Users/me/src/accord     # matched against the objective's repository
    plan: standard                 # default plan; omit to let the selector decide
    selector:                      # any selector field, overriding selector.yaml for this project
      mode: agent
      rules:
        trivial: {plan: quick}
        large: {plan: full}
    notes: Rust workspace; tests are slow, so prefer fewer review rounds.
```

How a plan is chosen for a new objective, first match wins:

1. `plan` / `difficulty` / `skip_phases` given when the objective is started.
   This is how an app applies its own project context: the Claude or ChatGPT
   project's instructions can say which plan that project uses, and the app
   passes it. `accord_list_plans` returns each plan's `description` and
   `use_when`, and `accord_get_project` returns the project's defaults and
   `notes`, so the app can also choose from what Accord knows.
2. The project's entry in `projects.yaml`.
3. `selector.yaml`.
4. Built-in default: plan `full`, difficulty `medium`, no selector job.

### Human override

- At creation: `accord_start_objective` / `accord objective start` take
  `plan`, `difficulty` and `skip_phases`. Any of them given means no selector
  job runs; missing ones come from the project's and the selector's defaults
  and rules.
- Later: `accord_set_plan` / `accord objective plan` re-plans an objective
  that is not completed. Results of phases that are still in the new plan are
  kept; queued and running jobs of phases that are no longer in it are
  cancelled.
- Every selection and override is recorded as a decision with its source
  (selector agent, rule, project default, user), so the board shows why an
  objective runs the way it does.

### Resolved plan

The outcome of selection, stored on the objective and immutable until the
next re-plan: plan name and content hash, difficulty, the phases that run
(with skips removed), and for each agent the concrete profile, tools, skills
and limits. Workers and the board read only this.

## Built-in plans

| plan | phases | checks | acceptance |
|---|---|---|---|
| `full` | research, design, breakdown, implement, integrate, verify | design (independent), breakdown, implement (independent) | evidence |
| `standard` | design, implement, verify | design, implement (independent) | evidence |
| `quick` | implement | none | user |

## Authoring plans

### Tools (user identity; apps and `accord plan …`)

| tool | does |
|---|---|
| `accord_plan_guide` | the authoring guide, the schema and the built-in plans as examples |
| `accord_list_plans` | name, description, `use_when`, phases, built-in or user, valid or not |
| `accord_get_plan` | a plan's YAML and its validation result |
| `accord_validate_plan` | validates YAML without saving; every problem with its path |
| `accord_preview_plan` | the resolved plan for a given plan, difficulty and skips, or for a project |
| `accord_save_plan` | validates and commits a plan; refuses invalid YAML |
| `accord_delete_plan` | removes a user plan (a built-in reappears if it was overridden) |
| `accord_get_selector` / `accord_save_selector` | selector configuration |
| `accord_list_projects` / `accord_get_project` / `accord_save_project` / `accord_delete_project` | per-project defaults |
| `accord_list_skills` / `accord_get_skill` / `accord_save_skill` / `accord_delete_skill` | skills referenced by plans |
| `accord_config_history` | commits, optionally for one file, with diffs |
| `accord_config_rollback` | restores a file or the whole repository to a commit |
| `accord_init_plans` | writes the built-ins and a commented `selector.yaml` for editing (`accord plan init`) |
| `accord_set_plan` | re-plans a running objective  |

Workers never get these tools: they are offered to the user identity only,
and only when the service has the configuration repository open (`accordd`
always does). Write tools take an optional `message` (placed in the commit)
and `via` (`app` or `cli`), which records who made the change; the web editor
records itself.

| CLI | tools |
|---|---|
| `accord plan init\|list\|show\|validate\|preview\|save\|delete` | the plan tools above |
| `accord plan history\|diff\|rollback` | `accord_config_history`, `accord_config_rollback` |
| `accord selector show\|save` | `accord_get_selector`, `accord_save_selector` |
| `accord project list\|show\|set\|delete` | the project tools (`set` reads, merges and saves one entry) |

### Skill

Accord ships a plan-authoring skill, `accord-plan-author`: how to interview
the user about the kind of work, choose phases and checks, set human
involvement, write and validate the YAML with the tools above, preview it at
each difficulty, and save it.

- Claude: `accord skill install` copies it into the user's Claude skills
  directory; `accord skill export` writes a zip for upload in the Claude app.
- Any MCP client, including ChatGPT: the same text is served as the MCP
  prompt `build_plan` and by `accord_plan_guide`.

## Web editor

`accordd` serves a local web app at `/ui` on its loopback address, for
editing everything in the configuration repository. `accord ui` prints a
sign-in link that carries the user token in its `#fragment` (never sent to
the server; the page moves it to session storage and clears the address bar);
`accord ui --open` opens it in the browser.

- Plans: list with validity and use; a structured editor (phases as an
  ordered list, agents, checks, human involvement, tools, skills, handoff)
  beside the YAML, both kept in step; problems shown at the field they belong
  to as you type; a preview of the resolved plan per difficulty; save
  commits.
- Selector, projects and skills: the same pattern. Projects are edited one
  entry at a time (`PUT /ui/api/projects/<name>`), or as the whole file.
- A banner reports edits made outside Accord (committed on the next read)
  and files elsewhere in the repository that have problems.
- History: commits per file with diffs; one click to roll back.
- It reads and writes through the same validated operations as the tools, so
  the editor cannot save what a tool would refuse.
- Access: loopback only, the user token (sent as a bearer header, never in a
  URL that is logged or stored), same Host and Origin checks as the MCP
  endpoint. No external assets: it works offline.
- It edits configuration only. Objectives are still driven from the apps.
