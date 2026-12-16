# Operating Accord

Accord runs under one developer account. Use a different home for each
independent installation. The CLI, service and MCP bridge must agree on
that home. Keep the service on loopback. An app connected with the owner
credential has the owner's Accord permissions.

## First start and troubleshooting

1. Install the matched client and daemon from one source. Keep Git and
   the selected provider CLIs on the service's PATH. Authenticate each
   provider in its own CLI as the same OS user. Check provider access,
   billing and disk space before starting work.
2. Run `accord --pretty doctor`. On macOS, run `accord status` to register
   and start the default background service on first use. With a custom
   home or on Linux, start `accordd` in the foreground and use
   `accord status` in a second terminal. Check the version and
   `scheduler_on` separately. A daemon started with `--no-scheduler`
   answers status requests while workers stay idle.
3. Review local configuration, hooks, setup, build commands and checkout
   identity. Run `accord trust grant /path/to/checkout` only after review.
   Use `accord doctor --repo /path/to/checkout` to check the grant without
   running Git in the project. After a move or a change of identity, stop
   work and inspect the checkout again. A new identity cannot silently
   inherit an old objective's authority.
4. For manual setup, stop any foreground daemon before installing a user
   service. Compare `accord service plist` on macOS or `accord service unit`
   on Linux with the intended executable and home. Run `accord service
   install`, `accord service status` and `accord status`. Use
   `accord service uninstall` to remove the registration. On macOS this also
   disables automatic registration until the next manual install. If the systemd
   user manager is unavailable, run `accordd` directly. Installation
   verifies that the current user can execute the daemon before changing
   a registration. If this check fails, verify the executable path and
   permissions for that user.
5. Run `accord --home DIR connect` in the same OS environment as Accord.
   Review the generated paths before using them in the harness. For Windows
   clients specify both WSL distribution and Linux user. Open the harness
   after the service starts. If tool discovery failed while the daemon was
   down, refresh the MCP connection or reopen the harness.

The default home is `~/Library/Application Support/Accord` on macOS or
`$XDG_DATA_HOME/accord` on Linux, falling back to `~/.local/share/accord`.
Keep the home private. In WSL use local Linux storage for state, backups,
checkouts and all Git metadata. The storage check accepts ext4, XFS and
Btrfs. Windows drives, their aliases and unknown filesystem types are
outside the supported set.

For a support report, run `accord doctor > accord-diagnostics.json`. The
report omits user paths, token contents, arguments, configuration values
and model output. It checks provider executable availability on the CLI
PATH only. Compare `local_tools` with **Local tools** in the editor to
spot differences between the shell and service environments. The three
flags indicate executable files, independent of login or MCP setup.
`available_disk_bytes` reports free space available to the
account on the filesystem holding the Accord home. A null value means
that the check could not safely determine available space. Check room
for managed worktrees, build outputs and backups separately. A warning
may mean the daemon has not been started yet. A failed
check exits 1. CLI usage errors exit 2. Ordinary service commands exit 3
when the service is unavailable. Review reports before sharing them.
Keep `user.token`, endpoint details, raw logs, checkpoints and source
artifacts private. Include version, environment, reproducer and expected
outcome in a private report to the maintainer.

## Sign-in and model discovery

