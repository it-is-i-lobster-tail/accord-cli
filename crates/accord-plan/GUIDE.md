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
  max_interface_requests: 3 # per phase and objective; 0 turns interface requests off
agents:
  architect:
    description: Owns the design.
    instructions: Extra text appended to the role's instructions.
    profile: claude         # a profile in config.json | [a, b] | ask | {default: a, large: b}
    tools: [WebSearch]      # provider tools added to the role's
    tools_deny: []          # tools removed from the role's
    skills: [house-style]   # config/skills/<name>/SKILL.md
    network: false          # Codex sandbox network
  challenger: {profile: codex}
  implementer: {profile: claude}
  tester: {profile: claude}
phases:
  - id: design              # unique; used to skip the phase
    kind: design            # research | design | breakdown | implement | integrate | verify | a kind under kinds
    agent: architect
    optional: false         # true: the selector or the user may skip it
    inputs: [objective, criteria, brief, decisions, findings]    # omit for the default (handoff: older name)
    outputs: {}             # typed fields the author must submit (below)
    tools: []               # phase-level additions for the author
    check:                  # design, breakdown, implement and custom kinds
      agent: challenger
      independent_provider: true   # checker on another provider than the author
      max_rounds: 3                # rejections allowed (>= 1)
      on_no_accord: ask_human      # ask_human | fail | accept | {consult: <phase>|manager} | a list of steps
    human: {approve: never}        # never | always | when (true/false = always/never)
    talk_to: []                    # who its agents may consult (below)
    questions: forbidden           # overrides defaults
    max_interface_requests: 3      # overrides defaults
  - {id: implement, kind: implement, agent: implementer}
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 3       # verify only (>= 1)
    on_no_accord: ask_human        # verify only: when corrections run out
manager:                           # optional; omitted = the thin default manager
  can: []
```

Rules:

- Built-in kinds appear in kind order (research, design, breakdown,
  implement, integrate, verify), each at most once; at least one phase.
  Custom kinds (below) may sit anywhere, and be used by several phases.
- breakdown can end a plan without code changes. Otherwise it needs implement.
- integrate and verify need implement
  or a custom kind that `produces: changes`; `acceptance: evidence` needs
  verify.
- `acceptance: user`: once every phase is done the objective waits in
  waiting_input until the user accepts; the app answers the "Accept the
  result" question with accord_answer_question, option_key `accept`
  (`reject` with text reopens the last authoring phase).
- Agent network access defaults to off, including for custom research agents.
  The built-in full plan grants it to the researcher. Existing objectives
  use the network setting stored in their resolved plan, including on resume.
- Every phase and check names an agent defined under `agents`; every
  profile exists in `config.json`; every skill exists.
- A missing check means the author's result is accepted as submitted. A
  missing round limit uses the service default.
- Inputs (`inputs`, or its older name `handoff`; not both): objective,
  criteria, brief, design, decisions, work_plan, task, diff, findings,
  evidence, answers, the id of an earlier phase (everything it published)
  and `<phase id>.<field>` (one field). Without `inputs`, a phase receives
  the default set for its kind, every earlier custom document, and every
  typed field earlier phases published.
- A profile list is a deterministic pick per objective and subject,
  filtered by provider independence. `ask` asks the user. A map by
  difficulty uses `default` for missing levels, and for every level when
  the selector's `agent_levels` is false.

## Custom phase kinds

The six built-in kinds cover the engineering loop. A plan can define more
under `kinds` and use them in `phases` like any other kind. A kind either
`produces: document` (its author works in a read-only checkout and submits
one document — title, summary, body and optional `data` — with
`accord_submit_output`) or `produces: changes` (its author works in a
writable task worktree like an implementer and submits with
`accord_submit_task`; the commit is merged into the integration candidate
with the task commits).

Example of a `document` kind — a threat model between design and
implementation, checked by the architect and approved by the user:

```yaml
# Fragment: the kinds and phases of a plan (agents and the rest omitted)
kinds:
  threat-model:
    description: Threat model for the change.
    produces: document
    instructions: |
      List assets, entry points and trust boundaries. Rate each threat.
    check_instructions: Reject if a trust boundary in the design has no threat listed.
    network: false
phases:
  - {id: design, kind: design, agent: architect, check: {agent: challenger}}
  - id: threats
    kind: threat-model
    agent: security
    check: {agent: architect, max_rounds: 2, on_no_accord: ask_human}
    human: {approve: true}
  - {id: implement, kind: implement, agent: implementer, handoff: [task, threats]}
