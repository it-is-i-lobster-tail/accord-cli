# Accord

## What is it?

Accord coordinates Claude Code and Codex on your Mac. Give it a goal in a
Git repository, and it can have one agent plan the work, another make the
changes, and a third review them against your requirements.

For a first look, choose `planning` to get research, a reviewed design,
and a task list without changing your code.
You can follow the work from your terminal or connect through Claude Code,
Codex, or Hermes.

## How to install

The public beta runs on **Apple Silicon Macs** with [Homebrew](https://brew.sh/)
and Apple's Command Line Tools. It comes prebuilt, so you don't need Rust or LLVM.

Paste these commands into Terminal. Use the full package name during the beta
because `brew install accord` can install an unrelated app.

```sh
brew tap it-is-i-lobster-tail/accord https://github.com/it-is-i-lobster-tail/accord-cli
brew install it-is-i-lobster-tail/accord/accord
```

Open the editor, then print setup instructions for your AI app.

```sh
accord ui --open
accord connect
```

Opening the editor starts a background service that runs at login.
For the default plan, install and sign in to both Claude Code and Codex
so each can review the other's work. Try a throwaway repository first.
Agents can edit files and incur charges on your accounts.

[Approve a repository](docs/GUIDE.md#approve-a-repository) · [Upgrade or uninstall](packaging/HOMEBREW.md#upgrades-and-removal) · [Full guide](docs/GUIDE.md) · [Security](SECURITY.md)
