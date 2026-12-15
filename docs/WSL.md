# Windows 11 WSL 2 acceptance smoke

Run the host script from Windows PowerShell 5.1 or PowerShell 7 on a Windows 11 x86-64 machine. Select one existing x86-64 Ubuntu 24.04 or 26.04 distribution per invocation. Use a test account with Git, Python 3.11 or later, `findmnt`, and matching `accord` and `accordd` installed under `/usr/local/bin` or `/usr/bin`. The guest needs its standard WSL 2 kernel identifier, a Linux home on ext4, XFS or Btrfs, and read/write access to the Windows temporary directory through a Windows filesystem mount.

```powershell
wsl.exe --list --verbose
.\scripts\check-wsl.ps1 -Distro 'Ubuntu-24.04' -UbuntuVersion 24.04 -EvidencePath .\wsl-2404.json
.\scripts\check-wsl.ps1 -Distro 'Ubuntu-26.04' -UbuntuVersion 26.04 -EvidencePath .\wsl-2604.json
```

Substitute the exact registered distro names. Use a new evidence filename each time. The harness records the Windows build, WSL version and generation, guest kernel and architecture, Git version and installed binary digests. It creates synthetic repositories and private Accord state. All daemon starts use loopback and `--no-scheduler`.

For candidate checks add `-ManifestPath .\manifest.json` with the verified amd64 package manifest. The host compares both installed binary digests and versions after the smoke and again after any guest restart. A mismatch fails the run. Verify the package itself against a separately trusted digest **before installation**. The post-run comparison only establishes which build was exercised.

The guest refuses a repository on the mounted Windows drive, then refuses a Linux checkout whose Git metadata lives on that drive. It verifies that an unapproved creation request makes zero Git calls on the Linux project, observes Git after a local grant, restarts its private daemon and replays the same creation request against the retained objective. Revocation must then block a fresh request before Git runs. The harness cleans up the temporary Windows and Linux fixtures. It never installs a service or edits a user project.

## Verify a custom Windows mount

If the distro already mounts the Windows drive holding `%TEMP%` at another location, provide that guest mount point. For example, append `-GuestWindowsMount '/windows/c'` to the command. The harness checks the mount type, target and a shared run marker before testing the refusal. A nondefault automount root also counts when the fixture already resides there. `custom_windows_mount_refused` appears only when the refusal was observed through a verified nondefault mount. The harness does not mount or reconfigure drives.

## Restart a disposable distro

A named distro termination stops **every process in that distro**. Use a dedicated disposable distro. In that guest, explicitly mark it for this rehearsal using the same Linux account the host script will invoke.

```sh
(umask 077; set -C; printf '%s\n' "$WSL_DISTRO_NAME" > "$HOME/.accord-wsl-disposable")
```

Then repeat that exact name on the Windows command line.

```powershell
.\scripts\check-wsl.ps1 -Distro 'Accord-QA-2404' -UbuntuVersion 24.04 -EvidencePath .\qa-restart.json -TerminateDisposableDistro 'Accord-QA-2404'
```

The host requires the matching name and private marker, observes the distro running, terminates only that named guest, waits until it is stopped, starts it and checks the durable objective and replayed receipt again. Remove `~/.accord-wsl-disposable` after the rehearsal. Normal smoke runs leave `guest_restart` set to `not_run`.

## Use the observation

Inspect `result`, `guest_restart`, the executed checks and any `failed_stage` or cleanup failure. The output omits bearer tokens, Git traces, repository paths and usernames. A new UTF-8 JSON report remains available for a failed probe. Keep its SHA-256 and the candidate's matching binary manifests with the qualification record described in [the packaging runbook](../packaging/README.md). The observed restart covers the privately launched daemon. Login-service management, install and uninstall, update and rollback, other operating systems and paid workflows have separate release checks in [READINESS.md](READINESS.md).
