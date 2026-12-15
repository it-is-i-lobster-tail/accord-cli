"""Exercise the local Homebrew bundle without installing anything."""
import os
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.parse import unquote, urlsplit

import homebrew
import package


class LocalFormulaTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.bin = self.root / "paired binaries"
        self.bin.mkdir()
        self.version = package.version((package.ROOT / "Cargo.toml").read_text())
        self.arm_header = bytes.fromhex("cffaedfe0c000001") + bytes(56)
        for name in package.TOOLS:
            path = self.bin / name
            path.write_bytes(self.arm_header + name.encode())
            path.chmod(0o755)

    def generate(self, out, *, revision="3", system="Darwin", machine="arm64", daemon_version=None):
        def run(argv):
            path, flag = argv
            self.assertEqual(flag, "--version")
            self.assertIn(path.name, package.TOOLS)
            self.assertEqual(path.read_bytes(), (self.bin / path.name).read_bytes())
            version = daemon_version if path.name == "accordd" else None
            return f"{path.name} {version or self.version}"

        args = ["homebrew.py", "--bin-dir", str(self.bin), "--out", str(out), "--revision", revision]
        with patch.object(sys, "argv", args), patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "60"}), \
                patch("platform.system", return_value=system), patch("platform.machine", return_value=machine), \
                patch.object(package, "run", side_effect=run):
            homebrew.main()

    def test_bundle_keeps_binaries_versions_and_special_path_literal(self):
        out = self.root / "output with 'quote' #hash %percent #{text} 日本語"
        self.generate(out)
        formula = (out / "Formula/accord.rb").read_text()
        archive, = out.glob("*.tar.gz")
        self.assertIn(f'  sha256 "{package.sha(archive)}"\n', formula)
        self.assertIn(f'  version "{self.version}"\n', formula)
        self.assertIn("  revision 3\n", formula)
        url_line, = (line.strip() for line in formula.splitlines() if line.strip().startswith("url "))
        quoted = url_line.removeprefix("url ")
        self.assertIn(quoted[0], "'\"")
        self.assertEqual(quoted[0], quoted[-1])
        url = urlsplit(quoted[1:-1])
        self.assertEqual((url.scheme, url.netloc, url.query, url.fragment), ("file", "", "", ""))
        self.assertEqual(Path(unquote(url.path)), archive)
        self.assertNotIn("#{text}", quoted)
        self.assertNotIn("日本語", quoted)
        with tarfile.open(archive, "r:gz") as bundle:
            self.assertEqual(bundle.getnames(), [f"accord-{self.version}/{name}" for name in package.TOOLS])
            for entry, name in zip(bundle, package.TOOLS):
                self.assertTrue(entry.isfile())
                self.assertEqual(entry.mode, 0o755)
                self.assertEqual(bundle.extractfile(entry).read(), (self.bin / name).read_bytes())
        second = self.root / "second"
        self.generate(second)
        self.assertEqual(archive.read_bytes(), (second / archive.name).read_bytes())

    def test_refuses_wrong_host_architecture_and_mismatched_binaries(self):
        out = self.root / "output"
        for system, machine in (("Linux", "arm64"), ("Darwin", "x86_64")):
            with self.subTest(system=system, machine=machine):
                with self.assertRaisesRegex(ValueError, "Apple Silicon"):
                    self.generate(out, system=system, machine=machine)
                self.assertFalse(out.exists())
        with self.assertRaisesRegex(ValueError, "accordd.*expected version"):
            self.generate(out, daemon_version="0.0.0")
        self.assertFalse(out.exists())
        # Keep both filenames, but switch the daemon's Mach-O header to x86-64.
        daemon = self.bin / "accordd"
        daemon.write_bytes(bytes.fromhex("cffaedfe07000001") + bytes(56))
        with self.assertRaisesRegex(ValueError, "accordd:.*aarch64-apple-darwin"):
            self.generate(out)
        self.assertFalse(out.exists())
        daemon.unlink()
        with self.assertRaisesRegex(ValueError, "regular executable.*accordd"):
            self.generate(out)
        self.assertFalse(out.exists())
        daemon.symlink_to(self.bin / "accord")
        with self.assertRaisesRegex(ValueError, "regular executable.*accordd"):
            self.generate(out)
        self.assertFalse(out.exists())

    def test_existing_output_and_user_fixtures_are_preserved(self):
        out = self.root / "output"
        out.mkdir()
        owner = out / "owner data"
        owner.write_text("keep all bytes")
        box = self.root / "accord home"
        box.mkdir()
        home = box / "user.token"
        home.write_text("keep the owner grant")
        with patch.dict(os.environ, {"ACCORD_HOME": str(box), "HOME": str(box)}):
            with self.assertRaisesRegex(ValueError, "output already exists"):
                self.generate(out)
            self.generate(self.root / "generated")
        self.assertEqual(list(out.iterdir()), [owner])
        self.assertEqual(owner.read_text(), "keep all bytes")
        self.assertEqual(list(box.iterdir()), [home])
        self.assertEqual(home.read_text(), "keep the owner grant")


if __name__ == "__main__":
    unittest.main()
