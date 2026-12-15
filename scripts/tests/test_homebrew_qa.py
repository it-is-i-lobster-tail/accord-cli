"""Disposable-account guard tests with a fake Homebrew on PATH."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "check-homebrew.sh"

SHIM = """#!/bin/sh
exec "$QA_PYTHON" "$QA_DISPATCH" "${0##*/}" "$@"
"""

DISPATCH = r"""
import hashlib
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

tool, *args = sys.argv[1:]
env = os.environ
with Path(env["QA_COMMANDS"]).open("a") as log:
    print(json.dumps([tool, *args]), file=log)

prefix = Path(env["QA_PREFIX"])
cellar = prefix / "Cellar"
tap_dir = prefix / "temporary tap"
remote_file = tap_dir / ".git" / "receipt"
bin_dir = Path(env["QA_BIN"])
fault = env.get("QA_FAULT")


def install(version, tap):
    keg = cellar / "accord" / version
    actual = keg / "libexec"
    actual.mkdir(parents=True)
    (keg / "INSTALL_RECEIPT.json").write_text(json.dumps({"source": {"tap": tap}}))
    for name in ("accord", "accordd"):
        shutil.copy2(bin_dir / name, actual / name)
        link = prefix / "bin" / name
        link.unlink(missing_ok=True)
        link.symlink_to(actual / name)


if tool == "uname":
    print(env["QA_SYSTEM"] if args == ["-s"] else env["QA_ARCH"])
elif tool == "sw_vers":
    print(env["QA_MACOS"])
elif tool == "id" and args == ["-u"]:
    print(env["QA_UID"])
elif tool == "xcode-select" and args == ["-p"]:
    print(env["QA_CLT"])
elif tool == "xcrun" and args == ["--find", "clang"]:
    print(Path(env["QA_CLT"]) / "clang")
elif tool == "pkgutil" and args == ["--pkgs"]:
    print(env.get("QA_RECEIPTS", ""))
elif tool == "pkgutil" and args == ["--pkg-info", "com.apple.pkg.CLTools_Executables"]:
    print("package-id: com.apple.pkg.CLTools_Executables")
elif tool == "pgrep":
    raise SystemExit(int(env.get("QA_PGREP", "1")))
elif tool == "mktemp" and args[0] == "-d":
    print(tempfile.mkdtemp(prefix="rehearsal.", dir=env["TMPDIR"]))
elif tool == "git":
    if args[-4:] == ["config", "--local", "--get", "remote.origin.url"]:
        assert Path(args[1]) == tap_dir
        print(remote_file.read_text())
    elif not any(word in args for word in ("init", "add", "commit")):
        raise SystemExit(f"Fixture rejected unexpected git operation: {args!r}")
elif tool == "python3":
    if args[:1] == ["-"]:
        os.execv(env["QA_PYTHON"], [env["QA_PYTHON"], *args])
    assert args[0] == "-B" and Path(args[1]).name == "homebrew.py"
    out = Path(args[args.index("--out") + 1]) / "Formula"
    out.mkdir(parents=True)
    (out / "accord.rb").write_text("revision " + args[args.index("--revision") + 1])
elif tool in ("accord", "accordd") and args == ["--version"]:
    print(tool + " 0.1.0")
elif tool == "accord" and args[:2] == ["trust", "grant"]:
    trust = Path(env["ACCORD_HOME"]) / "trust"
    trust.mkdir(parents=True)
    (trust / "fixture.json").write_text(json.dumps({"repo": args[2]}))
elif tool == "shasum":
    assert args[:2] == ["-a", "256"]
    digest = lambda path: hashlib.sha256(Path(path).read_bytes()).hexdigest()
    if args[2] == "-c":
        for line in Path(args[3]).read_text().splitlines():
            checksum, file = line.split("  ", 1)
            if digest(file) != checksum:
                raise SystemExit("Trust grant changed")
    else:
        for file in args[2:]:
            print(digest(file) + "  " + file)
