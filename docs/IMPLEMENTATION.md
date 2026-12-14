# Production readiness implementation record

The working tree started from [PR #1](https://github.com/it-is-i-lobster-tail/accord-cli/pull/1)
at `3f2e625` plus the existing local edits. This record covers local
development evidence. The proposed merge revision still needs CI and the
release candidate still needs the [release checks](READINESS.md).

## What changed

| Area | Behavior available for review | Regression evidence |
|---|---|---|
| Completion | A merge records its own outcome. A missing build is skipped. Legacy rows cannot claim a build from a blank command. Current receipts and plan requirements determine verification. | Engine check-ins, board snapshots, coordinator, quick, standard and full scripted flows |
| Trust | CLI-only local grants bind the checkout, Git directory and common directory. Admission, claim, setup, reporting, recovery and managed checkout reuse recheck identity. Storage policy is independent of authorization. | Real Git trace before a grant and after revocation, changed Git identity, linked worktrees, stale attempts, Linux mount classification |
| Credentials | Named MCP credentials grant user MCP capabilities and support individual rotation and revocation. Editor links use an in-memory session that lasts at most one hour. | Concurrent clients, independent revocation across a restart, credential exclusion from backups, editor token rejected by MCP, expiry bounds and reauthentication |
| Worker separation | Worker MCP registration, terminal operations and manager abilities share one contract. Provider identity survives renaming and configuration changes. Provider environment variables are filtered by adapter. | Fresh and resumed scripted clients, historical checker identity, worker tool parity, provider limits and manager capacity |
| Manager | Explicit questions have distinct tickets. Important events expose IDs and signals. Filtered pages retain the underlying cursor and require explicit acknowledgement. | Concurrent questions, exhausted turns, superseded signals, replay, wrong consumer scope and a real Codex session with scripted workers |
| Recovery | History backups copy indexed and verified blobs. An offline checkpoint additionally captures portable settings, committed plan history and eligible task and integration changes. Restore uses a separate approved checkout and starts paused. | Distinct staged and unstaged edits, binary files, unpushed work, a partially resolved merge, new tokens and a parked task resumed exactly once. Incomplete snapshots, conflicting branches and uncertain attempts were refused. |
| Evidence access | Workers can use their objective's uploads, typed artifact references and attempt logs. A digest in ordinary text cannot grant access. Reads verify stored checksums. | Cross-objective digest in a criterion, corrupted and indirect blobs, oversized uploads, backup and retry |
| Clients and hosts | Local stdio setup for Claude, Codex and Hermes, Windows-to-WSL argument generation, diagnostics, optional user services and foreground operation | CLI, MCP, real client smoke tests, service manager fixtures and local packaging |
| Distribution | Native package recipes, cask generation, APT metadata, source archive and lockfile inventory. The release validator requires a single revision and matching evidence across the matrix. | Package extraction and local installs, reproducibility checks, synthetic rejection tests. No public distribution occurred. |

## Test boundaries

- The locked workspace passed 897 tests on macOS 27 ARM64 and 900
  on Debian 12 ARM64 in Docker. Both runs passed client revocation
  and editor session checks and reported zero failures.
  Each ignored one documentation example. Cargo counts opt-in checks
  that return early as passes. Paid model calls were disabled.
  Two processes competing to save separate projects preserved both
  entries with independent commits and a clean checkout on both systems.
- Formatting, all-target Clippy with warnings denied, debug and release
  builds, workflow lint, shell lint and six packaging tests passed.
  The incomplete release evidence template was correctly rejected.
- The macOS rehearsal used Apple Silicon on macOS 27.2.1. An isolated
  LaunchAgent with an unused label started, retained its live instance on
  a missing or non-executable replacement, restarted on reinstall and unregistered
  without deleting the temporary database. A test wrapper passed a missing
  plist to the real `launchctl bootstrap` once after unloading the agent.
  Accord restored the original bytes and started a new healthy instance.
  This did not exercise an actual login or sleep cycle.
- Three rounds of 24 temporary macOS homes ran up to three cold starts at
  once. Median startup through authenticated status ranged from 761 to
  1,144 ms. The final package took a median 791 ms. The slowest start in
  any round took 2,404 ms. Median shutdown was about 4.6 ms. Scheduling
  was disabled. Concurrent builds affected the timing.
- The macOS payload received 300 objective submissions in 50 groups
  of six with a shared request ID per group. It created 50 objectives,
  replayed 250 receipts and replayed all 50 once more after a forced
  shutdown. This targeted check used the scheduler-disabled service.
- A separate four-minute probe with an idle scheduler issued 65 editor
  sessions and confirmed the oldest was evicted. The next 720 reads
  had a median latency of 85 ms and a 95th percentile of 204 ms. The
  nine samples showed 22 open descriptors and 190,736 bytes of data
  each. Resident memory rose from 14,176 to 14,640 KiB. This sample
  cannot establish long-term resource behavior.
- Both Playwright profiles passed 305 checks using installed Chrome.
  Release recovery replayed one objective and the original receipt after
  a lost response and restore.
- A single Codex 0.165.0 app-server session listed 47 tools, recovered a
  scripted manager's answer and pending question across a daemon restart,
  replayed the same ticket and acknowledged the missed events. Tool
  discovery attempted before startup needed a client refresh. The Codex
  app-server also discovered both optional skills in a fresh profile.
  Skill selection and use by a live model remain untested. Claude
  Code 2.1.335 passed the local HTTP handshake. Fresh Claude Code and
  Hermes processes connected to the extracted stdio bridge on both sides
  of a restart. Hermes used its installed Python environment with an
  isolated configuration. The three clients also connected concurrently
  on each side of a restart while the Codex thread stayed open.
  These checks did not invoke paid models.
- A local macOS package extracted successfully and both payload hashes
  matched the release binaries. A disposable Homebrew tap loaded the
  cask and verified the download. Compiling the source snapshot in a
  fresh directory with cached dependencies produced byte-identical
  binaries and passed recovery. No system-wide installation was made.
- Containers passed direct package and APT installation on Debian 12 and
  13 and Ubuntu 24.04 and 26.04 on ARM64 and emulated x86-64. The x86-64
  binaries were cross-compiled on Debian ARM64 and packaged on emulated
  Debian 12. The test verified paired status, removal, reinstall and
  preservation of the local database and token. A disposable key signed
  the local indexes. Ubuntu 26.04 under emulation required staging the
  fixture files individually after nested tar extraction failed. Neither
  installer needed modification.
- On both Debian 12 architectures the package rehearsal preserved a grant
  through upgrade from a local build to a test-signed build of the same
  upstream version, downgrade and removal. The two-architecture APT
  rehearsal verified both signed indexes and refused altered metadata or
  a missing architecture. Each of the eight Linux images installed from
  that index. An unprivileged account on each image verified separation
  of client and editor access, client revocation, refusal before trust,
  explicit grant, objective creation, backup, artifact integrity, a new
  owner token on restore and the original receipt without duplication.
  Uninstall preserved its state. The Debian 12 systemd 252 user unit
  validator accepted a generated unit with spaces, a percent sign and
  a dollar sign in the data path. Login activation remains untested.
- Strict dependency inventory accounted for 269 Cargo lockfile entries
  and three browser dependencies. The initial offline scan lacked 26
  declarations. Fetching the missing locked crates in an isolated cache
  resolved those gaps. Cargo Audit 0.23.0 reported no matches against
  1,641 RustSec advisories at database revision `9af89d8d`. The npm audit
  for the browser test lockfile also reported zero matches. Repeat these
  time-sensitive checks on the candidate and review license obligations.

## Maintenance impact

The editor now uses the same plan rules as the service. The Rust files in
`crates/accord-ui/src` fell from 5,317 to 3,330 lines. Worker capabilities
share one contract, both process test suites resolve their binaries through
one helper, and the browser suites share profile selection. New trust,
recovery, service, packaging and test work increased the overall tree.
The [release checks](READINESS.md) remain the basis for qualification.

## Defects found during qualification

Early runs found missing fixture grants, an incorrect error for a non-Git
path, a response framing issue on a large rejected request and manager
starvation across objectives. The scheduler now reserves one extra slot
and uses ordinary capacity for additional managers. A macOS comparison
of worker state also caught a previous worker exiting normally after its
report. The test now waits for the gated writer to be the only running
job before comparing both snapshots. It still verifies every worker's
attempt number and status across both manager requests.

The first parked-task restore failed at the next provider launch because
the archived fingerprint included old local settings. Explicit owner
resume can now adopt new launch settings after matching the historical
provider family, provider, profile, model and effort. A mismatch keeps
the restored objective paused. Replaying resume and answer produced
exactly one additional attempt on the original job.

## What prevents a production claim

- Repeat validation against a clean, reviewed revision. Use the same
  candidate artifact hashes throughout. The local tree includes earlier
  work and has not been published.
- Qualify every installation route on the 18 required environments.
  Containers and emulation cannot stand in for native lifecycle tests
  or real Windows 11 WSL 2. Include guest selection, mounted Windows
  storage rejection, shutdown, restart, login and sleep or wake.
- Validate clean installs, previous-version upgrades and recovery after
  rollback. Require a real signing chain, notarization and stapling on
  macOS, signed Debian manifests and APT metadata, channel ownership,
  provenance and release notes. Confirm a working private reporting
  route before publication. See [security reporting](../SECURITY.md).
- Exercise the actual provider accounts under approved spending limits,
  including fresh and resumed worker access, independent review, billing,
  full workflows, app reconnects and private proactive delivery where
  supported. Verify on-demand fallback everywhere. Test the GUI clients
  independently of the installed command-line clients.
- Run long-duration load, backup and restore drills with representative
  data sizes. Review unsupported checkout states, permission boundaries,
  resource growth, dependency advisories and the operator procedures.

See [operations](OPERATIONS.md), [known gaps](GAPS.md) and
[packaging and qualification](../packaging/README.md) for the remaining
procedures and evidence requirements.
