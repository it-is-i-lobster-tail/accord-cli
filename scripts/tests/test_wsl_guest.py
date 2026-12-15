"""Fail-closed WSL guest preflight using synthetic system identification."""
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "check-wsl.sh"
RUN_ID = "a" * 32
DISTRO = "Ubuntu QA 'quoted'; literal"


class GuestPreflightTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.home = self.root / "Linux home"
        self.home.mkdir()
        self.box = self.root / "system fixture"
        self.box.mkdir()
        (self.box / "sitecustomize.py").write_text(
            """import os
import platform
platform.machine = lambda: os.environ['FIXTURE_ARCH']
platform.release = lambda: os.environ['FIXTURE_KERNEL']
platform.freedesktop_os_release = lambda: {
    'ID': os.environ['FIXTURE_DISTRIBUTION'], 'VERSION_ID': os.environ['FIXTURE_VERSION'],
}
"""
        )

    def guest(self, phase="cleanup", restart="no", **overrides):
        env = {
            "HOME": str(self.home),
            "PATH": os.defpath,
            "PYTHONPATH": str(self.box),
            "PYTHONDONTWRITEBYTECODE": "1",
            "WSL_DISTRO_NAME": DISTRO,
            "FIXTURE_ARCH": "x86_64",
            "FIXTURE_KERNEL": "6.6.87.2-microsoft-standard-WSL2",
            "FIXTURE_DISTRIBUTION": "ubuntu",
            "FIXTURE_VERSION": "24.04",
            **overrides,
        }
        return subprocess.run(
            ["/bin/sh", SCRIPT, phase, DISTRO, "24.04", RUN_ID, "", restart],
            env=env, cwd=self.root, capture_output=True, text=True, timeout=10,
        )

    def test_refuses_wrong_guest_even_with_other_facts_matching(self):
        # Under Rosetta, starting Python itself creates ~/.cache/rosetta.
        # Measure the interpreter's footprint before invoking any guest code.
        subprocess.run(["/usr/bin/python3", "-I", "-c", "pass"], env={"HOME": str(self.home)},
                       check=True, timeout=10)
        initial = set(self.home.iterdir())
        success = self.guest()
        self.assertEqual(success.returncode, 0, success.stderr)
        self.assertTrue(json.loads(success.stdout)["ok"])
        errors = {
            "WSL_DISTRO_NAME": DISTRO.lower(),
            "FIXTURE_ARCH": "aarch64",
            "FIXTURE_KERNEL": "4.4.0-19041-Microsoft",
            "FIXTURE_DISTRIBUTION": "debian",
            "FIXTURE_VERSION": "26.04",
        }
        for field, bad in errors.items():
            with self.subTest(field=field):
                rejected = self.guest(**{field: bad})
                self.assertNotEqual(rejected.returncode, 0)
                self.assertEqual(json.loads(rejected.stdout), {"ok": False, "stage": "guest_preflight"})
                self.assertEqual(set(self.home.iterdir()), initial)

    def test_preserves_user_data_even_under_cleanup_path(self):
        work = self.home / f".accord-wsl-check-{RUN_ID}"
        work.mkdir()
        user_file = work / "keep me"
        user_file.write_text("owner data")
        marker = work / ".rehearsal"
        marker.symlink_to(self.home / "owner file")
        marker.resolve().write_text(RUN_ID)

        rejected = self.guest()
        self.assertNotEqual(rejected.returncode, 0)
        self.assertFalse(json.loads(rejected.stdout)["ok"])
        self.assertEqual(user_file.read_text(), "owner data")
        self.assertEqual(marker.read_text(), RUN_ID)
        self.assertTrue(marker.is_symlink())

    def test_disposable_restart_requires_a_private_marker_for_this_distro(self):
        work = self.home / f".accord-wsl-check-{RUN_ID}"
        work.mkdir()
        (work / ".rehearsal").write_text(RUN_ID)
        marker = self.home / ".accord-wsl-disposable"
        marker.write_text(DISTRO + "\n")
        marker.chmod(0o644)
        for mode, content, restart in (
            (0o644, DISTRO, "yes"),
            (0o600, "Other disposable guest", "yes"),
            (0o600, DISTRO, "no"),
        ):
            with self.subTest(mode=mode, content=content, restart=restart):
                marker.write_text(content + "\n")
                marker.chmod(mode)
                rejected = self.guest("authorize", restart)
                self.assertNotEqual(rejected.returncode, 0)
                self.assertEqual(json.loads(rejected.stdout), {"ok": False, "stage": "disposable_guest_marker"})
        accepted = self.guest("authorize", "yes")
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        self.assertTrue(json.loads(accepted.stdout)["ok"])
        self.assertEqual(marker.read_text(), DISTRO + "\n")


if __name__ == "__main__":
    unittest.main()
