# Packaging Accord

One build produces the `accord` client and its sibling `accordd` daemon from the same workspace and lockfile. The package stages both files, checks their native executable headers and runs each with `--version`. Building does not install the tools or start a service.

| Target | Formats | Executables | Stable links |
| --- | --- | --- | --- |
| `aarch64-apple-darwin` | macOS installer, Homebrew cask | `/usr/local/libexec/accord/{accord,accordd}` | `/usr/local/bin/{accord,accordd}` |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | Debian package, APT repository | `/usr/lib/accord/{accord,accordd}` | `/usr/bin/{accord,accordd}` |

The same Debian artifacts serve native Linux and WSL 2. Build on the oldest supported Debian base for each architecture. The packaging step uses `dpkg-shlibdeps` to calculate runtime library dependencies from the binaries. The system needs Git at runtime. On macOS, use the Apple Silicon SDK and deployment target for the oldest supported macOS version. The support and release matrix lives in [READINESS.md](../docs/READINESS.md).

## Build a local artifact

Use Python 3.9 or later, Git, the pinned Rust toolchain and the native packaging tools. On macOS these include `pkgbuild` from the developer tools. On Debian install build essentials, `dpkg-dev`, Cargo's native build prerequisites and the Rust toolchain. The destination directory must be new.

```sh
python3 packaging/package.py build --target aarch64-apple-darwin --out dist/macos
python3 packaging/package.py build --target aarch64-unknown-linux-gnu --out dist/arm64
python3 packaging/package.py build --target x86_64-unknown-linux-gnu --out dist/amd64
```

Run each command on its matching OS and architecture. The default does a fresh `cargo build --release --locked` in an isolated target directory. Pass `--bin-dir target/release` to package a specific already-tested pair. The packager executes those files, so that directory must come from a trusted build. The binary manifest records the packaged bytes after any signing step, version, target, stable paths, lockfile digest and package digest. A shared version string alone cannot establish the source revision of prebuilt executables.

Local artifacts carry `-local.pkg` or Debian's `~local1` suffix. The locally generated `Casks/accord.rb` uses the absolute file URL of that exact unsigned installer. For release distribution the generated cask uses the operator-supplied HTTPS URL and pins the final stapled package digest. Use the cask from a tap you control. A native installer and its cask manage the same files and receipt.

Inspect a package without installation using `pkgutil --expand-full PACKAGE.pkg EMPTY_PATH` or `dpkg-deb --contents PACKAGE.deb` and `dpkg-deb --extract PACKAGE.deb EMPTY_PATH`. Compare each extracted executable with `manifest.json`. Run the actual extracted executables under their libexec directory. Absolute public symlinks refer to their final installed locations.

See the [local Homebrew formula rehearsal](HOMEBREW.md) for testing a local build with a private tap. For Windows 11 use the [WSL 2 host and guest checks](../docs/WSL.md) after installing the Linux package.

## Signed release artifacts

Use a controlled release checkout or independently verified build outputs. Supply signing identity selectors, a notary keychain profile name, and a concrete versioned package URL to the release runner. Keep signing key material in the runner's keychain or GPG agent. Package and channel generation write local artifacts. Publication is a separate owner action.

```sh
python3 packaging/package.py build --release --target aarch64-apple-darwin \
  --app-identity "$APPLICATION_IDENTITY" --installer-identity "$INSTALLER_IDENTITY" \
  --notary-profile "$NOTARY_PROFILE" --package-url "$VERSIONED_PKG_HTTPS_URL" \
  --out dist/release-macos
```

The macOS release step signs both executables with hardened runtime and trusted timestamps, verifies each signature, signs the installer, submits it to the notary service, and staples and validates the accepted result. It then writes the manifest and cask. An absent identity, rejected submission or verification failure prevents completion.

```sh
python3 packaging/package.py build --release --target x86_64-unknown-linux-gnu \
  --maintainer "$MAINTAINER" --gpg-key "$PACKAGE_SIGNER_FINGERPRINT" --out dist/release-amd64
```

Repeat on ARM64 with `--target aarch64-unknown-linux-gnu`. Debian release artifacts carry an armored detached signature over their manifest. For direct downloads, verify `manifest.json.asc` with `gpgv` and an independently provisioned public keyring, then compare the downloaded package's SHA-256 to the signed manifest.

## APT metadata

```sh
python3 packaging/package.py apt --packages dist/local-debs --out dist/local-apt
python3 packaging/package.py apt --release --packages dist/release-debs --out dist/release-apt \
  --public-keyring "$AUTHORIZED_PACKAGE_SIGNERS" --gpg-key "$APT_SIGNER_FINGERPRINT"
```

Stage each architecture's artifacts and signed manifest together in its own directory under the input root. A release requires both architectures and verifies package digests against the signed manifests. The result contains `pool/`, per-architecture `Packages` and `Packages.gz`, and a `dists/stable/Release` with index sizes and SHA-256s. Release mode signs both `InRelease` and `Release.gpg`. Distribute the channel's public key independently and use a repository-specific `Signed-By` keyring in the APT source. Local-mode metadata is unsigned and intended for inspection.

## Build from source

```sh
python3 packaging/package.py source --ref HEAD --out dist/source
```

