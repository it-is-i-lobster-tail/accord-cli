#!/usr/bin/env python3
"""Opt-in Codex app-server MCP smoke test with a scripted worker and no model turns."""

import argparse
from contextlib import contextmanager, suppress
from errno import ENOTEMPTY
from itertools import count
import json
import os
from pathlib import Path
from queue import Empty, Queue
import shlex
import shutil
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, sleep


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait_for(probe, what):
    deadline = monotonic() + 25
    while monotonic() < deadline:
        if value := probe():
            return value
        sleep(0.1)
    raise RuntimeError(f"timed out waiting for {what}")


@contextmanager
def child(args, root, env, *, stdio=False):
    pipe = subprocess.PIPE if stdio else subprocess.DEVNULL
    with (root / "process.log").open("a") as log, subprocess.Popen(
        args, cwd=root, env=env, stdin=pipe, stdout=pipe if stdio else log,
        stderr=log, text=True, start_new_session=True,
    ) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                with suppress(BrokenPipeError, ProcessLookupError):
                    if stdio:
                        proc.stdin.close()
                    else:
                        proc.terminate()
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    with suppress(ProcessLookupError):
                        os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait()


class AppServer:
    def __init__(self, proc):
        self.proc, self.ids, self.lines = proc, count(1), Queue()
        Thread(target=self.read_stdout, daemon=True).start()

    def read_stdout(self):
        try:
            for line in self.proc.stdout:
                self.lines.put(line)
        finally:
            self.lines.put(None)

    def rpc(self, method, params, *, notify=False):
        request = {"method": method, "params": params}
        if not notify:
            request["id"] = next(self.ids)
        self.proc.stdin.write(json.dumps(request) + "\n")
        self.proc.stdin.flush()
        if notify:
            return None
        deadline = monotonic() + 45
        while True:
            remaining = deadline - monotonic()
            require(remaining > 0, f"Codex timed out during {method}")
            try:
                line = self.lines.get(timeout=remaining)
            except Empty:
                raise RuntimeError(f"Codex timed out during {method}") from None
            require(line is not None, f"Codex stopped during {method}")
            reply = json.loads(line)
            if reply.get("id") == request["id"]:
                require("error" not in reply, f"Codex {method}: {reply.get('error', {}).get('message', '')}")
                return reply["result"]

    def tool(self, thread, name, *, error=None, **args):
        reply = self.rpc("mcpServer/tool/call", {
            "threadId": thread, "server": "accord", "tool": f"accord_{name}", "arguments": args,
        })
        result = reply.get("structuredContent")
        if result is None:
            result = json.loads(next(item["text"] for item in reply["content"] if item["type"] == "text"))
        if error:
            require(reply.get("isError") and result.get("code") == error,
                    f"accord_{name} did not return the expected {error} error")
        else:
            require(not reply.get("isError"), f"accord_{name}: {result.get('code')}: {result.get('message')}")
        return result