elif tool == "node":
    assert Path(args[0]).name == "check-recovery.mjs" and args[1:] == ["--bin-dir", str(prefix / "bin")]
    if fault == "foreign-origin":
        remote_file.write_text("file:///unrelated-tap")
        raise SystemExit("Recovery fixture failed after tap origin changed")
elif tool == "brew":
    if args == ["doctor", "check_clt_minimum_version", "check_clt_up_to_date"]:
        pass
    elif args == ["list", "--formula", "--full-name"]:
        print(env.get("QA_FORMULAE", ""))
    elif args == ["list", "--cask", "--full-name"]:
        print(env.get("QA_CASKS", ""))
    elif args == ["--prefix"]:
        print(prefix)
    elif args == ["--cellar"]:
        print(cellar)
    elif args[:1] == ["--repo"]:
        print(tap_dir)
    elif args[:1] == ["tap"]:
        tap, remote = args[1:]
        assert tap.startswith("local/accord-qa-") and remote.startswith("file://")
        assert env.get("GIT_ALLOW_PROTOCOL") == "file"
        remote_file.parent.mkdir(parents=True)
        remote_file.write_text(remote)
        shutil.copytree(Path(remote.removeprefix("file://")) / "Formula", tap_dir / "Formula")
    elif args[:2] in (["install", "--formula"], ["upgrade", "--formula"]):
        name = args[2]
        assert name.startswith("local/accord-qa-") and name.endswith("/accord")
        version = "0.1.0" if args[0] == "install" else "0.1.0_1"
        install(version, name.removesuffix("/accord"))
        if fault == "foreign-keg":
            foreign = cellar / "accord" / "unrelated"
            foreign.mkdir()
            receipt = foreign / "INSTALL_RECEIPT.json"
            receipt.write_text(json.dumps({"source": {"tap": "other/tap"}}))
            (foreign / "preserve me").write_text("foreign keg data")
        if fault == "failed-upgrade" and args[0] == "upgrade":
            raise SystemExit("Partial upgrade fixture failed")
    elif len(args) == 2 and args[0] == "test":
        assert args[1].startswith("local/accord-qa-") and args[1].endswith("/accord")
    elif args[:3] == ["uninstall", "--formula", "--force"]:
        assert args[3].startswith("local/accord-qa-") and args[3].endswith("/accord")
        shutil.rmtree(cellar / "accord")
        for name in ("accord", "accordd"):
            (prefix / "bin" / name).unlink()
    elif len(args) == 2 and args[0] == "untap":
        assert args[1].startswith("local/accord-qa-")
        if fault == "failed-untap":
            raise SystemExit("Fixture could not remove its tap")
        shutil.rmtree(tap_dir)
    else:
        raise SystemExit(f"Fixture rejected unexpected brew arguments: {args!r}")
else:
    raise SystemExit(f"Fixture rejected unexpected command: {(tool, args)!r}")
