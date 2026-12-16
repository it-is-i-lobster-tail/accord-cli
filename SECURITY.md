# Security and private reports

Accord offers local alpha builds and public betas. No release has completed production
qualification. Before using the preview, review the
[operating guide](docs/OPERATIONS.md) and [known gaps](docs/GAPS.md).

## Report a concern

If GitHub shows **Report a vulnerability** under [Security](https://github.com/it-is-i-lobster-tail/accord-cli/security),
use that private form. Otherwise, use an existing private channel with the
maintainer or open an issue asking only for a private contact. Keep all
details out of public issues, pull requests and shared agent conversations.

Include the revision or package version, OS, CPU, installation route,
affected operation, expected result and actual result. Use a disposable
repository and synthetic data for a reproducer. Omit credentials, sign-in
links, logs with private content, real source files and backup archives.
Review any diagnostic output before sending it.

## Boundaries

Grant trust only after reviewing the repository and its execution settings.
Workers and project commands run with the local account's permissions.
Worktrees separate edits and provide no operating system sandbox.
Keep the service on loopback. A full-access named client can change plans and start
work in approved repositories. Protect its token like access to those
repositories. Issue read-only credentials for viewers and use `--repo PATH`
to restrict a viewer to a single trusted checkout.

For a suspected disclosure, stop further execution and preserve evidence
privately. Revoke the affected client name and restart the daemon to
invalidate editor sessions. If the owner token was exposed, stop the
daemon and replace that token before restarting. Inspect already accepted
jobs and any provider credentials separately. Revoking a client blocks
future requests and leaves prior actions in place.