```

Example of a `changes` kind — user documentation after implementation,
reviewed like a task:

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

- `instructions` (required) tell the author what to do;
  `check_instructions` tell the checker what to judge; `network: true`
  gives the phase's agents network access.
- Kind names follow the name rule and may not be a built-in kind's name.
  Kinds are per plan: a kind wanted in several plans is repeated in each.
- A custom phase starts when every earlier phase is done; the next phase
  waits for it. A `changes` kind must come before integrate and verify; it
  can stand alone (without implement): the candidate is then built from its
  commits.
- Everything else works as for built-in phases: `check` with rounds and
  `on_no_accord`, `human.approve`, `tools`, `skills`, `handoff`,
  `optional`, skipping, and findings (a finding naming the phase reopens it;
  later unfinished phases receive the new document, finished ones are not
  redone).
- Agents of a custom phase get check-in, findings, questions and the one
  submit tool for what the kind produces. A custom kind can never record
  evidence, approve, change criteria or accept exceptions.

## Typed outputs and inputs

Phases hand each other typed data. `outputs` declares fields the author must
submit (as the `data` argument of its submit tool) besides what the kind
produces; a submission that does not match is refused with the path of each
problem. Later phases name them in `inputs`.

```yaml
# Fragment: phases of a plan that defines the threat-model kind above
phases:
  - id: threats
    kind: threat-model
    agent: security
    outputs:
      risk_level:   {type: enum, values: [low, medium, high, critical]}
      breaking:     {type: bool}
      entry_points: {type: list, of: file-path, max_items: 50}
      tracker:      {type: url, required: false}
  - id: implement
    kind: implement
    agent: implementer
    inputs: [objective, criteria, design, threats.risk_level, threats.entry_points]
    outputs:
      migration_needed: {type: bool}
      pr: {type: pr, required: false}
```

| type | value | constraints |
|---|---|---|
| `bool`, `int`, `float` | JSON boolean / number | `min`, `max` |
| `str` | one line | `max_len`, `pattern` (the whole value must match) |
| `text` | Markdown | `max_len` |
| `enum` | one of `values` | |
| `url` | absolute http/https URL, no credentials | |
| `file-path` | relative path in the repository, no `..` | `exists: true` |
| `repo-name` | `owner/name` | |
| `branch-name` | a valid Git branch name | |
| `worktree-name` | an Accord worktree name | |
| `commit` | 7–64 hex digits, must exist | |
| `pr` | `{repo, number, url, title?, state?, head?, base?}` | |
| `list` | array `of` a type name or a declaration | `min_items`, `max_items` |
| `object` | `fields` | |

- Every field is required unless `required: false`; `description` is shown
  to agents. A constraint on the wrong type is an error.
- Built-in fields, filled in by the service (agents cannot forge them):
  research `brief`; design `baseline`; breakdown `tasks`; implement per task
  `branch`, `worktree`, `base`, `head`, `files`; integrate `branch`, `head`,
  `merged`; verify per criterion `result`, `command`, `exit_code`; a custom
  document kind `title`, `summary`, `body`; a changes kind the implement
  fields. `outputs` may add fields, never redefine these.
- An input must come from an earlier phase, and a field must be published
  by it (declared or built in).

## Who a phase may talk to

```yaml
# Fragment: the phases of a plan (agents and the rest omitted)
phases:
  - id: research
    kind: research
    agent: researcher
  - id: design
    kind: design
    agent: architect
    talk_to:
      - {phase: research, when: anytime, max: 2}   # the architect may ask the researcher
      - {human: true, when: anytime}               # and the user
  - id: implement
    kind: implement
    agent: implementer
    talk_to: [{phase: design, when: anytime, max: 3}]
    check:
      agent: reviewer
      max_rounds: 3
      on_no_accord: [{consult: design}, ask_human]  # tried in order
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 2
    on_no_accord: [{consult: design}, ask_human]    # implementer and tester cannot agree
```

Here, when the implementer and the tester cannot agree, the design phase's
architect is consulted and rules (side with one, or guidance for both); one
more round runs. While ruling, the architect may itself consult the
researcher or ask the user, as its own `talk_to` allows. If the extra round
still ends without accord, the user is asked.

- `talk_to` entries: `phase: <id>` (an earlier phase, not itself) or
  `human: true`; `when: anytime` (default) or `no_accord` (only as an
  escalation step); `max` (≥ 1) bounds consultations per objective.
- No `talk_to`, or no `human` entry in it: the user may be asked when
  `questions` allows it. A `human` entry decides on its own (it overrides
  `defaults.questions`); writing it together with the phase's own
  `questions: forbidden` is an error.
- `on_no_accord` (on a check, and on verify): one step or a list of
  `{consult: <phase id>}`, `{consult: manager}` (needs the manager's
  `rule_disputes`), `ask_human`, `accept`, `fail`. Nothing may follow
  `ask_human`, `accept` or `fail`; a list that runs out ends in `ask_human`.
  A step naming a phase skipped for the objective is passed over.
- A consultation never approves anything, and a chain is at most three
  consultations deep (a fourth goes to the user instead) and never revisits
  a phase.

## When a human is needed

```yaml
# Fragment: the human block of a phase whose outputs declare risk_level and breaking
human:
  approve: when                 # never | always | when (true/false still read)
  when:                         # any match
    - difficulty: [large]
    - output: {risk_level: [high, critical]}   # declared outputs of this phase
    - output: {breaking: true}
    - rounds_over: 2            # the check needed more than two rounds
    - consulted: true           # the phase needed a consultation or a ruling
