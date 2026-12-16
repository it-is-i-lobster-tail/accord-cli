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

Call `accord_plan_guide` once. It returns this procedure, the field
reference and the **profiles** that exist in this installation; only those
profile names are valid. Pass `section: examples` for the built-in plans
(`full`, `standard`, `quick`, `planning`) as YAML, `section: schema` for the JSON
Schemas. Call `accord_list_plans` to see what exists (and what is invalid),
`accord_list_skills` for the skills a plan may reference and
`accord_list_projects` for the repositories that already have defaults.

To change an existing plan, read it with `accord_get_plan` (YAML and
problems), edit that YAML and continue at step 6.

### Skill selection

Use `accord_list_skills` to discover names from Accord, Claude, Codex and
Hermes. Installed skills are read-only. Set `skill_mode` on each phase agent.
With no list, the default is `auto`. With a nonempty list, it is `only`.

- `auto` lets the manager choose up to three skills per job. Omit `skills`.
- `only` uses exactly `skills`. Use `skills: []` with this mode to disable skills.
- `always` requires every listed skill and allows up to three additions.

Selection can cost one manager turn per job when choices exist. If the
manager is disabled or unavailable, only required skills are used. Accord
pins required instructions at plan selection and additions per job.
The manager itself uses its fixed list.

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
| user must sign off | `human: {approve: always}` on that phase (or `when` with conditions, step 5), or `acceptance: user` |
| a step none of these covers | a custom kind under `kinds` (below) |

Use `planning` for a reviewed task list. A final `breakdown` can stand alone in a plan with no code changes. Otherwise it needs `implement`.
`integrate` and `verify` need a phase producing code changes; `acceptance: evidence` needs `verify`; `check` only
on design, breakdown, implement and custom phases; `max_rounds` and `max_correction_rounds`
are >= 1; every phase and check names an agent under `agents`; `name` matches
`[a-z0-9][a-z0-9_-]*`; unknown fields are errors.

`check.on_no_accord` when the rounds run out: `ask_human` (default choice for
anything that matters), `fail`, `accept` (latest result, objections kept
as findings), or an ordered list that first consults other phases (step 5).
Agents can never remove a criterion or accept an exception.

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
  - {id: implement, kind: implement, agent: implementer, inputs: [task, threats]}
```

Changes, reviewed like a task, after implementation:

```yaml
# Fragment: the kinds and phases of a plan (agents and the rest omitted)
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

Custom phases take `check`, `human`, `optional`, `inputs`, `outputs`, `talk_to`, `tools`
and `skills` like built-in ones. Their agents can never record evidence,
approve, change criteria or accept exceptions. Ask the user what the step
must produce and who judges it before inventing a kind.

Typed data: `outputs` declares fields a phase's author must submit (the
`data` argument of its submit tool), `inputs` names what a phase receives
(`<phase>` or `<phase>.<field>`), and `human.when` can test an output value.
Keep the default `max_interface_requests` unless the user wants agents never
to ask for more: an agent missing something calls `accord_request_interface`
and the user decides whether the plan gains the field.

## 4. Map agent levels to difficulty

`profile` may be one profile, a list (deterministic pick per objective,
respecting provider independence), `ask`, or a map by difficulty:

```yaml
# Fragment: the profile of one agent
profile:
  default: claude        # used for every level not listed
  large: claude-max      # must be a profile in config.json, else the plan is invalid
```

Use only profile names returned by `accord_plan_guide`. Put stronger profiles
where mistakes are expensive (architect, reviewer at `large`), cheaper ones
for `trivial`/`small`. Lists of two providers (`[claude, codex]`) make
independent checks possible.

## 5. Data, who talks to whom, the human and the manager

Keep this thin: add each piece only when the interview asked for it.

