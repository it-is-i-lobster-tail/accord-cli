# Merge and release checks

Accord runs locally for one developer with explicitly approved repositories.
Run the automated checks on the revision proposed for merge.
Keep the Git commit, runner OS, Rust and Git versions, command exit codes and
any failed test names with the review.

Start with [Homebrew and Ubuntu on Windows 11 WSL 2](PRIORITY-RELEASE.md)
for the priority environments, prerequisites and evidence needed next.

## Release targets

These are qualification targets. The local results below cover only part
of this matrix. Windows support means Windows 11 running WSL 2.

| Environment | Versions | CPU | Configurations | Installation routes |
|---|---|---|---:|---|
| macOS | 26 and 27 | Apple Silicon | 2 | Direct package, Homebrew, source |
| Native Linux | Ubuntu 24.04 and 26.04 LTS, Debian 12 and 13 | x86-64 and ARM64 | 8 | Direct Debian package, APT, source |
| Windows 11 WSL 2 | The same four Ubuntu and Debian versions | x86-64 and ARM64 | 8 | Direct Debian package, APT, source |

Record three installation results per configuration, for 54 checks.
Verify matching CLI and daemon versions, artifact hashes, startup, trust,
scripted work, update, rollback, uninstall and data preservation. Record
the Windows host and WSL version separately. Use real WSL shutdown and
restart, Linux storage, custom Windows mounts and linked Git metadata.
Container runs provide build evidence only for their own environment.

## Automated checks

