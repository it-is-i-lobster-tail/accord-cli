# Writing plans

A plan is one YAML file: the phases an objective goes through, the agent for
each phase, how agreement is checked and where you are involved.

1. **Pick the phases.** Kinds run in a fixed order: research, design,
   breakdown, implement, integrate, verify. Each kind at most once.
   `integrate`, `verify` and `breakdown` need `implement`.
2. **Name the agents.** Each phase names an agent defined under `agents`.
   An agent's `profile` is one profile, a list (a deterministic pick), `ask`,
   or a map by difficulty with a `default`.
3. **Add checks.** A `check` names a second agent that must agree.
   `independent_provider: true` puts the checker on a different provider.
   When `max_rounds` rejections are used up, `on_no_accord` decides:
   `ask_human`, `fail` or `accept`.
4. **Decide your involvement.** `human.approve: true` makes you approve a
   phase's result before the next phase starts.
5. **Choose acceptance.** `evidence` needs a `verify` phase; `user` asks you;
   `none` completes when every phase is done.

Mark phases the selector may skip with `optional: true`, preview the plan at
every difficulty, then save. Every save is a commit you can roll back.
