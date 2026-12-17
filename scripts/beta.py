"""Render the Apple Silicon tap for a checked staging commit."""
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
from string import Template

ASSET = Path("dist/accord-macos-arm64.tar.gz")
TEMPLATE = Path("packaging/accord.rb.in")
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


def render(version, digest, local=False):
    if not re.fullmatch(VERSION + r"-beta\.[1-9]\d*", version):
        raise ValueError("invalid beta version")
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("invalid archive checksum")
    url = ASSET.resolve().as_uri() if local else f"{REPO}/releases/download/v{version}/{ASSET.name}"
    return Template(TEMPLATE.read_text()).substitute(url=url, version=version, digest=digest)


def release_version():
    sha = os.environ["GITHUB_SHA"]
    if git("rev-parse", "HEAD") != sha:
        sys.exit("checkout does not match staging revision")
    live = git("show", f"origin/staging:{FORMULA}")
    current, = re.findall(r'^  version "([^"]+)"$', live, re.M)
    base, = re.findall(r'^version = "([^"]+)"$', Path("Cargo.toml").read_text(), re.M)
    version = next_version(current, base)
    tags = git("tag", "--points-at", sha, "--list", "v*-beta.*").splitlines()
    if tags:
        tag, = tags
        if tag not in (f"v{current}", f"v{version}"):
            sys.exit("existing tag conflicts with the live beta")
        version = tag[1:]
    return live, current, version


def main():
    live, current, version = release_version()
    if sys.argv[1:] == ["--version"]:
        print(version)
        return
    digest = hashlib.sha256(ASSET.read_bytes()).hexdigest()
    formula = render(version, digest)
    if version == current and formula.strip() != live:
        sys.exit("published formula changed for this revision")
    FORMULA.write_text(formula)
    ASSET.with_name("local.rb").write_text(render(version, digest, local=True))
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"version={version}", file=output)
        print(f"archive={digest}", file=output)
        print(f"formula={hashlib.sha256(FORMULA.read_bytes()).hexdigest()}", file=output)


if __name__ == "__main__":
    main()
