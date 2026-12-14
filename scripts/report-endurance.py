#!/usr/bin/env python3
"""Check the private three-host endurance logs. Exit 0 passed, 1 incomplete or invalid, 2 running."""
import argparse
import json
import math
from pathlib import Path
from statistics import median
import time

SOURCES = {
    "macos-arm64": ("mac.jsonl", "macos-arm64"),
    **{f"ubuntu-{version}-amd64-emulated": (f"ubuntu-{version}/results/events.jsonl", "linux-amd64/pkg")
       for version in ("24.04", "26.04")},
}
MAX_GAP = 180


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def seconds(value):
    check(type(value) in (int, float) and math.isfinite(value) and value >= 0, "invalid duration")
    return value


def summarize(events, expected, scripted, now):
    first = events[0]
    check(first["event"] == "starting" and first["scripted"] is scripted, "incorrect start or worker mode")
    check(first["binaries"] == expected, "binary digest mismatch")
    start, stop = first["at"], first["stop_at"]
    check(type(start) is int and type(stop) is int and stop > start, "invalid time range")
    last = previous_event = start
    longest = restores = graceful = forced = 0
    elapsed = []
    state = "running"
    pending = []
    for row in events[1:]:
        at, kind = row["at"], row["event"]
        check(type(at) is int and previous_event <= at <= now + 5, "clock discontinuity")
        previous_event = at
        check(state == "running", "events after completion")
        check(kind != "failed", "probe reported failure")
        cycle = len(elapsed)
        if kind == "finished":
            check(not pending and cycle and row["cycles"] == cycle and row["stop_at"] == stop,
                  "inconsistent finish")
            check(stop <= at <= stop + MAX_GAP, "ended outside target window")
            state = "passed"
        elif kind == "restart":
            check(not pending and cycle and cycle % 120 == 0 and row["forced"] is (cycle % 240 == 0),
                  "unexpected restart")
            forced += int(row["forced"])
            graceful += int(not row["forced"])
            pending.append(kind)
        else:
            check(row["cycle"] == cycle, "missing or repeated cycle")
            required = ["restart"] if cycle and cycle % 120 == 0 else []
            if kind == "restored":
                check(cycle % 30 == 0 and pending == required, "unexpected restore")
                restores += 1
                pending.append(kind)
                continue
            if cycle % 30 == 0:
                required.append("restored")
            check(kind == "healthy" and pending == required, "missing check or unknown event")
            check(row["db_bytes"] > 0, "empty database")
            longest = max(longest, seconds(row["gap_s"]))
            elapsed.append(seconds(row["elapsed_s"]))
            pending.clear()
        if kind != "restart":
            longest = max(longest, at - last)
            last = at
    check(last <= now + 5, "future heartbeat")
    if longest > MAX_GAP or (state == "running" and (now - last > MAX_GAP or now > stop + MAX_GAP)):
        state = "interrupted"
    return dict(status=state, started=start, stop_at=stop, last_at=last, duration_s=last - start,
                cycles=len(elapsed), restores=restores, graceful=graceful, forced=forced,
                longest_gap_s=longest, median_s=round(median(elapsed), 3) if elapsed else None,
                slowest_s=max(elapsed, default=None))


def report(root, now):
    results = {}
    for name, (source, package) in SOURCES.items():
        try:
            manifest = json.loads((root.parent / "local-preview" / package / "manifest.json").read_text())
            hashes = {k: manifest["binaries"][k]["sha256"] for k in ("accord", "accordd")}
            data = (root / source).read_text()
            check(data.endswith("\n"), "missing or truncated evidence")
            results[name] = summarize([json.loads(line) for line in data.splitlines()],
                                      hashes, package == "macos-arm64", now)
        except (OSError, ValueError, TypeError, KeyError, IndexError, OverflowError) as err:
            # Only expose our fixed diagnostic strings. Raw logs may contain local paths.
            results[name] = dict(status="failed", reason=str(err) if type(err) is ValueError else type(err).__name__)
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    args = parser.parse_args()
    observations = report(args.root.resolve(), int(time.time()))
    print(json.dumps(observations, indent=2))
    states = {obs["status"] for obs in observations.values()}
    if states - {"running", "passed"}:
        raise SystemExit(1)
    raise SystemExit(2 if "running" in states else 0)