def journey(bin_dir, root):
    state, repo = root / "Accord home", root / "repo"
    user_dir, codex_dir = root / "user", root / "codex"
    for directory in (state, user_dir, codex_dir):
        directory.mkdir(mode=0o700)
    (codex_dir / "config.toml").write_text(
        'web_search = "disabled"\n[features]\napps = false\nplugins = false\n'
        'hooks = false\nskill_mcp_dependency_install = false\n'
    )
    env = {
        "PATH": os.environ.get("PATH", os.defpath), "HOME": str(user_dir), "CODEX_HOME": str(codex_dir),
        "DISABLE_TELEMETRY": "1", "OTEL_SDK_DISABLED": "true", "NO_COLOR": "1",
        "NO_PROXY": "127.0.0.1,localhost", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_ALLOW_PROTOCOL": "",
    }
    for name in ("git", "codex"):
        require(shutil.which(name, path=env["PATH"]), f"{name} is required on PATH")
    for name in ("accord", "accordd", "accord-fakeworker"):
        require(os.access(bin_dir / name, os.X_OK), f"missing executable {bin_dir / name}; build the release binaries first")

    def run(*args):
        result = subprocess.run(args, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=20)
        require(result.returncode == 0, f"{Path(args[0]).name} exited {result.returncode}: {result.stderr.strip()[:300]}")
        return result.stdout

    def accord(*args):
        return json.loads(run(bin_dir / "accord", "--home", state, *args))

    @contextmanager
    def daemon():
        args = [bin_dir / "accordd", "--home", state, "--bind", "127.0.0.1:0", "--tick", "200ms"]
        with child(args, root, env) as proc:
            def ready():
                require(proc.poll() is None, f"accordd exited during startup ({proc.returncode})")
                endpoint = state / "endpoint.json"
                return endpoint.exists() and json.loads(endpoint.read_text())["pid"] == proc.pid

            wait_for(ready, "the new daemon endpoint")
            yield accord("status")["instance"]
        require(proc.returncode == 0, f"accordd did not shut down gracefully ({proc.returncode})")

    run("git", "init", "-q", "-b", "main", repo)
    run("git", "-C", repo, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
        "commit", "-q", "--allow-empty", "-m", "base")
    title, prompt = "Choose the test variant", "Where are we?"
    control = root / "worker.json"
    control.write_text(json.dumps({"questions": {"implement": [
        {"title": title, "context": "Park until answered", "recommendation": "A", "blocks": "result"},
    ]}}))
    provider = {"kind": "script", "binary": str(bin_dir / "accord-fakeworker"),
                "env": {"ACCORD_FAKE_CONTROL": str(control)}}
    (state / "config.json").write_text(json.dumps({"providers": {"claude": provider, "codex": provider}}))
    skills = Path(__file__).resolve().parents[1] / "skills"
    names = {"accord-plan-author", "accord-manager"}
    for name in names:
        folder = codex_dir / "skills" / name
        folder.mkdir(parents=True)
        shutil.copyfile(skills / name / "SKILL.md", folder / "SKILL.md")
    run(*shlex.split(accord("connect")["codex"]))

    with child(["codex", "app-server"], root, env, stdio=True) as proc:
        app = AppServer(proc)
        app.rpc("initialize", {"clientInfo": {"name": "accord-check", "version": "1.0.0"},
                               "capabilities": {"experimentalApi": True}})
        app.rpc("initialized", {}, notify=True)
        listed = app.rpc("skills/list", {"cwds": [str(root)], "forceReload": True})
        enabled = {s["name"] for entry in listed["data"] for s in entry["skills"] if s.get("enabled", True)}
        require(names <= enabled, "Codex did not discover both Accord skills")
        with daemon() as first_instance:
            thread = app.rpc("thread/start", {"cwd": str(root), "ephemeral": True,
                                              "sandbox": "read-only", "approvalPolicy": "never"})["thread"]["id"]

            def call(name, **args):
                return app.tool(thread, name, **args)

            servers = app.rpc("mcpServerStatus/list", {"threadId": thread})["data"]
            tools = next((s["tools"] for s in servers if s["name"] == "accord"), {})
            require("accord_ask_manager" in tools, "the Codex session did not discover Accord tools")
            require(call("status")["instance"] == first_instance, "Codex reached the wrong daemon")
            create = {"title": "Local Codex check", "description": "Scripted workflow", "repo_path": str(repo),
                      "criteria": [{"text": "one criterion"}], "plan": "quick", "request_id": "codex-objective"}
            refusal = call("start_objective", error="forbidden", **create)
            require("accord trust grant" in refusal["message"], "untrusted refusal omitted the local grant command")
            require(not call("list_objectives")["objectives"], "untrusted create wrote an objective")
            require(accord("trust", "grant", repo)["trusted"], "local grant failed")
            created = call("start_objective", **create)
            obj = created["objective_id"]
            require(not created["receipt"].get("replayed"), "first successful owner receipt was already replayed")

            def question():
                return next((q["id"] for q in call("questions", objective_id=obj)["questions"] if q["title"] == title), None)

            question_id = wait_for(question, "the scripted inbox question")
            wait_for(lambda: any(job["kind"] == "implement" and job["state"] == "waiting"
                                 for job in call("activity", objective_id=obj)["jobs"]), "the implementer to park")
            ask = {"objective_id": obj, "question": prompt, "request_id": "codex-ask", "wait_seconds": 25}
            answer = call("ask_manager", **ask)
            require(answer["status"] == "answered" and answer["answer"], "the scripted manager did not answer")
            scope = {"consumer": "codex-check", "objective_id": obj}
            page = call("events", important_only=True, **scope)
            signals = {(e["record_id"], e["payload"]["signal"]) for e in page["events"]}
            require({(question_id, "question"), (answer["ticket"], "manager_answered")} <= signals,
                    "important events missed the inbox question or manager reply")
            require(prompt not in json.dumps(page) and title not in json.dumps(page), "important events included private text")

        with daemon() as second_instance:
            require(first_instance != second_instance and call("status")["instance"] == second_instance,
                    "the same Codex session did not reach the restarted daemon")
            replay = call("start_objective", **create)
            require(replay["objective_id"] == obj and replay["receipt"].get("replayed"), "owner receipt did not replay")
            require([o["id"] for o in call("list_objectives")["objectives"]] == [obj], "replay duplicated the objective")
            require(question() == question_id, "restart lost or replaced the original inbox question")
            require(call("ask_manager", **ask) == answer, "manager ask replay changed the ticket or reply")
            after = call("events", important_only=True, **scope)
            require(after["cursor"] == page["cursor"] and all(e in after["events"] for e in page["events"]),
                    "unacknowledged important events did not replay")
            ack = call("ack", seq=after["next_seq"], **scope)
            drained = call("events", important_only=True, **scope)
            require(ack["cursor"] == drained["cursor"] == after["next_seq"] and not drained["events"],
                    "event acknowledgement did not persist or acknowledged events were redelivered")
    require(proc.returncode == 0, f"Codex did not shut down gracefully ({proc.returncode})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    default = Path(os.environ.get("CARGO_TARGET_DIR", Path(__file__).resolve().parents[1] / "target")) / "release"
    parser.add_argument("--bin-dir", type=Path, default=default, help="directory containing release binaries")
    args = parser.parse_args()
    temp = TemporaryDirectory(prefix="accord-codex-")
    try:
        try:
            journey(args.bin_dir.resolve(), Path(temp.name).resolve())
        finally:
            deadline = monotonic() + 2
            while True:
                try:
                    temp.cleanup()
                    break
                except OSError as error:
                    if error.errno != ENOTEMPTY or monotonic() >= deadline:
                        raise
                    sleep(0.1)
    except (OSError, RuntimeError, ValueError, LookupError, StopIteration, subprocess.TimeoutExpired) as error:
        sys.exit(f"Codex MCP check failed: {error}")
    print("Codex MCP check passed: local grant, owner receipt, manager ticket, and event replay across restart.")


if __name__ == "__main__":
    main()
