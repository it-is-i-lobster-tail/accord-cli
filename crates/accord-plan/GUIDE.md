# Writing Accord plans

A **plan** (`config/plans/<name>.yaml`) lists the phases an objective goes
through and the agent of each phase. The **selector** (`config/selector.yaml`)
chooses a plan and a difficulty per objective; **projects**
(`config/projects.yaml`) give a repository its own defaults. Unknown fields
are errors; every problem is reported with the path of its field.

## Plan

```yaml
version: 1                  # always 1
name: my-plan               # [a-z0-9][a-z0-9_-]*, equals the file name
description: One line for apps.
use_when: When apps and the selector should pick it.
acceptance: evidence        # evidence (needs verify) | user | none
defaults:
  questions: allowed        # allowed | forbidden: may agents ask the user
  on_attempts_exhausted: ask_human   # ask_human | fail
agents:
  architect:
    description: Owns the design.
    instructions: Extra text appended to the role's instructions.
    profile: claude         # a profile in config.json | [a, b] | ask | {default: a, large: b}
    tools: [WebSearch]      # provider tools added to the role's
    tools_deny: []          # tools removed from the role's
    skills: [house-style]   # config/skills/<name>/SKILL.md
    network: false          # Codex sandbox network
phases:
  - id: design              # unique; used to skip the phase
    kind: design            # research | design | breakdown | implement | integrate | verify
    agent: architect
    optional: false         # true: the selector or the user may skip it
    handoff: [objective, criteria, brief, decisions, findings]   # omit for the kind's default
    tools: []               # phase-level additions for the author
    check:                  # design, breakdown and implement only
      agent: challenger
      independent_provider: true   # checker on another provider than the author
      max_rounds: 3                # rejections allowed (>= 1)
      on_no_accord: ask_human      # ask_human | fail | accept
    human: {approve: false}        # true: the user approves the accepted result
    questions: forbidden           # overrides defaults
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 3       # verify only (>= 1)
    on_no_accord: ask_human        # verify only: when corrections run out
```

Rules:

- Phases appear in kind order (research, design, breakdown, implement,
  integrate, verify), each kind at most once, at least one phase.
- breakdown, integrate and verify need an implement phase;
  `acceptance: evidence` needs verify.
- `acceptance: user`: once every phase is done the objective waits in
  waiting_input until the user accepts; the app answers the "Accept the
  result" question with accord_answer_question, option_key `accept`
  (`reject` with text reopens the last authoring phase).
- Every phase and check names an agent defined under `agents`; every
  profile exists in `config.json`; every skill exists.
- A missing check means the author's result is accepted as submitted. A
  missing round limit uses the service default.
- Handoff items: objective, criteria, brief, design, decisions, work_plan,
  task, diff, findings, evidence, answers.
- A profile list is a deterministic pick per objective and subject,
  filtered by provider independence. `ask` asks the user. A map by
  difficulty uses `default` for missing levels, and for every level when
  the selector's `agent_levels` is false.

## Selector

```yaml
version: 1
mode: fixed                 # fixed | agent | ask
default_plan: full
default_difficulty: medium  # trivial | small | medium | large
agent: {profile: claude, instructions: ""}   # the selector agent (mode agent)
confirm: never              # never | always | large
agent_levels: true
may_skip_optional: true     # the selector agent may skip optional phases
rules:                      # difficulty -> plan and skipped phase ids
  trivial: {plan: quick}
  medium: {plan: full, skip: [research]}
```

A rule may skip any phase of its plan as long as the rest is a valid plan.
The selector agent only reports a difficulty and optional phases to skip;
the rules choose the plan.

## Projects

```yaml
version: 1
projects:
  - name: accord
    repo: /Users/me/src/accord     # absolute; matched against the objective's repository
    plan: standard                 # omit to let the selector decide
    selector: {mode: agent, rules: {trivial: {plan: quick}}}   # any selector field
    notes: Free text for apps and the selector agent.
```

## Precedence

1. `plan` / `difficulty` / `skip_phases` given when the objective starts.
2. The project's entry in `projects.yaml`.
3. `selector.yaml`.
4. Built-in default: plan `full`, difficulty `medium`, no selector job.

## Built-in plans

| plan | phases | checks | acceptance |
|---|---|---|---|
| `full` | research (optional), design, breakdown, implement, integrate, verify | design (independent), breakdown, implement (independent) | evidence |
| `standard` | design, implement, verify | design, implement (independent) | evidence |
| `quick` | implement | none | user |

Their YAML is the best starting point: copy one to `config/plans/` under a
new name (or the same name to replace the built-in) and edit it.