"""


class HomebrewQaTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="accord brew QA 'fixture' ")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        # PATH shims cannot isolate absolute probes. Redirect only the fixture's
        # copy, leaving the installed-package guards unconditional in real use.
        self.script = self.root / SCRIPT.name
        source = SCRIPT.read_text()
        for path in ("/opt/homebrew", "/usr/local", "/etc/homebrew"):
            source = source.replace(" " + path, " ./system" + path)
        self.script.write_text(source)
        self.stubs = self.root / "command fixtures"
        self.home = self.root / "home"
        self.prefix = self.root / "brew prefix"
        self.clt = self.root / "command line tools"
        self.tools = self.root / "original build"
        self.scratch = self.root / "temporary output"
        for path in (self.stubs, self.home, self.prefix, self.clt, self.tools, self.scratch):
            path.mkdir()
        (self.prefix / "Cellar").mkdir()
        (self.prefix / "bin").mkdir()
        self.command_log = self.root / "commands"
        self.command_log.touch()
        self.dispatcher = self.root / "dispatch.py"
        self.dispatcher.write_text(DISPATCH)
        for name in (
            "brew", "uname", "sw_vers", "id", "xcode-select", "xcrun", "pkgutil", "pgrep",
            "mktemp", "git", "python3", "node", "shasum",
        ):
            shim = self.stubs / name
            shim.write_text(SHIM)
            shim.chmod(0o755)
        for name in ("accord", "accordd"):
            binary = self.tools / name
            binary.write_text(SHIM + f"# {name} built input\n")
            binary.chmod(0o755)
        self.owner_file = self.home / "preserve me"
        self.owner_file.write_text("unrelated account data")
        self.prefix_file = self.prefix / "preserve me"
        self.prefix_file.write_text("unrelated package data")
        self.brew_env = self.home / ".homebrew" / "brew.env"
        self.brew_env.parent.mkdir()
        self.brew_env.write_text("HOMEBREW_NO_ANALYTICS=1\n")

    def run_qa(self, args=None, **overrides):
        self.command_log.write_text("")
        env = {
            "HOME": str(self.home),
            "PATH": os.pathsep.join((str(self.stubs), os.defpath)),
            "TMPDIR": str(self.scratch),
            "LC_ALL": "C",
            "QA_PYTHON": sys.executable,
            "QA_DISPATCH": str(self.dispatcher),
            "QA_COMMANDS": str(self.command_log),
            "QA_BIN": str(self.tools),
            "QA_PREFIX": str(self.prefix),
            "QA_CLT": str(self.clt),
            "QA_SYSTEM": "Darwin",
            "QA_ARCH": "arm64",
            "QA_MACOS": "26.3",
            "QA_UID": "501",
            **overrides,
        }
        if args is None:
            args = ["--disposable-account", self.tools]
        result = subprocess.run(
            ["/bin/bash", self.script, *args],
            env=env, cwd=self.root, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=20,
        )
        commands = [json.loads(line) for line in self.command_log.read_text().splitlines()]
        return result, [args for tool, *args in commands if tool == "brew"]

    def assert_unrelated_data_unchanged(self, *, work_preserved=False):
        self.assertEqual(self.owner_file.read_text(), "unrelated account data")
        self.assertEqual(self.prefix_file.read_text(), "unrelated package data")
        self.assertEqual(self.brew_env.read_text(), "HOMEBREW_NO_ANALYTICS=1\n")
        self.assertEqual(len(list(self.scratch.iterdir())), int(work_preserved))

    def test_wrong_host_or_missing_confirmation_refuses_before_homebrew(self):
        result, brew = self.run_qa([self.tools])
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(brew, [])
        self.assertIn("--disposable-account", result.stderr + result.stdout)
        for field, value in (("QA_SYSTEM", "Linux"), ("QA_ARCH", "x86_64"), ("QA_MACOS", "25.6"), ("QA_UID", "0")):
            with self.subTest(field=field):
                result, brew = self.run_qa(**{field: value})
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertTrue(result.stderr or result.stdout)
                self.assertEqual(brew, [])
                self.assert_unrelated_data_unchanged()

    def test_existing_formula_or_cask_stops_before_any_package_change(self):
        read_queries = {
            ("doctor", "check_clt_minimum_version", "check_clt_up_to_date"), ("--prefix",), ("--cellar",),
            ("list", "--formula", "--full-name"), ("list", "--cask", "--full-name"),
        }
        for field, kind in (("QA_FORMULAE", "--formula"), ("QA_CASKS", "--cask")):
            for name in ("accord", "other/tap/accord"):
                with self.subTest(field=field, name=name):
                    result, brew = self.run_qa(**{field: f"unrelated\n{name}\n"})
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn(["list", kind, "--full-name"], brew)
                    self.assertIn("existing Accord", result.stderr)
                    self.assertTrue(all(tuple(args) in read_queries for args in brew), brew)
                    self.assert_unrelated_data_unchanged()

    def test_existing_system_binary_prevents_install(self):
        binary = self.root / "system/opt/homebrew/bin/accord"
        binary.parent.mkdir(parents=True)
        binary.write_text("other installation")
        result, brew = self.run_qa()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("existing ./system/opt/homebrew/bin/accord", result.stderr)
        self.assertFalse(any(call[0] == "install" for call in brew))
        self.assertEqual(binary.read_text(), "other installation")

    def test_colliding_tap_path_is_left_alone(self):
        tap = self.prefix / "temporary tap"
        tap.mkdir()
        existing = tap / "unrelated files"
        existing.write_text("not this rehearsal")
        result, brew = self.run_qa()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("tap name already exists", result.stderr)
        self.assertEqual(brew[-1][0], "--repo")
        self.assertEqual(existing.read_text(), "not this rehearsal")
        self.assert_unrelated_data_unchanged()

    def test_running_or_uninspectable_daemon_and_existing_receipt_refuse_safely(self):
        cases = (
            ({"QA_PGREP": "0"}, "accordd already running"),
            ({"QA_PGREP": "2"}, "cannot check for a running daemon"),
            ({"QA_RECEIPTS": "other.pkg\ncom.accord.tools"}, "existing Accord installer receipt"),
        )
        for env, diagnostic in cases:
            with self.subTest(env=env):
                result, brew = self.run_qa(**env)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(diagnostic, result.stderr)
                self.assertEqual(brew[-1], ["list", "--cask", "--full-name"])
                self.assert_unrelated_data_unchanged()

    def test_owned_install_upgrade_uninstall_and_partial_failure_cleanup(self):
        for fault in ("", "failed-upgrade"):
            with self.subTest(fault=fault):
                result, brew = self.run_qa(QA_FAULT=fault)
                self.assertIn("tap", [args[0] for args in brew], result.stderr)
                tap, = (args[1] for args in brew if args[0] == "tap")
                formula = tap + "/accord"
                actions = [args for args in brew if args[0] in ("install", "upgrade", "test", "uninstall", "untap")]
                expected = [["install", "--formula", formula], ["test", formula], ["upgrade", "--formula", formula]]
                if not fault:
                    expected.append(["test", formula])
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn("data preservation passed", result.stdout)
                else:
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn("Partial upgrade fixture failed", result.stderr)
                self.assertEqual(actions, expected + [["uninstall", "--formula", "--force", formula], ["untap", tap]])
                self.assertFalse((self.prefix / "temporary tap").exists())
                self.assertFalse((self.prefix / "Cellar" / "accord").exists())
                self.assertEqual(list((self.prefix / "bin").iterdir()), [])
                self.assert_unrelated_data_unchanged()

    def test_cleanup_leaves_foreign_keg_or_changed_tap_origin_untouched(self):
        for fault in ("foreign-keg", "foreign-origin"):
            with self.subTest(fault=fault):
                result, brew = self.run_qa(QA_FAULT=fault)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("Cleanup needs inspection", result.stderr)
                self.assertIn("install", [args[0] for args in brew])
                self.assertFalse(any(args[0] in ("uninstall", "untap") for args in brew), brew)
                rack = self.prefix / "Cellar" / "accord"
                tap = self.prefix / "temporary tap"
                if fault == "foreign-keg":
                    self.assertEqual((rack / "unrelated" / "preserve me").read_text(), "foreign keg data")
                else:
                    self.assertEqual((tap / ".git" / "receipt").read_text(), "file:///unrelated-tap")
                self.assertTrue((rack / "0.1.0" / "libexec" / "accord").is_file())
                self.assert_unrelated_data_unchanged(work_preserved=True)
                # Each next scenario starts with a clean simulated prefix.
                for name in ("accord", "accordd"):
                    (self.prefix / "bin" / name).unlink()
                for path in (rack, tap, *self.scratch.iterdir()):
                    shutil.rmtree(path)

    def test_failed_untap_preserves_work_without_claiming_success(self):
        result, brew = self.run_qa(QA_FAULT="failed-untap")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual([args[0] for args in brew[-2:]], ["uninstall", "untap"])
        self.assertIn("Cleanup needs inspection", result.stderr)
        self.assertNotIn("preservation passed", result.stdout)
        self.assertTrue((self.prefix / "temporary tap").is_dir())
        self.assertFalse((self.prefix / "Cellar" / "accord").exists())
        self.assert_unrelated_data_unchanged(work_preserved=True)


if __name__ == "__main__":
    unittest.main()
