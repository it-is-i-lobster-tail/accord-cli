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

Built-in plans `full`, `standard`, `quick` and `planning` are compiled into the service; a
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
    skills: [house-style]   # names under config/skills (each must exist)
    network: false
  challenger:
    profile: [codex-high, claude-high]
  researcher: {profile: claude-high, network: true}
  planner: {profile: claude-high}
  implementer: {profile: [codex-high, claude-high]}
  reviewer: {profile: [codex-high, claude-high]}
  integrator: {profile: claude-high}
  tester: {profile: [codex-high, claude-high]}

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
| `verify` | evidence per criterion and an accepted final report | – | no evidence is recorded; `acceptance: evidence` is invalid |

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
# Fragment: the kinds and phases of a plan (agents, name and the rest omitted).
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

### Data passed between phases

Phases exchange structured, typed data. Nothing is handed on as free prose
alone: every phase result is a record whose fields have declared types, the
service validates them when the result is submitted, and a result that does
not match is refused with the path of each problem.

```yaml
# Fragment: two phases of a plan (the other fields omitted).
phases:
  - id: threats
    kind: threat-model
    agent: security
    outputs:                       # fields the author must submit, besides what the kind produces
      risk_level:   {type: enum, values: [low, medium, high, critical]}
      breaking:     {type: bool}
      entry_points: {type: list, of: file-path, max_items: 50}
      tracker:      {type: url, required: false}
      notes:        {type: text, required: false}
  - id: implement
    kind: implement
    agent: implementer
    inputs: [objective, criteria, design, threats.risk_level, threats.entry_points]
    outputs:
      migration_needed: {type: bool}
      pr:               {type: pr, required: false}
```

| type | value | checked |
|---|---|---|
| `bool`, `int`, `float` | JSON boolean / number | `min`, `max` |
| `str` | one line | `max_len`, `pattern` |
| `text` | Markdown | `max_len` |
| `enum` | one of `values` | membership |
| `url` | absolute `http`/`https` URL | parses; no credentials in it |
| `file-path` | path inside the repository | relative, no `..`; `exists: true` also checks the worktree |
| `repo-name` | `owner/name` | pattern |
| `branch-name` | Git branch | valid ref name |
| `worktree-name` | Accord worktree | name rule |
| `commit` | commit id | hex; exists in the repository |
| `pr` | `{repo, number, url, title?, state?, head?, base?}` | field types above; `state` one of open, closed, merged |
| `list` | array `of` one type | `min_items`, `max_items` |
| `object` | `fields` of the types above | each field |

- Every field is required unless `required: false`. A constraint on a type
  it does not apply to is invalid; `enum` needs `values`, `list` needs `of`
  (a type name or a declaration), `object` needs `fields`; declarations nest
  at most 8 deep.
