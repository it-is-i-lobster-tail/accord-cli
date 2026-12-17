# Accord

Public beta for Apple Silicon Macs with [Homebrew](https://brew.sh/).

## How to install

```sh
brew tap it-is-i-lobster-tail/accord https://github.com/it-is-i-lobster-tail/accord-cli
brew install it-is-i-lobster-tail/accord/accord
```

## Verify

```sh
accord status
```

## Open the web UI

```sh
accord ui --open
```

## Grant access to each repository

You **must grant access separately** for each repository Accord can work in.
Only grant access if you trust the code in that checkout.

```sh
cd my_git_repo
accord trust grant .
```

## Add to Claude Code

```sh
claude mcp add accord --scope user -- /opt/homebrew/bin/accord mcp
```

## Add to Codex

```sh
codex mcp add accord -- /opt/homebrew/bin/accord mcp
```

> Restart Codex or Claude Code after adding Accord.

[Full guide](docs/GUIDE.md) · [Upgrade or uninstall](packaging/HOMEBREW.md#upgrades-and-removal) · [Security](SECURITY.md)
