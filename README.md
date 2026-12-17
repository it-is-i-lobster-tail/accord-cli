# Accord

**Accord coordinates Claude Code and Codex on your Mac so they can build,
review, and test a change together.**

Give Accord a goal and tell it what has to work. One agent can write the
code, another can challenge it, and a tester can check the result against
your requirements. Accord passes the work between them and sends problems
back for correction. You can follow progress, inspect the evidence, and
answer questions from the same conversation.

Public beta for Apple Silicon Macs with [Homebrew](https://brew.sh/).

## Choose a plan

Accord uses **`full` by default**. You can ask for any of the four built-in
plans by name in Claude Code or Codex.

| Plan | When to choose it | What happens |
| --- | --- | --- |
| **`full`** | A change spans several parts of the app, like adding team permissions. | Agents research the codebase, review a design, split the work into tasks, review each implementation, integrate the changes, and verify the result. |
| **`standard`** | A feature has a clear scope, like adding a filter to a report. | Agents review the design, implement the change as one task, get an independent code review, and test the result. |
| **`quick`** | A small fix you’ll check yourself, like correcting a label. | One agent makes the change. You review and accept it. There’s no separate review or verification phase. |
| **`planning`** | You want to understand the work before committing to it. | Agents research the problem and deliver a reviewed design and task list. They stop before writing code. |

You can also [customize plans](docs/PLANS.md) in the web UI or YAML.
Choose who does each step, who reviews it, and when to ask for your approval.

## How to install

For the default plan, install and sign in to both Claude Code and Codex.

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
