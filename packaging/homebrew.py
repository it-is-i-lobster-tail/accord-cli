#!/usr/bin/env python3
"""Generate an Apple Silicon binary formula for a private local Homebrew tap."""
import argparse
import gzip
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

import package


def build(args, out):
    if (platform.system(), platform.machine()) != ("Darwin", "arm64"):
        package.fail("run on an Apple Silicon Mac to validate the native binaries")
    if args.revision < 0:
        package.fail("--revision must be nonnegative")
    ver = package.version((package.ROOT / "Cargo.toml").read_text())
    stamp = package.epoch()
    archive = out / f"accord-{ver}-r{args.revision}-macos-arm64-local.tar.gz"
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp, archive.open("xb") as dest:
        with gzip.GzipFile(filename="", fileobj=dest, mode="wb", mtime=stamp) as gz:
            with tarfile.open(fileobj=gz, mode="w|", format=tarfile.USTAR_FORMAT) as tar:
                for name in package.TOOLS:
                    source = args.bin_dir / name
                    if source.is_symlink() or not source.is_file() or not os.access(source, os.X_OK):
                        package.fail(f"expected a regular executable: {source}")
                    binary = Path(tmp) / name
                    shutil.copyfile(source, binary)
                    binary.chmod(0o755)
                    package.validate_binary(binary, "aarch64-apple-darwin", ver)
                    entry = tarfile.TarInfo(f"accord-{ver}/{name}")
                    entry.mode, entry.mtime, entry.size = 0o755, stamp, binary.stat().st_size
                    with binary.open("rb") as stream:
                        tar.addfile(entry, stream)

    url = (args.out.absolute() / archive.name).as_uri()
    revision = f"  revision {args.revision}\n" if args.revision else ""
    formula = out / "Formula/accord.rb"
    formula.parent.mkdir()
    formula.write_text(f'''class Accord < Formula
  desc "Local orchestration CLI and daemon"
  homepage "https://github.com/it-is-i-lobster-tail/accord-cli"
  url '{url}'
  version "{ver}"
  sha256 "{package.sha(archive)}"
  license "MIT"
{revision}
  depends_on arch: :arm64
  depends_on :macos

  def install
    libexec.install "accord", "accordd"
    bin.install_symlink libexec/"accord", libexec/"accordd"
  end

  test do
    ENV["HOME"] = testpath.to_s
    ENV["ACCORD_HOME"] = (testpath/"accord-home").to_s
    ENV.prepend_path "PATH", bin
    %w[accord accordd].each do |name|
      assert_equal (libexec/name).realpath, (bin/name).realpath
      assert_equal "#{{name}} #{{version}}", shell_output("#{{name}} --version").strip
    end
    system bin/"accord", "config", "validate"
  end
end
''')


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--bin-dir", type=Path, required=True, help="directory with one matching native build of accord and accordd")
    cli.add_argument("--out", type=Path, required=True, help="new permanent directory for the formula and archive")
    cli.add_argument("--revision", type=int, default=0, help="Homebrew revision for this workspace version (default: 0)")
    args = cli.parse_args()
    package.output(args.out, lambda out: build(args, out))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit(f"accord homebrew: {exc}")
