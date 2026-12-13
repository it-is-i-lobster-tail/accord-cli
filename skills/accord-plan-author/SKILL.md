---
name: accord-plan-author
description: Design, write, validate, preview and save an Accord orchestration plan (the YAML that decides which phases an objective goes through, which agent and model does each, how work is checked and where the user is involved), and make a project or the selector use it. Use when the user wants Accord to work differently for some kind of task, asks for a new or changed plan, selector rule or per-project default, or wants to undo a configuration change. Needs the Accord MCP tools (accord_plan_guide, accord_validate_plan, accord_save_plan, ...).
---

# Authoring Accord plans

An Accord **plan** is one YAML file: ordered phases, the agent of each phase,
optional checks, human approval points and how the objective completes. The
**selector** picks a plan and a difficulty (trivial < small < medium < large)
per objective; a **project** entry gives one repository its own defaults.
Every save is validated and becomes one Git commit in Accord's configuration
repository, so every change can be rolled back.

Never write a plan from memory. Work through these steps with the tools.

## 1. Load the reference

Call `accord_plan_guide` once. It returns the field reference, the JSON
Schemas, the built-in plans (`full`, `standard`, `quick`) as YAML and the
**profiles** that exist in this installation. Only those profile names are
valid. Call `accord_list_plans` to see what exists (and what is invalid).

## 2. Interview the user (short, concrete)

Ask only what you cannot infer; propose defaults:

- **Kind of work**: what will objectives using this plan be (docs, bug fixes,
  features across components, migrations, experiments)? Which repository?
- **Risk**: what breaks if a change is wrong? Is the design usually obvious?
- **Checks**: which results must a second agent review? Must the reviewer be
  on another provider (Claude vs Codex)?
- **Human involvement**: should the user approve the design or the work plan
  before work continues? May agents ask questions mid-way?
- **Done means**: tests and recorded evidence (`evidence`), the user looks
  and accepts (`user`), or simply all phases finished (`none`)?
- **Cost/speed**: which steps deserve a stronger, slower model, and at which
  difficulty?

## 3. Choose the shape

Built-in phases come in this order, each kind at most once:
`research` → `design` → `breakdown` → `implement` → `integrate` → `verify`.
Custom phases (below) can go between them.

| need | choose |
|---|---|
| unknown territory | `research` (mark `optional: true` so the selector can skip it) |
| non-obvious design | `design` with a `check` (`independent_provider: true` for real disagreement) |
| more than one task | `breakdown` (checked by the architect) |
| code changes | `implement`; add a `check` (reviewer) unless the user reviews anyway |
| several tasks to merge | `integrate` (without it the service merges itself) |
| proof per criterion | `verify` and `acceptance: evidence` |
| user must sign off | `human: {approve: true}` on that phase, or `acceptance: user` |
| a step none of these covers | a custom kind under `kinds` (below) |

Hard rules (the validator enforces them): `breakdown`, `integrate` and
`verify` need `implement`; `acceptance: evidence` needs `verify`; `check` only
on design, breakdown, implement and custom phases; `max_rounds` and `max_correction_rounds`
are >= 1; every phase and check names an agent under `agents`; `name` matches
`[a-z0-9][a-z0-9_-]*`; unknown fields are errors.

`check.on_no_accord` when the rounds run out: `ask_human` (default choice for
anything that matters), `fail`, or `accept` (latest result, objections kept
as findings). Agents can never remove a criterion or accept an exception.

### Custom phase kinds

When the work needs a step the built-ins do not cover (a threat model, a
migration plan, release notes, user docs), define a kind under `kinds` and
use it in a phase like a built-in kind. A kind `produces` either a
`document` (its agent reads the repository read-only and submits a title,
summary, Markdown body and optional `data` JSON object with
`accord_submit_output`; later phases receive it) or `changes` (its agent
commits in a task worktree like an implementer; the commit is reviewed like
a task and merged into the candidate). `instructions` are required;
`check_instructions` tell the phase's checker what to judge; `network: true`
opens the network for the phase's agents. Kind names may not be built-in
kind names. A `changes` kind must come before `integrate` and `verify`.