The source archive contains the files for the specified Git commit, with `Cargo.lock`, a single versioned directory, and a manifest identifying the full commit and SHA-256. Use a reviewed commit containing this recipe for distribution. Uncommitted edits are excluded. From an extracted source tree, use the native `build` command above to produce the same install layout. You can also build and run both executables directly.

```sh
cargo build --release --locked -p accord -p accordd --bins
target/release/accord --version
target/release/accordd --version
```

`SOURCE_DATE_EPOCH` fixes the packaging timestamp. Its default is the current commit time or the archived lockfile mtime when building from a source tarball. With the same input bytes and tool versions, the Debian archive, source archive and APT indexes can be compared byte for byte. macOS `pkgbuild` records wall-clock and filesystem metadata in its outer XAR container. Compare the extracted executables, Payload, BOM and PackageInfo across unsigned local builds. Record each final package's actual digest. Signed packages also carry release-specific signatures and timestamps.

## Qualify one release candidate

Choose one full Git commit and its workspace version. Create a private evidence directory and initialize its pending qualification record. The command refuses to overwrite a file.

```sh
python3 packaging/evidence.py init --revision "$REVISION" --version "$VERSION" qualification.json
python3 packaging/evidence.py check --revision "$REVISION" qualification.json
```

Keep the record, candidate artifacts, generated package manifests and redacted transcripts together. File references use relative paths and lowercase SHA-256 digests. Copy in the actual final macOS installer, AMD64 and ARM64 Debian packages, and Git source archive. Each artifact entry also references its `manifest.json` with its own digest. Direct and channel installations of a package must produce the two binary digests in its manifest. Every source route uses the same source tarball, whose embedded Git commit is checked. Record the binary hashes from each source build.

1. Fill each route from its observed clean installation. Record the revision, artifact digest, CLI and daemon versions and hashes, runner identifier, real OS version and architecture (`arm64` or `amd64`). `system` is `macos`, `linux` or `wsl2`. `distribution` is `macos`, `ubuntu` or `debian`. Use `runner_kind` of `physical`, `virtual_machine` or `wsl2_guest`. For WSL capture `Windows 11`, the host build, numeric `wsl_generation` of `2`, WSL version and kernel. Exercise the named distro, Linux storage, Windows mounts and linked Git metadata, then shut down WSL from Windows and restart it.
2. For each successful observation, enter `status` of `pass`, a transcript path and its SHA-256. Capture the environment, exact commands, the revision and artifact used, observed result, exit codes and any relevant record IDs in the transcript. Include the previous and candidate versions for update and rollback. Compare user data before and after uninstall. Multiple checks can cite the same transcript when it records each observation.
3. Record revision-specific signing evidence for every artifact. Include the build provenance, signatures, notarization, stapling, cask digest and signed APT metadata as applicable. Exercise Claude, Codex and Hermes through their actual local harness. Record the version, transport, open-session reconnect, private manager reply to the right session, and status/questions fallback. After probing proactive delivery, set `proactive` to `true` and add a passing `proactive_correct_session` check, or set it to `false` and add a passing `verified_polling_fallback` check with the observed capability evidence.
4. Record quick, standard and full exercises with real Claude and Codex workers. For the single-worker quick plan, run separate cases per provider and record the owner's acceptance without claiming an omitted verification. For standard and full, include independent review and explicit final verification. Document spending limits, billing, observed commits, accepted report IDs and human decisions. Keep credentials, private prompts and provider tokens out of transcripts.

Run `check` with the independently selected revision. It validates the 54 route records, packaged manifests, digests and required observations. A reviewer must inspect whether the transcripts support those observations. The checker never runs agents, performs purchases or approves a release. Keep the remaining production and recovery rehearsals in [READINESS.md](../docs/READINESS.md) with the review.

## Dependency and license inventory

From the candidate checkout, run `python3.11 packaging/inventory.py --out inventory.json`. The report includes every package in `Cargo.lock`, available license declarations from locked offline Cargo metadata, and every browser dependency with its declared license and integrity from `package-lock.json`. It includes the hashes of both lockfiles. The local cache may lack packages for other compilation targets. `gaps` names missing declarations, and `metadata_errors` records failed probes. Use `--require-complete` to exit unsuccessfully after writing a partial report. Review the license files and distribution obligations before release.

Run the validator's synthetic fixture tests with `python3 -B -m unittest discover -s packaging -p 'test_*.py'`.

For an offline Debian package-manager rehearsal, run `sh packaging/rehearse-debian.sh --disposable-container PREVIEW.deb [NEW_OUTPUT_DIR]` as root in a fresh Debian 12 Docker container started with `--rm --network none`. Provide the checkout, its trusted local-mode preview for the container CPU, Python 3, Git, `dpkg-dev`, GnuPG and the package's runtime dependencies. Keep the container's system directories and keyrings isolated from the host. The script signs a release-mode package with a temporary test key, verifies its manifest, upgrades from the preview, downgrades, removes the package and checks the original user grant bytes after each operation. The optional output directory retains the rehearsal package, its manifest, detached signature and test public key for offline APT tests. Only production signing and clean target runs qualify release artifacts.