**Typed outputs and inputs.** A phase can require typed fields from its
author with `outputs` (`{name: {type, required?, description?, ...}}`; types
`bool int float str text enum url file-path repo-name branch-name
worktree-name commit pr list object`, with `values` for `enum`, `min`/`max`,
`max_len`, `pattern`, `exists`, `of` and `min_items`/`max_items` for `list`,
`fields` for `object`). Every kind also publishes built-in fields (the
guide's schema lists them); do not redeclare those names. A later phase
picks what it receives with `inputs`: built-in items (`objective`,
`criteria`, `task`, ...), a whole earlier phase (`design`) or one field
(`design.risk`). Only earlier phases can be named. Without `inputs` the
phase gets the default set for its kind plus every earlier typed field, so
list inputs only to narrow. Independent verifiers omit breakdown, implementation and task-scoped outputs by default. Use `inputs: [$defaults, implement.head]` to retain the defaults and grant a single implementation field. A checker uses its own `check.inputs`. `handoff` is the older name of `inputs`; write
`inputs` in new plans.

```yaml
# Fragment: two entries of a plan's phases list
  - id: design
    kind: design
    agent: architect
    outputs:
      risk: {type: enum, values: [low, high]}
      breaking: {type: bool}
  - id: implement
    kind: implement
    agent: implementer
    inputs: [objective, task, design.risk]
```

**Who may talk to whom.** Agents consult no other phase by default. `talk_to` on a
phase lists earlier phases its agents may consult (`{phase: design, when:
anytime, max: 3}`; `when: no_accord` allows it only as an escalation step)
and optionally the user (`{human: true, when: anytime}`). `questions:
forbidden` stops questions to the user. A consulted agent answers in its own
session from its own result; consultations never approve anything. A chain
of consultations is at most three deep (a fourth goes to the user).

**When there is no accord.** `on_no_accord` (on a `check`, and on `verify`
for its correction loop) is an ordered list: `{consult: <earlier phase>}`
steps, optionally `{consult: manager}`, then one final step `ask_human`,
`accept` or `fail`. Nothing may follow the final step; a list without one
ends in `ask_human`; steps naming a skipped phase are passed over. The
typical case is an implementer and its reviewer, or the implementer and the
tester, who disagree: the architect who wrote the design rules first, and
only then is the user asked.

```yaml
# Fragment: two entries of a plan's phases list
  - id: implement
    kind: implement
    agent: implementer
    talk_to: [{phase: design, when: anytime, max: 3}]
    check: {agent: reviewer, max_rounds: 3, on_no_accord: [{consult: design}, ask_human]}
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 2
    on_no_accord: [{consult: design}, ask_human]   # implementer and tester disagree
```

**When the user is needed.** `human: {approve: never | always | when}`.
With `when`, list conditions, any of which pulls the user in:
`{difficulty: [large]}`, `{output: {risk: high}}` (declared scalar outputs
of the same phase, values checked against the type), `{rounds_over: 2}`
(needs a check or correction loop), `{consulted: true}`. Prefer `when` over
`always` when the user only wants to see the risky cases.

**Interface requests.** Agents may ask the user to extend the plan with a
missing typed field or contact while they work; the user agrees per
objective (option `add`), saves it into the plan (`add_and_save`), answers
the value once (`answer`, with a typed `value`) or declines (`decline`).
`max_interface_requests` (per phase, or in `defaults`; default 3, `0` turns
it off) bounds how often.

**Other agent and defaults fields.** `defaults.on_attempts_exhausted`
(`ask_human` | `fail`) decides what happens when a job's attempts run out;
an agent's `tools_deny` removes provider tools from its role's set (`tools`
adds them); `network: true` opens the Codex sandbox network.

**At run time** (no plan field): agents ask with `accord_ask_question`,
`accord_consult` or `accord_request_interface`; each question is a ticket
whose `blocks` says what waits (`result`, `objective`, `phase`, `part`,
`nothing`; `nothing` holds nothing). The user's app lists the inbox with
`accord_questions` and answers with `accord_answer_question`; with a
non-thin manager, agents may ask it first with `accord_ask_manager`.

**The manager.** Every objective has one; by default it is thin: it passes
questions, approvals and requests to the user and routes answers back.
Leave `manager:` out unless the user wants more. Widen it with `can`:
`add_context` (rewrite items with context), `answer_from_record` (answer
from recorded decisions), `digest` (a report after each phase), `guide`
(non-binding guidance to agents), `rule_disputes` (allows `{consult:
manager}` steps), `approve_interfaces` (agree interface requests for the
current objective), `approve_phases: [ids]` (give the approval `human`
asks for on those phases). `agent` picks a plan agent instead of the
built-in one; `max_turns` bounds its model runs (default 200);
`manager: {enabled: false}` sends everything straight to the user. The
built-in manager runs on profile `claude`, or the first phase author's
profile when there is no `claude`. Ungranted manager tools are not offered. Whatever
the plan says, the manager can never override a failing check, accept an
exception, change criteria, accept the objective, change or save a plan,
re-plan, record evidence, stand in for the checker or write to a
repository; a plan asking for that is invalid. Tell the user this when
they widen it.

## 6. Write, validate, preview

1. Start from the closest built-in (copy its YAML from the guide), rename it,
   and edit. Keep `description` to one line and write a `use_when` that tells
   apps and the selector when to pick it.
   A skill the plan references must exist: read one with `accord_get_skill`,
   create or change one with `accord_save_skill` (a `SKILL.md` with `name`
   and `description` front matter), remove an unused one with
   `accord_delete_skill`.
2. `accord_validate_plan` with the YAML. Fix every problem; each has a `path`
   (`phases[2].check.max_rounds`) and often `line`/`column`. Repeat until
   `valid` is true.
3. `accord_preview_plan` with `yaml` (unsaved) or `plan` (saved) to see the
   resolved plan at every difficulty: which phases run, each agent's
   concrete profile, checks, approvals, typed outputs, `talk_to` and the
   manager. `effective_no_accord` gives each phase's chain as it would run
   (skipped phases passed over). Show the user a short table and ask
   whether each difficulty looks right. Try the `skip_phases` the selector
   might use.

## 7. Save

`accord_save_plan` with the YAML and a `message` saying why ("Docs plan: one
writer, user accepts"). It refuses invalid YAML and returns the problems;
fix and retry. Saving a plan named like a built-in replaces that built-in.
`accord_init_plans` writes the built-ins to files to edit (existing files
kept unless `force`).

With `acceptance: user` the objective waits in `waiting_input` once every
phase is done, until the user accepts: the app shows the "Accept the result"
question (`accord_questions`) and answers it with `accord_answer_question`,
option_key `accept` (or `reject` with text to reopen the last authoring
phase), only with the user's decision.

## 8. Make it used

Pick one, and confirm with the user:

- **One repository**: `accord_get_project` (by `name` or `repo` path) to
  see its entry, then `accord_save_project` with
  `{project: {name, repo, plan: <name>, notes}, message}` (the project may
  also carry a `selector` override with `rules`).
  `accord_delete_project` removes the entry again.
- **By difficulty, everywhere**: `accord_get_selector`, edit `rules`
  (e.g. `small: {plan: <name>}`), `accord_save_selector`. `mode: fixed` uses
  `default_plan` at `default_difficulty`; `mode: agent` lets a selector agent
  judge difficulty and the rules map it to a plan.
- **Per objective**: tell the user (or the app's project instructions) to pass
  `plan: <name>` when starting objectives. This wins over everything.

Precedence: explicit choice at start > project entry > selector > built-in
default (`full`, `medium`).

## 9. Undo

`accord_config_history` (optionally `file: "plans/<name>.yaml"`, and
`diff_commit` to see one commit's diff) lists commits. `accord_config_rollback`
with a `commit` (and `file` for just one file) restores that content as a new
commit; history is never rewritten. `accord_delete_plan` removes a user plan
(a built-in of the same name comes back); it is refused, with `referrers`,
while the selector or a project still names the plan.

Objectives already running keep the plan they started with. To re-plan a
running objective, confirm with the user and call `accord_set_plan` (plan,
difficulty and/or `skip_phases`): results of phases still in the plan are
kept, queued and running work of removed phases is cancelled.