For Claude workers, use Claude Code 2.1.257 or later. Accord supplies
instructions and skills through a private file with `--append-system-prompt-file`
and uses `--system-prompt-snapshot off` to refresh them on resume. If the
CLI rejects either [system prompt flag](https://code.claude.com/docs/en/cli-reference#system-prompt-flags),
update the `claude` binary used by the service.

If a worker cannot sign in, check the service account and the selected
[adapter's environment](ARCHITECTURE.md#worker-environment). Only Claude
inherits `ANTHROPIC_API_KEY`. Codex and scripts do not inherit it. Explicit
provider and invocation settings can still pass that key to a worker.

Opening **Local tools** or selecting **Check again** runs
`claude auth status --json` and `codex login status` for detected tools
under the service account. A timeout or unfamiliar response shows an
unknown state. No raw command output, account identifiers or credentials
are returned to the editor.

Hermes sign-in means Hermes reports at least one signed-in provider.
The editor uses the installed Hermes Python environment to query provider
status and model lists. Hermes can contact configured providers and use
its own cache. Results are informational and do not grant worker access.
If the environment is unavailable, Accord tries `hermes auth list` and
`hermes auth status` for provider status only. An unavailable list does
not imply a provider has no models.

## Changing the editor port

Save any edits before moving the editor. Run `accord ui set port 8080`
with the owner credential, then `accord ui --open` for a fresh link.
The editor moves immediately. Existing MCP clients and jobs keep running.
The service tries the preferred port and up to 999 higher ports in order,
stopping at 65535. The response includes `preferred_port` and the actual
`port`. If a live change fails, the original editor remains available.

On restart, the service retries the preference in `<data>/ui-port`.
If startup fails because the whole range is occupied, free a port or
move this file aside while the daemon is stopped to restore the shared
listener. Explicit `accordd --bind` still fixes the MCP listen address.

## Client access

Use the local stdio bridge for trusted harnesses. A harness that reads
the owner's home can act with that account's permissions. For an HTTP
integration, give each trusted app its own named bearer. Choose the
[access level](ARCHITECTURE.md#bearer-permissions) when issuing it.

1. For a viewer of one trusted checkout, run
   `accord client issue my-app --read-only --repo PATH` in the intended
   home. Omit `--repo PATH` for a global viewer. Use
   `accord client issue my-app` for full user MCP access. Choose a name
   of up to 64 lowercase ASCII letters, digits, hyphens or underscores,
   starting with a letter or digit. Keep the returned token private.
   It appears once on standard output. Put it in the client's private
   HTTP header settings. Keep secrets out of shell arguments and logs.
2. `accord client list` shows names. Reissue a name to replace its secret
   or run `accord client revoke my-app`. Subsequent requests with the old
   credential fail. Check for in-flight work separately. Removing a key
   leaves accepted jobs, other apps and the local owner's access intact.
   Restoring a checkpoint requires issuing new credentials.
3. Repeat the scope flags when rotating a viewer. Omitting `--read-only`
   grants full access. Install the replacement bearer in the app.
   Repository viewers see objectives pinned to their checkout and
   artifacts referenced by their history. Specify an objective for repository-scoped
   event reads and use `after` to page. Repository viewers cannot query
   service status. Viewers cannot acknowledge events, edit plans,
   or start work. Full-access named clients have all user MCP capabilities, including plan edits
   and starting work in trusted repositories. They cannot open editor
   sessions or issue grants through MCP. Repository trust and client
   credentials are local CLI operations. `accord connect --show-token`
   reveals the selected credential, which defaults to the owner token.
   Avoid using that output for app enrollment or diagnostics.
4. Treat the temporary link from `accord ui` as sensitive. It permits
   configuration changes and may appear in terminal history or opener
   arguments. A session expires within an hour. Restarting the daemon
   invalidates all editor sessions. Reopen the editor to sign in again.

## Manager and notifications

The harness owns remote authentication and the destination conversation.
Keep the owner token local. A conversation's consumer name controls its
position in the event log. It does not isolate one owner from another.

1. Store an opaque, stable consumer ID per harness, conversation and
   objective. Save the objective ID and the ticket from each
   `accord_ask_manager` request. Retry a pending ask by ticket. Do not
   create another question for the same request.
2. When the harness supports a background task, have it call
   `accord_events` with `consumer`, `objective_id`, `important_only: true`
   and `wait_seconds: 30`. The CLI equivalent for a single page is
   `accord events --consumer SESSION --objective ID --important --wait 30`.
   A client must repeat the read. Accord does not open a remote listener
   or deliver a message to a phone.
3. Inspect each signal's objective and record IDs. Refetch current questions,
   board or ticket before displaying a notification. Only route manager
   replies to the conversation that holds the corresponding ticket. Use
   the consumer and event sequence to deduplicate replays. Display the
   minimum useful detail on the selected surface. Keep prompts and logs
   out of notifications.
4. After successful delivery or deliberate dismissal of superseded items,
   use `accord_ack` or `accord ack --consumer SESSION --objective ID --seq N`.
   Set N to the returned `next_seq`. A page can be empty after filtering
   and still advance. Read the next page immediately if `more` is true.
   Avoid `--ack` in a relay since printing is earlier than delivery.
   A lost response can replay an unacknowledged notification.
5. On reconnect resume with the same consumer and scope. If the harness
   cannot run a background task, use `accord board ID`, `accord questions`,
   `accord activity ID` and `accord ask ID "What needs my attention?"`.
   An unavailable manager returns its reason and the board. Confirm any
   approval explicitly against the current revision.

If a `nothing` ticket receives a [late answer](PLANS.md#late-answers),
compare it with the submitted work. The job does not rerun automatically.
An owner or full client can report a conflict with `accord finding open`.
A manager with `guide` can request a finding with `finding: true`.

## Work limits and recovery

Use concurrency, attempt and timeout limits even when setting a dollar
budget. Provider totals may omit charges. At most one additional manager
can run above the service limits. Other managers use ordinary capacity.
An uncertain worker occupies capacity until reconciled. Inspect activity,
worktrees and process ownership before retrying. Stop active jobs before
revoking trust. Revocation cannot retract data already given to a worker.

If an attempt reports that it cannot verify worker ownership, recovery holds
its workspace. Stop the service and disable automatic restart. Keep the
attempt's `.interrupted` file. Confirm all workers and their descendants
have exited on the execution host. If ownership cannot be established,
reboot the host with the service disabled before proceeding. Inspect the
checkout for partial changes. With the service still stopped, move only the
reported `.pgid` file aside for diagnosis. Restart the service to reconcile
the attempt. Review failed implementation work before authorizing a retry.

Keep setup commands, environment values and worker arguments under owner
control. A trusted worker runs with the local account's permissions.
Avoid embedding credentials in objectives, plans, Git history or evidence.
Monitor disk usage of worktrees, logs and backups. Accord accepts up to
2 MiB of decoded artifact data per MCP upload, subject to the transport
request limit. Larger customer evidence needs a smaller extract. Retention
does not remove referenced attempt logs. Schedule checkpoints separately.

## Upgrade, rollback and removal

1. Record both executable versions, package source, home, foreground or
   service mode and `accord status`. Pause objectives, resolve uncertain
   attempts, stop the daemon and preserve the current executable pair.
   Create and inspect a [checkpoint](READINESS.md#recovery-rehearsal).
   Keep the old home and external project checkouts intact.
2. Use the original installation channel to replace both binaries together.
   For a direct install, verify the signed artifact and use the native
   installer. For Homebrew use the versioned cask from the chosen tap.
   For APT use the repository-specific signing key and verified version.
   For source, build the reviewed tag with the committed lockfile in a
   separate directory. Never mix installation channels for one path.
3. Check `accord --version`, `accordd --version` and `accord doctor` before
   enabling scheduling. Use a disposable home for initial checks. Restart
   the user registration if its executable changed. Verify the manager,
   pending questions, an artifact and a scripted task before live work.
4. On failure stop the new service and preserve the failed home. Restore
   the prior executable pair with the same channel. An older binary must
   never be forced to open a newer database. Use the untouched compatible
   home or restore its pre-upgrade checkpoint into a fresh home with a
   compatible release. Keep only one active writer per project.
5. To remove Accord, stop it, unregister its user service and remove the
   paired binaries using their original installation method. Remove only
   Accord's entries in the harness. Retain data, project branches,
   worktrees and checkpoints until the owner explicitly retires them.