- Exact rules: `str` has no line breaks; `int` accepts integral numbers
  (`3.0`); `pattern` uses Rust `regex` syntax, must match the whole value,
  and is at most 512 bytes and size-limited when compiled; `url` has a host
  and no user or password; `file-path` is non-empty, not absolute (no
  leading `/` or `\`, no drive letter), has no `..` component and no NUL;
  `repo-name` is `owner/name` (owner `[A-Za-z0-9-]`, at most 39, not
  starting with `-`; name `[A-Za-z0-9._-]`, at most 100, not `.`/`..`);
  `branch-name` follows `git check-ref-format --branch` and is not `HEAD`;
  `commit` is 7–64 hex digits in either case; in `pr`, `number` ≥ 1 and
  `head`/`base` are branch names. `exists: true` and commit existence are
  checked by the engine against the repository.
- **Built-in fields.** Each built-in kind already publishes typed fields that
  the service fills in itself and agents cannot forge: `implement` gives per
  task `branch` (branch-name), `worktree` (worktree-name), `base` and `head`
  (commit) and `files` (list of file-path). An empty list means no changes
  between base and head. A null value means Git could not provide a UTF-8
  list for that exact pair, including older records without these pins.
  `integrate` gives `branch`,
  `head` and `merged` (list of commit); `verify` gives per criterion `result`
  (enum pass/fail), the observed `command` (str) and its `exit_code` (int).
  Each optional observation is published as `null` when unknown. Manual
  checks can therefore publish a result with both fields set to `null`. `research`,
  `design` and `breakdown` give their brief, baseline and task records
  (`brief` {summary, body}, `baseline` {round, sections}, `tasks` list of
  {id, title, criteria, deps}). A custom `document` kind gives `title`,
  `summary` and `body` (its declared outputs are the document's `data`); a
  `changes` kind gives the implement fields. `outputs` adds fields to these;
  it cannot redefine them. The grouping names `tasks` for implementation
  and custom changes, and `criteria` for verification, are reserved.
  Declared outputs are submitted once per author
  submission: per task for implement and `changes` kinds, else per phase.
- **`inputs`** lists what a phase receives: a built-in item (`objective`,
  `criteria`, `decisions`, `findings`, `answers`, `evidence`), a phase id
  (everything that phase published) or `<phase id>.<field>`. It replaces
  `handoff`, which is still read as a synonym (giving both is invalid).
  Missing: the default set for the kind plus everything earlier custom
  phases published plus every typed field earlier phases published
  (declared and built in). Independent verifiers omit breakdown, implementation and task-scoped outputs by default. Use `inputs: [$defaults, implement.head]` to retain the defaults and grant a single implementation field. A checker uses its own `check.inputs`. A plan that names a phase or field that does not
  exist, or one from a later phase, is invalid; any earlier phase may be
  named, whatever its kind. In the resolved plan the list is normalised:
  entries naming skipped phases, a field whose whole phase is listed, and
  repeats are dropped.
- Agents receive inputs as a JSON object with the declared types beside the
  rendered text, and fetch them with `accord_checkin`. They submit outputs
  as the `data` argument of their submit tool.
- Conditions elsewhere in the plan (`human.when`, below) can test output
  fields.

### Implementation and review handoff

New implementation and review jobs store a version 1 manifest in
`job.input.task_handoff`. It records the phase, role, plan decision, skill
revision, task and criterion revisions, upstream field paths, dependencies
and observed commits. The launch prompt describes these sources briefly.
`accord_checkin` returns the same manifest and the selected values in
`inputs`. For a changed source, read the captured revision with
`accord_record` and `history: true`.

`task_handoff_status` lists changed dependencies, new fields, missing values
and updates since the captured cursor. Answers, tickets, rulings and manager
guidance refresh at check-in. A user override replaces the earlier answer
and retains its provenance in the question history. A pending field holds up
only the requesting job when the request blocks its result.

The engine rejects verdicts on changed review inputs. The next eligible
attempt receives refreshed references. A sibling task publishing into the
same record leaves this review valid when its own submission is unchanged.
For jobs queued before this manifest existed, `legacy: true` indicates that
the engine reconstructed the other references from the current board. The
original task revision and review commit still apply.

### Verification handoff pilot

New verification jobs store a version 1 snapshot in
`job.input.verification_handoff`. The verifier prompt prints that snapshot.
Check-in returns the saved job input plus `verification_handoff_status`, which
compares its revision with the current verification key. The snapshot pins the
resolved verify phase ID, candidate revision and commit, environment key, and
each active criterion's ID, revision, required flag and check level. Read
criterion text from the check-in record at the matching ID and revision. An
edited or removed criterion can leave the old text unavailable on check-in.
For an edited criterion, call `accord_record` with `id` set to the source ID
and `history: true`, then match the source revision in `revisions`.

The existing verification key covers the candidate ID and commit, resolved
verify phase, active criterion revisions, and environment. Changes to these
dependencies retire the prior receipt and its phase approval. Partial evidence
and title edits retain the same key. The snapshot supplements the existing job
input. A running pre-pilot job continues with its original input. Skipped and
custom phases still follow the plan's input rules. Objective text, answers
and earlier phases' typed values remain live context outside this snapshot.

The verifier prompt prints the snapshot once. New jobs take each criterion
revision from its snapshot entry. The older `criterion_revisions` map is
read only for jobs without a snapshot. Removing that map lowered the
two-criterion regression fixture’s serialized job input from 1,067 bytes to
991 bytes, including 607 bytes for the snapshot.

### Who a phase may talk to

Agents do not talk to each other freely. A phase states which other phases
its agents may consult and when; a consultation is a recorded question to
that phase's author agent, answered in that agent's own session, and the
answer is recorded and handed back as typed data.

```yaml
# Fragment: the phases of a plan (agents, name and the rest omitted).
phases:
  - id: design
    kind: design
    agent: architect
    talk_to:
      - {phase: research, when: anytime, max: 2}      # the architect may ask the researcher
      - {human: true, when: anytime}                  # and the user
  - id: implement
    kind: implement
    agent: implementer
    check:
      agent: reviewer
      max_rounds: 3
      on_no_accord: [{consult: design}, ask_human]    # tried in order
    talk_to:
      - {phase: design, when: anytime, max: 3}
  - id: verify
    kind: verify
    agent: tester
    max_correction_rounds: 2
    on_no_accord: [{consult: design}, ask_human]      # implementer and tester cannot agree
```

- `talk_to` entries: `phase` (a phase of this plan) or `human: true`; `when`
  is `anytime` (the agent may ask while it works) or `no_accord` (only as an
  escalation step); `max` bounds consultations of that target per objective.
  No `talk_to`: the phase may ask the user if `questions` allows it and
  nobody else. `questions: forbidden` equals having no `human` entry.
  Precedence: a `human` entry decides on its own (it overrides
  `defaults.questions`; with `when: no_accord` the agents may not ask while
  they work); without one, `questions` decides. A `human` entry together
  with the phase's own `questions: forbidden` is invalid. `talk_to` and
  `{consult: …}` may only name earlier phases (only they have a session and
  a result to answer from), never the phase itself; each target at most
  once; `max` ≥ 1, omitted = no bound from the plan. The phase id `manager`
  is reserved.
- **Asking.** The agent calls `accord_consult {phase, question, context}`;
  the tool is offered only for the targets its phase allows. The asker's job
  waits. The consulted agent gets a `consult` job in a read-only checkout
  with the question, both sides' positions and its own phase's inputs, and
  answers with `accord_answer_consult {answer, ruling?, data?}`.
- **The consulted agent has its own rules.** While answering it may consult
  onward or ask the user, exactly as its own phase's `talk_to` allows; the
  original asker keeps waiting. A chain cannot revisit a phase already on it
  and is at most three consultations deep (`MAX_CONSULT_DEPTH`): a fourth
  consultation in the same chain is not made; its question goes to the user
  instead (the consultation reads `redirected`).
- **No accord.** `on_no_accord` is an ordered list of steps: `{consult:
  <phase>}`, `ask_human`, `accept`, `fail`. A single value is a one-step
  list. On `consult`, the consulted agent rules: *side with the author*,
  *side with the checker*, or *guidance for both*; the ruling is recorded as
  a decision, handed to both sides, and one more round runs. If that round
  still ends without accord, the next step applies. A list that runs out
  ends in `ask_human`. Nothing may follow `ask_human`, `accept` or `fail`;
  a phase is consulted at most once per chain; `{consult: manager}` needs
  an enabled manager with `rule_disputes`. A single terminal value is still
  written (and stored) as a plain string.
- A consultation never approves anything. Approvals still come only from
  the checker the plan names, from the user, or from the service when the
  plan has no check; a ruling cannot override a failing check.
- A step that names a phase that was skipped for this objective is passed
  over.
- Every consultation, answer and ruling is on the board with who asked, who
  answered and what was decided.

### Asking for a new interface

The plan is not assumed to be complete. An agent that needs data the plan
does not hand it can ask for the plan to be extended; only the user can
agree.

- Any agent may call `accord_request_interface` with what it is missing:
  the phase that should supply it, a field name, its type (one of the types
  above), why it is needed, and what it would do without it. It may instead
  ask for a `talk_to` entry (leave to consult a phase it cannot reach).
- When the plan already grants access, the tool returns `already_available`
  without opening a question. For `availability: published`, `paths` lists
  every location in check-in and `path` gives the first. For `not_published`
  the field has no value yet. For `consultation`, `next` explains how to
  use the existing permission.
- The service turns the request into a concrete, validated change to the
  plan — an `outputs` field on the supplying phase and an `inputs` entry on
  the asking phase, or a `talk_to` entry — and raises a question showing
  that change as a YAML diff. A request that cannot be made valid (unknown
  phase, a later phase supplying an earlier one, a name already taken with
  another type) is refused back to the agent with the reason, and the user
  is not asked.
- The user answers one of these options (the question's option keys):
  - `add` — *Add for this objective*: the resolved plan of this objective
    is amended; the plan file is untouched.
  - `add_and_save` — *Add and save to the plan*: as above, and the plan
    file is changed and committed in the configuration repository, so later
    objectives have the interface too. Offered only when the file can be
    amended. Later saves compare the amended file against its saved commit.
    This objective keeps using the skill contents it originally approved.
  - `answer` — *Answer directly*: the user supplies the value once
    (`value`, JSON of the requested type, or the answer text); no plan
    change.
  - `decline` — *Decline*, with optional text handed to the agent.
- When the supplying phase has already finished, its agent gets a short
  `supply` job in its own session to publish just the new field, validated
  like any output; the phase is not redone and its approvals stand. When it
  has not finished, the field simply becomes part of its required output.
- The asking job waits for the outcome and then continues with the data, or
  with the user's answer, or with the refusal.
- Requests per phase are bounded (`max_interface_requests`, default 3 per
  objective, settable in `defaults`; 0 turns the tool off for that phase).
  Repeating a declined request is refused.
- A field request adds the `outputs` field on the supplier unless it
  already publishes that name with the same type (constraints and
  descriptions aside), and an `inputs` entry on the asker only when the
  asker lists its inputs explicitly (the default set already carries every
  earlier typed field). A `talk_to` request for a target the asker can
  already reach changes nothing when the existing entry has `when:
  anytime` (whatever `when` and `max` the request asks for) or the same
  `when`; asking for `when: anytime` where the plan has only `when:
  no_accord` is refused (that is a change to make in the plan). A request
  that changes nothing is answered "already available" without asking the
  user. A `talk_to` request may give `max` (≥ 1), the bound the new entry
  gets.
- "Save to the plan" edits the file in place (comments and layout kept)
  when its layout allows, else rewrites it from the amended plan, which
  loses comments; the user sees which. If the file has changed so that the
  change no longer applies or validates, only *Add for this objective* and
  the other answers are offered.
- Agents never edit plans. Every request, the diff shown, the answer and any
  commit it produced are on the board and in the configuration history.

Decisions the engine made where the above is silent:

- A refused `data` or request is the tool error code `validation` with
  every problem and its path (`data.<field>`, `request.<field>`); nothing is
  recorded.
- Published values are one `published` record per phase; adding a supplied
  field writes a new revision of it and never touches the phase's result.
- Without an `inputs` list, a `verify` phase gets nothing from breakdown or
  implement phases (or other per-task phases): the tester keeps fresh eyes,
  as before typed data.
- Every phase skipped for the objective adds a note to the inputs, whether
  or not something was expected from it.
- Whether the supplier "has finished" is decided when the user answers,
  not when the question was raised.
- "Save to the plan" commits as the user, with a message naming the
  objective, the asking phase and its agent.
- A `talk_to` request without `target` asks to reach `from_phase`.
- A value answered directly is checked against the requested field (a
  mismatch is refused with code `validation` and nothing is recorded).
  Without `value`, the answer text is the value for string-like types and
  is parsed as JSON for the others; `value` alone implies `answer`. The CLI
  takes `accord answer <q> --option answer --value <json>` (or `--text`).
  The asking agent reads the value as `inputs.<supplying phase>.<field>`.
- The bound counts requests that reached the user (not refusals or
  "already available" answers); only the user, the coordinator and the
  asking phase's own jobs see the outcomes.

### When a human is needed

Any phase can say when the user must be involved:

```yaml
# Fragment: the human block of one phase.
human:
  approve: when                 # never | always | when
  when:                         # any match
    - difficulty: [large]
    - output: {risk_level: [high, critical]}
    - output: {breaking: true}
    - rounds_over: 2            # the check needed more than two rounds
    - consulted: true           # the phase needed a consultation or a ruling
```

`human.approve: true|false` is read as `always|never`. `approve: when`
needs at least one condition, and conditions are invalid with any other
value. Within one `output` condition every listed field must match (any of
a list of values); `output` may only test declared scalar outputs of the
same phase (not `text`, `pr`, `list`, `object`), with values checked
against the field; with per-task outputs a condition matches when any task
matches. `rounds_over` needs a check or a correction loop; `consulted` only
takes `true`. Together with
`ask_human` steps in `on_no_accord`, `on_attempts_exhausted` and `human`
entries in `talk_to`, this is the whole of when a person is pulled in; the
selector's `confirm` and plan `acceptance: user` cover the start and the end.

### Manager

Every objective has a manager: the single point of contact between the user
and the working agents. By default it is a thin layer whose job is
human-in-the-loop communication. A plan can widen its role.

```yaml
# Fragment: the manager block of a plan; this is what a plan gets when it says nothing.
manager:                        # optional
  # agent: <name>               # an entry of `agents`; omitted = the built-in default agent
  can: []                       # thin. Widen with any of the abilities below
  max_turns: 200                # bound on manager model runs per objective
```

**Thin manager (default)**

- *The user asks.* `accord_ask_manager` / `accord ask <objective> "…"` puts
  a question or a status request to the manager. It reads the board
  (records, jobs, evidence, findings, open requests, history) and answers,
  stating what the answer is based on. No working agent is interrupted.
- *An agent needs the human.* Questions to the user, `ask_human` steps,
  approvals a phase requires, acceptance and interface requests all go to
  the manager's inbox and are passed to the user as they are, grouped by
  what they block. `accord_questions` shows that inbox.
- *The user answers.* The answer is routed to every agent waiting on it, as
  typed data.
- Passing items on and routing answers is done by the service and needs no
  model run; the thin manager uses a model for user questions and dynamic skill selection.

**Widening the role** — `can` lists abilities, each off unless named:

| ability | the manager may |
|---|---|
| `add_context` | rewrite items for the user with what is blocked, what was tried, options and consequences; merge duplicates and order them. The original request stays attached. |
| `answer_from_record` | answer an agent itself when a recorded decision, user answer, criterion or plan rule already settles the question. The answer cites the record and is marked as the manager's; the agent or the user can insist on the human. |
| `digest` | write a status report when each phase finishes, without being asked. |
| `guide` | send non-binding guidance to a working agent (recorded; the agent may disagree and ask the human). |
| `rule_disputes` | be named in `on_no_accord` as `{consult: manager}` and rule like a consulted phase. |
| `approve_interfaces` | agree an interface request for the current objective. Saving it to the plan file still needs the user. |
| `approve_phases: [ids]` | give the approval that `human` requires on the listed phases. |

**Never, whatever the plan says.** The manager cannot override a failing
check, accept an exception, add, change or remove a criterion, accept the
objective, change or save a plan, re-plan, record evidence, stand in for the
checker a plan names, or write to a repository. Those stay with the user,
the checker, or the service. A plan that asks for more is invalid.

**Agents are not blocked.** Asking no longer stops an agent:

- A request to the human (or a consultation, or an interface request)
  returns a ticket at once. The agent says what the answer blocks: nothing,
  part of its work (named), or its result.
- The agent keeps working on everything the answer does not block. Answers
  that arrive meanwhile are delivered by `accord_checkin`.
- If the agent finishes with a ticket still open that blocks its result, it
  parks (`accord_park`, with what it has done): the attempt ends as
  *waiting*, costs no attempt budget, and the job resumes in the same
  session when the answer arrives. Other jobs of the objective run on.
- If nothing blocks the result, the agent submits normally. Check
  [late answers](#late-answers) against the submitted work.

**Operation**

- When it runs a model, the manager is a worker like the others (profile by
  difficulty, tools, skills, instructions from the plan), with one
  persistent session per objective, a read-only view of the repository and
  its own reserved slot, so it never competes with working agents.
- If the manager cannot run (failed, out of turns, no profile), items for
  the user still reach the user unedited, and `accord_ask_manager` says so
  and returns the board status instead. Nothing waits on the manager.
- `manager: {enabled: false}` turns it off: requests go straight to the
  user and there is nobody to ask for a report. A disabled manager takes no
  other settings.
- The built-in default manager agent runs on profile `claude` when
  `config.json` has it, else on the profile of the plan's first phase
  author, so it can always run; `max_turns` defaults to 200.
  `approve_phases` must name phases of the plan; an ability may be listed
  once. A refused ability is named in the problem
  (`manager ability "replan" is refused: …`).
- A manager tool whose ability the plan does not grant is not offered:
  calling it is `unknown_tool`, as for any tool outside an identity's
  set.
- Everything the manager says, forwards, merges, answers or approves is
  recorded with the ability it used.

**Decisions where this document was silent** (recorded when tickets,
consultations and the manager were built):

- `blocks` defaults to `result`. `accord_ask_question` still accepts the
  older `blocks: [record ids]` list, read as `result`.
- `blocks: nothing` holds nothing: the item stays in the inbox, but it
  is not a readiness gap, does not keep the objective in `waiting_input`
  and does not delay the acceptance question or completion.
- A consultation chain counts the phases that asked: a request whose chain
  would hold more than `MAX_CONSULT_DEPTH` (3) phases goes to the user as a
  question instead (the consultation reads `redirected`), and its ticket is
  that question.
- Each ruled dispute adds exactly one round to the bound that ran out
  (design, breakdown, review cycles, document rounds, verify corrections).
  A `{consult: …}` step naming a phase absent from the objective is passed
  over; a dispute the manager cannot rule after all (its run failed or it
  is out of turns) is marked `redirected` and the next step runs.
- One `manage` job runs at a time per objective; its `accord_manager_reply`
  answers the requests the job was created for, and requests that arrive
  meanwhile go to the next run. `max_turns` counts the manager's attempts;
  the run that uses the last turn still answers its own requests, and a
  retry past `max_turns` never starts.
  The manager does not run for a completed, cancelled, failed or paused
  objective: `accord_ask_manager` then fails at once with the board status.
- An inbox item starts a manager run only when an ability lets it act on
  that item (`add_context` on any; `answer_from_record` on agents'
  questions; `approve_phases` on approvals of listed phases;
  `approve_interfaces` on interface requests). A question an agent insisted
  on is for the user: only `add_context` applies to it.
- `answer_from_record` may cite a decision record, a question the user (not
  the manager) answered, a criterion, or a plan rule written
  `plan:<phase id>`. The user may answer a question the manager answered or
  approved. The user's answer replaces it. Workers see the current question
  revision, answer origin, selected option and any citations. The
  `overrode_manager` flag identifies a user replacement.
- `approve_phases` approves only the exact result asked about: the
  question's subject must still be one of the phase's current approval
  subjects.
- `guide` with `finding` opens a blocking finding: routed to the phase
  (interface route) or, for a task, as a code finding.
- `accord_questions` keeps every existing field (the question record's
  data, `objective_id`, `objective_title`) and adds `blocking` (`what`:
  result, objective, phase, part or nothing; `part`; `job`), `from` (for
  agents' requests: the plan's `agent` name, `phase`, `job`, `job_kind`)
  and `inbox` (`blocks` = `blocking.what`; `original`; `manager_summary`;
  `merged`; `order`). It is ordered by `blocking.what` (result first)
  across objectives too, then by objective and inbox order. The record's
  own `blocks` (record ids) is the older field, kept for compatibility.
- With `add_context`, the manager can merge duplicate ordinary questions
  with identical titles, context and options. While the main question is open, the inbox
  lists the duplicates under it. One answer reaches all their agents.
  Each escalation stays in the inbox for its own decision, including
  phase approvals, acceptance and interface requests.

### Late answers

Suppose a planner asks “Split export by format?” with `blocks: nothing`.
The plan can reach its checker before the user answers. The answer is
recorded, but Accord does not detect a contradiction, open a finding or
rerun the planner automatically. Compare the decision with the submitted
plan and report any conflict while the objective is active.

- The owner or a full client can use `accord_report_finding`. For a design
  conflict, run `accord finding open --objective ID --route interface --title "Export design conflicts with the answer"`.
  Replace `ID` with the objective ID. The default severity is blocking.
  A [repository viewer](ARCHITECTURE.md#bearer-permissions) can read the
  answer within its checkout but cannot file the finding.
- A manager with `guide` can call `accord_manager_guide` with
  `{"phase":"design","text":"The baseline contradicts the brief.","finding":true}`.
  Name a phase or a task. Without `finding: true` the call only sends guidance.

The [planner fixture](../crates/accord-engine/tests/answers.rs) checks that
the planner runs once. The [finding](../crates/accord-engine/tests/findings.rs)
and [manager](../crates/accord-engine/tests/manager.rs) fixtures cover the
two ways to flag a design conflict.

### Acceptance

| value | the objective completes when |
|---|---|
| `evidence` | the current candidate has an accepted final verification report and every required criterion has current passing evidence or an accepted exception |
| `user` | all phases are done and the user accepts the result (a question) |
| `none` | all phases are done |

A plan that includes `verify` always requires the tester to submit
`accord_complete_verification` (`verify.complete`), including when the list of
required criteria is empty. The service validates any declared outputs against
the verification checkout. The accepted report belongs to that candidate,
commit, verification definition and set of active criterion revisions. Changes
invalidate it. A retry can reuse current evidence and submit only the missing
report. Exhaustion follows the normal job failure policy. Approval conditions
are evaluated against the accepted outputs. An exception cannot waive the
final report.

Agents can never remove a criterion or accept an exception, in any plan.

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

### Agents, tools and skills

- An agent's Accord tools come from the phase kind and its role (author or
  checker) and cannot be widened by a plan.
- The provider determines the [inherited environment](ARCHITECTURE.md#worker-environment).
  For example, only Claude inherits `ANTHROPIC_API_KEY` from the service.
- `tools` (agent level, plus phase level and `check.tools`) add provider
  tools: for Claude Code they are appended to the allowed-tools list; for
  Codex, which has no per-tool allowlist, they are stated in the prompt and
  `network` selects the sandbox network setting.
- `tools_deny` removes tools the role would otherwise get.
- `skills` come from Accord or installed apps; a missing skill is a
  validation error. Each skill's `SKILL.md` is delivered to the agent with
  its instructions from the configuration commit recorded for the plan.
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
agent; a profile does not exist; `integrate` or `verify` lacks a source of code changes;
`breakdown` lacks `implement` outside a planning-only final phase; phases are out of kind order (research, design,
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
| `planning` | research, design, breakdown | design (independent), breakdown | user |

In `full` and `standard`, implement may consult design (`talk_to`, max 3)
and disputes at implement (check) and verify (corrections) go to the
design phase first: `on_no_accord: [{consult: design}, ask_human]`; in
`full` the design phase may consult research (max 2). `quick` has neither.
None names a `manager`, so each gets the thin default manager.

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
| `accord plan init\|list\|show\|validate\|preview\|save\|delete` | the plan tools above (`preview [name] [--file F]`: a saved plan, or an unsaved file) |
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
private sign-in link with a temporary editor credential in its `#fragment`.
The page moves the credential to session storage and clears the address
bar. Run `accord ui --open` to open a new link in the browser. It expires
after at most one hour and becomes invalid on daemon restart.
The editor shares the MCP listener by default. To move the editor, see
[Changing the editor port](OPERATIONS.md#changing-the-editor-port).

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
- **Local tools** shows whether the service can find Claude Code, Codex
  and Hermes. It also checks sign-in and lists models by Hermes provider.
  Choose **Check again** to repeat the search.
- It reads and writes through the same validated operations as the tools, so
  the editor cannot save what a tool would refuse.
- Access: loopback only, the user token (sent as a bearer header, never in a
  URL that is logged or stored), same Host and Origin checks as the MCP
  endpoint. No external assets: it works offline.
- It edits configuration only. Objectives are still driven from the apps.
