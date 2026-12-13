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

| path | content |
|---|---|
| `<data>/plans/<name>.yaml` | user plans; `<name>` must equal the file's `name` |
| `<data>/selector.yaml` | selector configuration (optional) |
| `<data>/skills/<name>/SKILL.md` | skills that plans may reference |

Built-in plans `full`, `standard` and `quick` are compiled into the service; a
user file with the same name replaces the built-in. `accord plan init` writes
the built-ins and a commented `selector.yaml` to the data directory for
editing. Files are read when an objective is created or re-planned, never
while it runs: the objective stores the resolved plan it was started with.

## Plan file

```yaml
version: 1
name: full
description: Research, dual design approval, cross-provider review, integration and system testing.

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
    skills: [house-style]   # names under <data>/skills
    network: false
  challenger:
    profile: [codex-high, claude-high]
  ...

phases:                     # ordered; ids unique; each kind at most once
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
Everything else is configuration.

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
- `skills` are resolved under `<data>/skills`; a missing skill is a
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

### Human override

- At creation: `accord_start_objective` / `accord objective start` take
  `plan`, `difficulty` and `skip_phases`. Any of them given means no selector
  job runs; missing ones come from the selector's defaults and rules.
- Later: `accord_set_plan` / `accord objective plan` re-plans an objective
  that is not completed. Results of phases that are still in the new plan are
  kept; queued and running jobs of phases that are no longer in it are
  cancelled.
- Every selection and override is recorded as a decision with its source
  (selector agent, rule, user), so the board shows why an objective runs the
  way it does.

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
