"""Verify that the three-platform report cannot silently pass broken runs."""
import json
from pathlib import Path
import runpy
import tempfile
import unittest

MODULE = runpy.run_path(str(Path(__file__).resolve().parents[1] / "report-endurance.py"))
HASHES = {"accord": "a" * 64, "accordd": "d" * 64}


def events(cycles=241):
    stop = 1000 + cycles * 60
    yield dict(at=1000, event="starting", scripted=True, binaries=HASHES, stop_at=stop)
    for n in range(cycles):
        stamp = 1000 + 60 * n
        if n and n % 120 == 0:
            yield dict(at=stamp, event="restart", forced=n % 240 == 0)
        if n % 30 == 0:
            yield dict(at=stamp, event="restored", cycle=n)
        yield dict(at=stamp, event="healthy", cycle=n, gap_s=60 if n else 0, elapsed_s=.12, db_bytes=4096)
    yield dict(at=stop, event="finished", stop_at=stop, cycles=cycles)


class EnduranceTests(unittest.TestCase):
    def read(self, data, now=16000):
        return MODULE["summarize"](data, HASHES, True, now)

    def test_complete(self):
        output = self.read(list(events()))
        self.assertEqual(output["status"], "passed")
        self.assertEqual((output["graceful"], output["forced"], output["cycles"], output["restores"]),
                         (1, 1, 241, 9))

    def test_missing_finish_and_sleep(self):
        rows = list(events())
        self.assertEqual(self.read(rows[:-1], 15440)["status"], "running")
        self.assertEqual(self.read(rows[:-1])["status"], "interrupted")
        rows[3]["gap_s"] = 181
        self.assertEqual(self.read(rows)["status"], "interrupted")

    def test_bad_evidence(self):
        rows = list(events())
        for skip in ("restart", "restored", "healthy"):
            with self.subTest(skip=skip), self.assertRaises(ValueError):
                self.read([r for r in rows if r["event"] != skip])
        for index, changes in [(0, dict(binaries={})), (0, dict(scripted=False)), (3, dict(cycle=0)),
                               (3, dict(event="failed")), (-1, dict(at=15401)), (-1, dict(cycles=4))]:
            data = list(events())
            data[index].update(changes)
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.read(data)

    def test_missing_partial_and_malformed_lines(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            root = base / "run"
            root.mkdir()
            manifest = base / "local-preview/macos-arm64/manifest.json"
            manifest.parent.mkdir(parents=True)
            manifest.write_text(json.dumps({"binaries": {k: {"sha256": v} for k, v in HASHES.items()}}))
            for text in ["", "secret path\n", json.dumps(next(events()))]:
                (root / "mac.jsonl").write_text(text)
                report = MODULE["report"](root, 1000)
                self.assertEqual(len(report), 3)
                self.assertTrue(all(r["status"] == "failed" for r in report.values()))
                self.assertNotIn("secret path", str(report))