A document, checked by the architect, between design and implementation:

```yaml
kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: List assets, entry points and trust boundaries; rate each threat.
    check_instructions: Reject if a trust boundary has no threat listed.
phases:
  - {id: design, kind: design, agent: architect}
  - {id: threats, kind: threat-model, agent: security, check: {agent: architect}}
  - {id: implement, kind: implement, agent: implementer, handoff: [task, threats]}
```

Changes, reviewed like a task, after implementation:

```yaml
kinds:
  docs:
    description: User-facing documentation for the change.
    produces: changes
    instructions: Update README and guides to match the implemented behaviour.
phases:
  - {id: implement, kind: implement, agent: implementer, check: {agent: reviewer}}
  - {id: docs, kind: docs, agent: writer, check: {agent: reviewer}}
  - {id: verify, kind: verify, agent: tester}
```

Custom phases take `check`, `human.approve`, `optional`, `handoff`, `tools`
and `skills` like built-in ones. Their agents can never record evidence,
approve, change criteria or accept exceptions. Ask the user what the step
must produce and who judges it before inventing a kind.

## 4. Map agent levels to difficulty

`profile` may be one profile, a list (deterministic pick per objective,
respecting provider independence), `ask`, or a map by difficulty:

```yaml
profile:
  default: claude        # used for every level not listed
  large: claude-max      # only if a profile with that name exists
```

Use only profile names returned by `accord_plan_guide`. Put stronger profiles
where mistakes are expensive (architect, reviewer at `large`), cheaper ones
for `trivial`/`small`. Lists of two providers (`[claude, codex]`) make
independent checks possible.

## 5. Write, validate, preview

1. Start from the closest built-in (copy its YAML from the guide), rename it,
   and edit. Keep `description` to one line and write a `use_when` that tells
   apps and the selector when to pick it.
2. `accord_validate_plan` with the YAML. Fix every problem; each has a `path`
   (`phases[2].check.max_rounds`) and often `line`/`column`. Repeat until
   `valid` is true.
3. `accord_preview_plan` with `yaml` (unsaved) or `plan` (saved) to see the
   resolved plan at every difficulty: which phases run, each agent's
   concrete profile, checks, approvals. Show the user a short table and ask
   whether each difficulty looks right. Try the `skip_phases` the selector
   might use.

## 6. Save

`accord_save_plan` with the YAML and a `message` saying why ("Docs plan: one
writer, user accepts"). It refuses invalid YAML and returns the problems;
fix and retry. Saving a plan named like a built-in replaces that built-in.

## 7. Make it used

Pick one, and confirm with the user:

- **One repository**: `accord_get_project` (by `name` or `repo` path) to
  see its entry, then `accord_save_project` with `plan: <name>` (and,
  optionally, a `selector` override with `rules`) and `notes`.
- **By difficulty, everywhere**: `accord_get_selector`, edit `rules`
  (e.g. `small: {plan: <name>}`), `accord_save_selector`. `mode: fixed` uses
  `default_plan` at `default_difficulty`; `mode: agent` lets a selector agent
  judge difficulty and the rules map it to a plan.
- **Per objective**: tell the user (or the app's project instructions) to pass
  `plan: <name>` when starting objectives. This wins over everything.

Precedence: explicit choice at start > project entry > selector > built-in
default (`full`, `medium`).

## 8. Undo

`accord_config_history` (optionally `file: "plans/<name>.yaml"`, and
`diff_commit` to see one commit's diff) lists commits. `accord_config_rollback`
with a `commit` (and `file` for just one file) restores that content as a new
commit; history is never rewritten. `accord_delete_plan` removes a user plan
(a built-in of the same name comes back); it is refused, with `referrers`,
while the selector or a project still names the plan.

Objectives already running keep the plan they started with.
