import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("beta", ROOT / "scripts/beta.py")
beta = importlib.util.module_from_spec(spec)
spec.loader.exec_module(beta)


class BetaTests(unittest.TestCase):
    def test_channel_and_numeric_order(self):
        for old, base, expected in [
            ("0.1.0-alpha.1", "0.1.0", "0.1.0-beta.1"),
            ("0.1.0-beta.9", "0.1.0", "0.1.0-beta.10"),
            ("0.9.0-beta.2", "0.10.0", "0.10.0-beta.1"),
        ]:
            self.assertEqual(beta.next_version(old, base), expected)

    def test_never_replace_stable_or_downgrade(self):
        for old in ["0.1.0", "0.1.1-beta.1", "unexpected"]:
            with self.assertRaises(ValueError):
                beta.next_version(old, "0.1.0")

    def test_binary_formula(self):
        with patch.object(beta, "TEMPLATE", ROOT / beta.TEMPLATE):
            args = ("0.1.0-beta.2", "b" * 64)
            result = beta.render(*args)
            url = f"{beta.REPO}/releases/download/v0.1.0-beta.2/accord-macos-arm64.tar.gz"
            self.assertIn(url, result)
            self.assertIn(f'sha256 "{args[1]}"', result)
            self.assertIn('libexec.install "accord", "accordd"', result)
            self.assertNotRegex(result.lower(), r"cargo|rust|llvm|:build")
            self.assertEqual(beta.render(*args, local=True),
                             result.replace(url, beta.ASSET.resolve().as_uri()))

    def test_reject_invalid_pin(self):
        for version, digest in [("0.1.0", "b" * 64), ("0.1.0-beta.2", "bad")]:
            with self.assertRaises(ValueError):
                beta.render(version, digest)
