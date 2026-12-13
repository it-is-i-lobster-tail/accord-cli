# Known gaps

The design asks that any unavailable route be recorded as a gap. This file is
that record. Everything here is unproven or missing, not merely untidy.

## Milestone 1 — app experience

| route | status |
|---|---|
| Claude Desktop / Claude Code on macOS via local stdio MCP (`accord mcp`) | Implemented. Protocol exercised by automated tests against a live daemon; **not run inside the actual app**. |
| Apps that take a loopback URL (`accord mcp --http`) | Implemented and tested at the HTTP level; not run inside an app. |
| ChatGPT desktop | **Gap.** Needs a public HTTPS MCP URL, so the user must run a tunnel in front of `accord mcp --http`. ChatGPT connectors may accept only OAuth or no auth, in which case the static bearer token is unusable there. Unverified. |
| Claude iOS / ChatGPT iOS | **Gap.** Same remote-URL requirement as above; unverified. |
| Real Claude Code worker | Adapter flags checked against `claude --help` (2.1.x) and exercised by one opt-in live test (`ACCORD_LIVE_CLAUDE=1`: new session with schema output, then resume). No full objective has been run with real workers. |
| Real Codex worker | **Gap.** Codex CLI was not available with credentials. CLI flags were read from `codex exec --help` (0.177.x), but config-key value syntax and the JSONL event field layout are from memory and marked `UNVERIFIED` in `internal/provider/codex.go`. `codex exec resume` may not honour sandbox/working-directory flags. |

## Platform

- **launchd**: plist generation is unit-tested; `accord service install` /
  `uninstall` / `status` have only been cross-compiled, never run on a Mac.
- **Socket peer check on macOS** (`LOCAL_PEERCRED`) is compiled but never run.
- **Sleep/wake**: implemented as a wall-clock-gap heuristic in the scheduler
  and unit-tested with an injected clock; not tested against a real sleeping Mac.

## Behaviour

- **Role restrictions on Codex** rely on its sandbox mode plus prompt rules;
  Codex has no per-command shell allowlist. Claude gets explicit allow/deny
  tool rules.
- **Reviewers run with write access to a disposable checkout** so they can
  build and test; anything they change is discarded.
- **Artifact retention** prunes only unreferenced artifacts. Worker logs stay
  referenced by their attempts, so `retention.artifact_days` rarely deletes
  anything yet.
- **Assignment tokens** are derived (HMAC of the assignment ID under a
  per-workspace secret) rather than rotated. Workers never receive them: the
  executor reports on a worker's behalf.
- **Artifacts** travel base64 inside one JSON message: ~64 MiB cap, no streaming.
- **`config.json`** can add or replace providers, profiles and roles but not
  delete a default one.