The workflow in [ci.yml](../.github/workflows/ci.yml) runs the locked workspace
on macOS and Linux. The [README](../README.md#test) gives local commands.
Playwright uses the browser from its pinned package. To use a preinstalled
Chrome for local testing, set `E2E_CHROMIUM_PATH` to its executable. Screenshots
go under `UI_SHOTS` when set. CI must use scripted workers and disposable
homes. Keep live test flags unset. CI repeats the browser checks with
`ACCORD_TEST_PROFILE=release` and records binary hashes. To reuse a fresh
workspace build in the Rust black-box suites, set `ACCORD_TEST_BIN_DIR` to
its absolute binary directory. Omit this override for standalone builds.

After building the release binaries, run
[`node scripts/check-recovery.mjs`](../scripts/check-recovery.mjs) from the
repository root. Supply `--bin-dir DIR` to test an extracted package or an
installed binary pair. CI uses the extracted payload. The script checks
editor and client credential separation, revocation, refusal before
repository approval and exclusion of credentials from backups. It then
discards the first successful creation response, uses the
request ID printed on stderr and checks the replay against the original
objective. It checks the artifact bytes and completion marker, stops the
service, then starts a copy with scheduling disabled and checks the receipt
again. The original and restored homes exist only for the test.

For the optional Codex check, install the CLI and run
[`python3 -B scripts/check-codex.py`](../scripts/check-codex.py) from the
repository root after the workspace release build. The script supplies
an isolated profile and a test worker. It checks discovery of both local
skills. One open app-server thread must
recover its ticket, inbox question, unacknowledged alerts and creation
receipt after the daemon restarts. This does not consume model turns.

| Risk | Required observation | Regression coverage |
|---|---|---|
| A repository lacks current approval | Refuse before the first Git probe on the target. Revoking a grant or replacing the checkout prevents new execution. | [Repository trust](../crates/accord-systest/tests/trust.rs) |
| A service merge runs no build | The board reports a skipped build. An explicit build result requires a command. | [Engine plans](../crates/accord-engine/tests/plans.rs) |
| A review outlives its commit | The old claim loses authority and a new review can run. | [Engine deferral](../crates/accord-engine/tests/deferral.rs) |
| A provider or skill changes | Launch settings must match the assignment. Skills come from the recorded configuration commit. | [Scheduler](../crates/accord-sched/tests/sched.rs) and [plans](../crates/accord-sched/tests/plans.rs) |
| A tester exits before the final report | Current evidence survives. A retry submits missing outputs, and a conditional human decision still blocks completion. | [Deferral](../crates/accord-engine/tests/deferral.rs), [typed outputs](../crates/accord-engine/tests/typed.rs) and [checkout checks](../crates/accord-sched/tests/sched.rs) |
| A plan edit or service restart races a save | A stale proposal fails. An interrupted save reconciles with one commit and one accepted answer. | [Plan transactions](../crates/accord-engine/tests/typed.rs) and [configuration](../crates/accord-config/tests/repo.rs) |
| A worker survives the daemon | A live process group holds its slot. Setup stops on timeout or cancellation. | [Scheduler](../crates/accord-sched/tests/sched.rs) and [process tests](../crates/accord-provider/src/process.rs) |
| A corrective merge conflicts | The retry retains its index, unresolved paths block submission, and the final commit contains both parents. | [Git worktrees](../crates/accord-worktree/tests/worktree.rs) |
| An editor has a newer draft | Form writes pause while parsing. A second skill edit remains guarded. Renaming cannot replace another plan. | [Browser](../crates/accord-ui/tests/browser/ui.test.js) and [conditional saves](../crates/accord-config/tests/repo.rs) |
| A login service collides with another file | Reject invalid labels, symlinks and unmanaged plists before calling launchctl. | [LaunchAgent tests](../crates/accord/src/launchd.rs) |

## Recovery rehearsal

There are two recovery paths. Protect either copy like the repository.
Checksums detect changes but cannot authenticate a checkpoint from a
third party. Keep a trusted copy of the digest outside the archive.
Backups may include private code, prompts, logs, Git messages and secrets
written into those files. They are not encrypted by Accord.

### Online history

Run `accord backup DIR` while the service is running. The published
directory contains `accord.sqlite3`, indexed artifact bytes and
`.accord-complete`. It requires a SQLite quick check and matching artifact
hashes. Retention ignores unmarked directories. To inspect history, copy
the snapshot to an empty private home and start
`accordd --home COPY --no-scheduler --bind 127.0.0.1:0`. Check history,
receipts and artifact bytes. Use the offline workflow for resumable work.

### Offline checkpoint

1. Pause active work and stop the service. If a login service would
   automatically restart it, unregister the service first. Confirm every
   worker has exited. Resolve any running or uncertain attempt with the
   original service before trying to checkpoint again. Keep the source.
2. Use a new directory outside the project and its Git directories. Commit
   any pending Accord configuration changes. Run the following locally,
   substituting paths. Repeat `--include` for each approved nonignored
   untracked file in a managed task or integration. Omit the option if
   there are none. Inspect a refusal before changing any data.

   ```sh
   accord --home "$OLD_HOME" checkpoint create "$SNAP" --include "$ABSOLUTE_TASK_FILE"
   accord checkpoint inspect "$SNAP"
   ```

3. Compare the printed manifest digest with a separately kept value.
   Inspection checks the sealed manifest and the complete file inventory.
   Record the old project paths, base branches, required commits and task
   tips. The checkpoint includes portable settings, the committed Accord
   configuration history, database, indexed artifacts and managed changes
   for unfinished objectives. Original project history remains an external
   prerequisite. Ignored files, disposable review and verification builds,
   owner tokens, grants, provider credentials and login service registrations
   are outside the recovery set. Settings omit provider and profile
   arguments, provider environment, verification setup and environment.
   Checkpoint creation refuses missing work, unknown ownership, partial
   exports and unsupported Git states. Keep existing worktrees with no
   recorded external base intact. Never invent the missing base.
4. Prepare a separate disposable checkout for each original repository.
   Match the recorded base branch and provide the prerequisite commits.
   Review and grant each destination in a fresh private home. Repeat
   `--project` for every mapping. The destination home may contain only
   its new grants and lock. An incomplete restore blocks daemon startup.
   Keep that directory for inspection and retry in another fresh home.

   ```sh
   accord --home "$NEW_HOME" trust grant "$NEW_CHECKOUT"
   accord --home "$NEW_HOME" checkpoint restore "$SNAP" --project "$OLD_CHECKOUT=$NEW_CHECKOUT"
   accordd --home "$NEW_HOME" --no-scheduler --bind 127.0.0.1:0
   ```

5. In a second terminal, inspect `accord --home "$NEW_HOME" status`,
   objectives, history, receipts, questions and artifact bytes. Verify
   restored task tips, staged and unstaged files, pending merges and
   selected untracked bytes. The restored token is new. Reconfigure worker
   settings and login credentials locally. Preserve provider, profile,
   family, model and effort for active assignments. Review configuration
   history and saved project paths before creating more objectives.
6. Reconcile any recovered integration edits and finish pending merges
   before a rebuild. The first rebuild retains the reconciled commit at
   `refs/accord/recovered/<commit>`. Stop the inspection daemon. Confirm
   no other writer can operate on the new checkouts, then start the new
   service normally. Each restored open objective stays paused until
   `accord --home "$NEW_HOME" objective resume ID`. Answer any parked
   question explicitly. Rehearse with scripted providers and verify the
   same task resumes once, including when an owner request is replayed.
7. Historical verification without a matching receipt remains unverified.
   Recheck the board. Upgrading a schema does not launch new verification.

See [operations](OPERATIONS.md) for diagnostics, update and rollback.

## Production gate

Use a clean account on each target, a disposable repository and explicit provider
spending limits. An incomplete cost total can include unpriced Codex work.
Use an attempt cap and check provider billing separately.

- Install, restart and uninstall the login agent under an unused label.
  Confirm that a failed bootstrap restores the previous working plist. A
  pre-existing unmarked plist requires manual ownership review.
- Sleep and wake during a running job. Verify lease extension, scheduler
  health, cancellation and recovery after a forced daemon exit with a child
  still alive. Inspect the worktree before authorizing a retry.
- Reconnect each supported app over its advertised transport after a service
  restart. Retry a lost objective-creation response with the same
  `--request-id` printed by the CLI. Verify one objective and one receipt.
- Complete quick, standard and full objectives with the real Claude and Codex
  adapters. Check provider independence, observed commits, process cleanup,
  file and network access for each role, and explicit final verification for
  every configured verification phase. Record the accepted report ID and any
  human approvals in the release evidence.

Keep release approval pending until these checks pass for the supported
deployment. See [known gaps](GAPS.md) for the limits of current evidence.

## Earlier local verification report

These results predate the explicit trust and build reporting changes. They
cover the earlier local changes based on PR #1 at `3f2e625`. Run CI on
the proposed merge commit before approval. The local runs used Rust 1.97.0.

| Check | Observed result |
|---|---|
| macOS 27.2.1, Git 2.54.0 | Formatting, Clippy with warnings denied, locked debug and release builds passed. The full workspace run with four test threads reported 837 passed, zero failures and one ignored documentation example. |
| Linux ARM64, Debian Bookworm, Git 2.39.5 | The locked debug build and offline workspace run with three test threads passed in a disposable container. Cargo reported 838 passed, zero failures and one ignored documentation example. Linux adds a test for platforms without launchctl. |
| Editor | All four Playwright 1.56.1 suites passed against both debug and release binaries, 304 checks per build. Local runs used installed Chrome. |
| Recovery | With scheduling disabled, losing stdout and retrying returned one objective. The backup contained the expected bytes. The restored service replayed the original receipt. |
| Claude Code 2.1.335 | The opt-in HTTP handshake test passed. Two fresh CLI sessions connected via the release stdio bridge, one on each side of a restart. Neither test called a model. |

An earlier parallel macOS run had eight daemon startup timeouts under load.
One additional test read manager state between the answer and worker exit.
It now waits for the manager to finish while the implementer remains active.
All nine cases passed in isolation and again during the full macOS run.
A failing baseline was not recorded for every regression. Cargo counts
opt-in tests that return early as passed. The real Claude Code handshake
ran separately. The paid research test remained disabled.

See the [implementation record](IMPLEMENTATION.md) for the subsequent
local runs and current release blockers. Use the [qualification validator](../packaging/README.md)
to track installation evidence for a single release candidate.
