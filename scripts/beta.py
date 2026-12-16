"""Render the Apple Silicon tap for a checked staging commit."""
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys

FORMULA = Path("Formula/accord.rb")
REPO = "https://github.com/it-is-i-lobster-tail/accord-cli"
VERSION = r"(\d+\.\d+\.\d+)"


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def next_version(current, base):
    match = re.fullmatch(VERSION + r"-(alpha|beta)\.(\d+)", current)
    if not match or not re.fullmatch(VERSION, base):
        raise ValueError("expected a prerelease tap and a stable Cargo base version")
    previous, channel, number = match.groups()
    if tuple(map(int, base.split("."))) < tuple(map(int, previous.split("."))):
        raise ValueError("refusing a beta downgrade")
    index = int(number) + 1 if base == previous and channel == "beta" else 1
    return f"{base}-beta.{index}"


def replace(text, field, value):
    result, count = re.subn(rf'^  {field} "[^"]+"$', f'  {field} "{value}"', text, flags=re.M)
    if count != 1:
        raise ValueError(f"expected exactly one {field} in formula")
    return result


def render(template, sha, version, digest):
    if not re.fullmatch("[0-9a-f]{40}", sha) or not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("invalid source revision or checksum")
    text = replace(template, "url", f"{REPO}/archive/{sha}.tar.gz")
    text = replace(text, "version", version)
    return replace(text, "sha256", digest)


def main():
    sha = os.environ["GITHUB_SHA"]
    if git("rev-parse", "HEAD") != sha:
        sys.exit("checkout does not match staging revision")
    live = git("show", f"origin/main:{FORMULA}")
    current, = re.findall(r'^  version "([^"]+)"$', live, re.M)
    base, = re.findall(r'^version = "([^"]+)"$', Path("Cargo.toml").read_text(), re.M)
    # A retry after the atomic push should only finish the GitHub release.
    version = next_version(current, base)
    if f'/archive/{sha}.tar.gz"' in live:
        version = current
    archive = subprocess.check_output([
        "curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
        f"{REPO}/archive/{sha}.tar.gz",
    ])
    digest = hashlib.sha256(archive).hexdigest()
    formula = render(FORMULA.read_text(), sha, version, digest)
    if version == current and formula.strip() != live:
        sys.exit("published formula changed for this revision")
    FORMULA.write_text(formula)
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"version={version}", file=output)
        print(f"formula={hashlib.sha256(FORMULA.read_bytes()).hexdigest()}", file=output)


if __name__ == "__main__":
    main()