```

`output` conditions test declared scalar outputs of the same phase; values
are checked against the field's type.

## Asking for a new interface

Agents never edit plans, but any agent may request an interface (the
worker tool `accord_request_interface`) when it is missing something: a typed field an earlier phase should supply
(the field becomes an `outputs` entry there and an `inputs` entry on the
asker) or leave to consult a phase (a `talk_to` entry, with `when` and an
optional `max`). Accord turns the
request into a validated change, shows it to the user as a YAML diff, and the
user adds it for this objective, adds and saves it to the plan, answers
directly, or declines. Impossible requests (unknown phase, a later phase
supplying an earlier one, a name taken with another type) are refused
without asking. `max_interface_requests` bounds requests per phase (default
3; 0 turns the tool off). When the supplying phase has already finished, its
author publishes just that field in a short supply job
(`accord_supply_field`); the phase is not redone and its approvals stand.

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

## Manager

Every objective has a manager between the user and the agents. By default it
is thin: it relays questions, approvals and interface requests to the user
and answers the user's status questions from the board.

```yaml
# Fragment: the manager block of a plan with a design phase (valid as pasted)
manager:
  # agent: manager            # an entry of agents; the built-in manager when omitted
  can: [add_context, digest, rule_disputes, {approve_phases: [design]}]
  max_turns: 200              # manager model runs per objective
```

| ability | the manager may |
|---|---|
| `add_context` | rewrite items for the user with context; merge and order them |
| `answer_from_record` | answer an agent when the record already settles it |
| `digest` | write a status report when each phase finishes |
| `guide` | send non-binding guidance to working agents |
| `rule_disputes` | be named in `on_no_accord` as `{consult: manager}` |
| `approve_interfaces` | agree an interface request for this objective |
| `approve_phases: [ids]` | give the approval `human` requires on those phases |

It can never override a failing check, accept an exception or the
objective, change criteria or plans, re-plan, record evidence, stand in for
a checker or write to a repository; a plan that asks for that is invalid.
`manager: {enabled: false}` turns it off. The built-in manager agent runs
on profile `claude`, or on the first phase author's profile when
`config.json` has no `claude`. A manager tool whose ability is not granted
is not offered at all. `max_turns` counts manager runs; the run using the
last turn still answers its requests.

What each ability changes at run time:

- `add_context`: the manager's `accord_manager_reply` may rewrite an item
  (`manager_summary`; the agent's own words stay as `original`), set its
  `order`, and `merges` duplicates into it: the user then sees one item,
  and one answer reaches every merged question.
- `answer_from_record`: `accord_manager_answer` answers an agent's
  question citing records; without it the question goes to the user.
- `digest`: `accord_manager_note` is offered, and a digest run starts when
  each phase finishes.
- `guide`: `accord_manager_guide` posts guidance working agents see on
  check-in.
- `rule_disputes`: a check or verify may escalate to `{consult: manager}`;
  the manager rules with `accord_answer_consult`.
- `approve_interfaces` / `approve_phases`: `accord_manager_approve` gives
  that approval instead of the user.

## Questions, tickets and the inbox

How agents and the user meet at run time (no plan field needed beyond
`questions`, `talk_to` and `max_interface_requests`):

- An agent asks with `accord_ask_question` (to the user), `accord_consult`
  (to a phase its `talk_to` names) or `accord_request_interface`. Each
  question is a ticket with `blocks`: `result` (default), `objective`,
  `phase`, `part` (with `part`: a named piece of its work) or `nothing`.
  An agent that cannot go on calls `accord_park`; it resumes with the
  answer. `nothing` holds nothing: not readiness, not completion.
- With a non-thin manager, agents may ask it first with
  `accord_ask_manager`; the user's app sees every open item, ordered
  result first, with `accord_questions` (fields `blocking`, `from`,
  `inbox.original`, `inbox.manager_summary`, `inbox.merged`,
  `inbox.order`) and answers with `accord_answer_question` (`option_key`,
  `text`, or typed `value`).
- An interface request is answered with option key `add`, `add_and_save`
  (when offered), `answer` (with `value`, or the text parsed as JSON for
  non-string types) or `decline`. A value answered directly reaches the
  asker as `inputs.<supplying phase>.<field>`.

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
| `planning` | research, design, breakdown | design (independent), breakdown | user |

In `full` and `standard`, implement may consult design, and disputes at
implement and verify go to the design phase's architect before the user
(`on_no_accord: [{consult: design}, ask_human]`). All get the thin manager.

Their YAML is the best starting point: copy one to `config/plans/` under a
new name (or the same name to replace the built-in) and edit it.
