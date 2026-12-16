import importlib.util
from pathlib import Path
import unittest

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

    def test_formula_pin(self):
        template = (ROOT / beta.FORMULA).read_text()
        args = ("a" * 40, "0.1.0-beta.2", "b" * 64)
        result = beta.render(template, *args)
        for value in args:
            self.assertIn(value, result)
        self.assertEqual(beta.render(result, *args), result)
        with self.assertRaises(ValueError):
            beta.render(template + template, *args)
