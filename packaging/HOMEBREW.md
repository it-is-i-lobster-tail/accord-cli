# Homebrew on Apple Silicon

## Public beta

The [beta formula](../Formula/accord.rb) lives in this repository.
The explicit URL lets Homebrew use `accord-cli` as a tap. Use the full
package name to avoid the unrelated Accord cask. See the
[install commands](../README.md#how-to-install).

### Migration instructions

If you installed `local/accord-tools/accord`, finish any active work and
back up your Accord data before switching. Stop a foreground daemon or run
`accord service uninstall` for a LaunchAgent. Then run
`brew uninstall --formula local/accord-tools/accord` and follow the beta
install commands. Run `accord service install` to restore the LaunchAgent.
The two taps share a Cellar name and cannot be installed side by side.

### Upgrades and removal

The upgrade from beta.1 replaces the locally built commands with prebuilt
binaries. Previously installed build tools may still be used by other
packages. To preview unused dependencies, run `brew autoremove --dry-run`.

When you open the signed-in editor, the daemon checks public GitHub releases
using curl and caches the result for an hour. A newer release appears above
Sign out. Click the notice to open its GitHub release notes in a new tab.
The editor works offline and never installs updates automatically.

Check the beta number with `brew list --versions accord`. The executables
report the base Cargo version, such as `0.1.0`. Finish active work first.

```sh
brew update
brew upgrade it-is-i-lobster-tail/accord/accord
brew test it-is-i-lobster-tail/accord/accord
```

Restart a foreground daemon or run `accord service install` to restart
an existing LaunchAgent. To remove Accord, stop the foreground daemon or
run `accord service uninstall` first, then run the following commands.
User data stays outside Homebrew.

```sh
brew uninstall it-is-i-lobster-tail/accord/accord
brew untap it-is-i-lobster-tail/accord
```

### Publishing updates

Work on `devel` and use local builds for alpha testing. A push to `devel`
runs CI without releasing anything. Promote a reviewed revision to
`staging` when it is ready for public beta testing. With a clean checkout
and a fast-forward promotion, run the following commands.

```sh
git fetch origin
git push origin refs/remotes/origin/devel:refs/heads/staging
```

Merge the latest `origin/staging` formula update into `devel` before each promotion.
Never force-push a release. Every push to `staging` runs the
[beta workflow](../.github/workflows/beta.yml). It checks macOS and Linux
and builds both executables on Apple Silicon using the locked workspace.
It checks for non-system libraries, verifies the ad hoc signatures, then
tests an upgrade and a fresh install from the same binary archive.
These betas do not carry Developer ID signatures or notarization.
The first beta for each Cargo version is `beta.1`. Later releases increment
the number in the live tap. The CLI and daemon keep the base version.

After the checks pass, the workflow tags the staging commit and attaches
`accord-macos-arm64.tar.gz` to a GitHub prerelease. It downloads the public
asset and verifies its SHA-256 before pushing a formula-only commit to
`staging`. The [template](accord.rb.in) supplies the install and test steps.
The tap update uses the built-in Actions token and does not start another
release. Keep `Formula/accord.rb` on `staging` under workflow control.

If publication fails, inspect the failed step in Actions. Re-run the failed
publish job with the original tested artifact. Never overwrite an existing
release asset or move its tag. If a published archive differs from the tested
one, investigate before promoting another revision.

### Stable releases

Reserve `prod` for the first stable promotion from `staging`. There is no
automatic promotion from beta to production.

The stable goal is `brew install accord` on a fresh Homebrew installation.
Prepare a stable tagged source release and submit a formula to
[Homebrew Core](https://docs.brew.sh/Acceptable-Formulae) once Accord meets
the [acceptance policy](https://docs.brew.sh/Package-Acceptance-Policy).
Keep using the full name until Homebrew accepts and publishes the formula.

## Private local builds

This formula installs a matching local build of `accord` and `accordd` into the current user's writable Homebrew prefix. Both binaries live together under the keg's `libexec`, with links in `bin`. The archive stays on this Mac. Installation and upgrades use Homebrew's normal keg management and require no administrator privileges.

Use an Apple Silicon Mac with working Git, Homebrew and Python 3.9 or newer. Before installing, check `brew list --formula --full-name`, `brew list --cask --full-name` and `type -a accord accordd` for an existing installation. Formulae from different taps can share a Cellar name, and the Accord installer or another package may already provide these commands. Use a separate writable prefix for a conflicting installation. Use the full tap name on each Homebrew command.

### Build and install

From the checkout, build both binaries together. Choose a permanent, new bundle directory. The generated formula records the archive's absolute file URL and SHA-256.

```sh
cargo build --locked --release -p accord -p accordd --bins
bundle="$HOME/accord-packages/0.1.0-r0"
python3 -B packaging/homebrew.py --bin-dir target/release --out "$bundle"
```

Create the local tap once. Copy its formula and install the fully qualified package.

```sh
brew tap-new local/accord-tools
tap_dir="$(brew --repo local/accord-tools)"
mkdir -p "$tap_dir/Formula"
cp "$bundle/Formula/accord.rb" "$tap_dir/Formula/accord.rb"
brew install --formula local/accord-tools/accord
brew test local/accord-tools/accord
```

The test uses a temporary home, checks both installed version strings and links, and validates the default configuration.

Run `accord status` to install and start the background service on first use.
Check the LaunchAgent with `accord service status`. Accord uses the stable
Homebrew opt path for the daemon. To run in the foreground instead, use
`accord service uninstall` to disable automatic registration, then run
`accordd`. Restore background operation with `accord service install`.

### Upgrade and uninstall

For another build of the same workspace version, rebuild the pair and increment the Homebrew revision. For a new workspace version, use the new version in the bundle directory name and start with revision zero. Keep previously generated archives in place while formulae reference them.

```sh
bundle="$HOME/accord-packages/0.1.0-r1"
python3 -B packaging/homebrew.py --bin-dir target/release --revision 1 --out "$bundle"
cp "$bundle/Formula/accord.rb" "$tap_dir/Formula/accord.rb"
brew upgrade --formula local/accord-tools/accord
brew test local/accord-tools/accord
```

Restart any running daemon with the newly installed binary after upgrading. For a LaunchAgent, run `accord service install` to restart it. Before removing the keg, stop the foreground daemon or run `accord service uninstall` if you installed the LaunchAgent. Then run `brew uninstall --formula local/accord-tools/accord`. Accord's data directory belongs to the user and lives outside the keg. The native installer and its cask are documented in the [packaging guide](README.md).

### Qualify the formula in a disposable account

Use a dedicated, idle macOS 26 or 27 Apple Silicon test account with its own writable Homebrew, working Command Line Tools, Git, Python 3.9+ and Node.js. Supply a trusted build of both binaries from this checkout. Start with Accord absent from the account and prefix. Run this separately on each macOS version you intend to qualify.

```sh
bash scripts/check-homebrew.sh --disposable-account "$PWD/target/release"
```

The script checks for conflicting installations, generates local revisions zero and one, and installs both in turn through a temporary tap. For each revision it runs `brew test` and compares the installed binary paths, version strings and SHA-256 digests with the input pair. The upgraded pair runs the [recovery rehearsal](../scripts/check-recovery.mjs) with a temporary home and the scheduler disabled. After uninstall, the script checks that a repository grant created by the first revision still matches its original digest. It then removes the test data and tap. If it cannot establish ownership of a tap or keg during cleanup, it prints the tap name and scratch directory for inspection.

Homebrew's normal platform checks and macOS execution protections apply. Homebrew required CLT 27.0 on a rehearsal machine with 26.6 installed. During a separate test-cask run, macOS blocked ad hoc binaries. Use a test image with compatible CLT and binaries that its execution policy accepts. A passing local formula run covers the unprivileged Homebrew path. Production qualification of the signed and notarized `.pkg` distributed through its cask requires its own artifacts and tests.
