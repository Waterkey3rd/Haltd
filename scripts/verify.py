#!/usr/bin/env python3
"""Archive verification commands, or compare performance runs on the same host."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import platform
import re
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
ARCHIVE = ROOT / ".cache" / "verification"


def write_json(path: Path, value: object) -> None:
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    temporary.replace(path)


def git(*args: str) -> str | None:
    result = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
    return result.stdout.rstrip() if result.returncode == 0 else None


def host() -> dict:
    cpu = ""
    if sys.platform == "linux":
        for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
            if line.startswith(("model name", "Hardware")) and ":" in line:
                cpu = line.split(":", 1)[1].strip()
                break
    return {
        "system": platform.system(),
        "kernel": platform.release(),
        "machine": platform.machine(),
        "node": platform.node(),
        "cpu": cpu or platform.processor(),
        "logicalCpus": os.cpu_count(),
        "availableCpus": sorted(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else None,
    }


def stop_child(child: subprocess.Popen) -> None:
    if child.poll() is not None:
        return
    try:
        if os.name == "posix":
            os.killpg(child.pid, signal.SIGTERM)
        else:
            child.terminate()
    except ProcessLookupError:
        pass
    try:
        child.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            if os.name == "posix":
                os.killpg(child.pid, signal.SIGKILL)
            else:
                child.kill()
        except ProcessLookupError:
            pass
        child.wait()


def run(args: argparse.Namespace) -> int:
    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]*", args.name):
        raise ValueError("run requires a command and a name made of letters, digits, dots, dashes or underscores")

    stamped = datetime.now(timezone.utc)
    root = args.output_root.resolve()
    root.mkdir(parents=True, exist_ok=True)
    path = Path(tempfile.mkdtemp(prefix=f"{stamped:%Y%m%dT%H%M%SZ}-{args.name}-", dir=root))
    print(f"Verification archive: {path}", flush=True)
    initial = {
        "schemaVersion": 1,
        "name": args.name,
        "startedUtc": stamped.isoformat(),
        "commit": git("rev-parse", "HEAD"),
        "trackedChanges": git("status", "--porcelain", "--untracked-files=no"),
        "host": host(),
        "cwd": str(Path.cwd()),
        "command": command,
        "timeoutSeconds": args.timeout,
        "status": "running",
    }
    write_json(path / "run.json", initial)
    env = {**os.environ, "HALTD_VERIFY_DIR": str(path)}
    time_file = path / "command.time"
    gnu_time = Path("/usr/bin/time")
    measured = sys.platform == "linux" and gnu_time.is_file()
    launch = command
    if measured:
        launch = [str(gnu_time), "-q", "-o", str(time_file), "-f", "%U %S %M", "--", *command]

    started = time.monotonic()
    status, code, error = "failed", 1, None
    try:
        with (path / "stdout.log").open("wb") as stdout, (path / "stderr.log").open("wb") as stderr:
            child = subprocess.Popen(
                launch, env=env, stdout=stdout, stderr=stderr, start_new_session=os.name == "posix"
            )
            try:
                code = child.wait(timeout=args.timeout)
                status = "passed" if code == 0 else "failed"
            except subprocess.TimeoutExpired:
                status, code = "timed_out", 124
            except KeyboardInterrupt:
                status, code = "interrupted", 130
            finally:
                stop_child(child)
    except OSError as exc:
        error = str(exc)
    finally:
        duration = time.monotonic() - started
        details = {**initial, "status": status, "exitCode": code, "wallSeconds": round(duration, 4)}
        if error is not None:
            details["error"] = error
        if time_file.is_file():
            fields = time_file.read_text().split()
            if len(fields) == 3:
                user, system, peak = map(float, fields)
                details["commandResources"] = {
                    "cpuSeconds": user + system,
                    "cpuAveragePct": round(100 * (user + system) / duration, 3),
                    "peakRssMiB": round(peak / 1024, 3),
                }
        write_json(path / "run.json", details)
    print(f"{status} ({code}), {duration:.2f} s", flush=True)
    if code != 0:
        with (path / "stderr.log").open("rb") as stderr:
            stderr.seek(0, os.SEEK_END)
            stderr.seek(max(0, stderr.tell() - 8192))
            print(stderr.read().decode(errors="replace"), end="", file=sys.stderr)
    return 128 - code if code < 0 else code


def read_result(path: Path) -> tuple[dict, dict]:
    manifest = json.loads((path / "run.json").read_text())
    if manifest["status"] != "passed":
        raise ValueError(f"{path} has status {manifest['status']}")
    return manifest, json.loads((path / "metrics.json").read_text())


def compare(args: argparse.Namespace) -> int:
    reference, old = read_result(args.baseline)
    candidate, new = read_result(args.candidate)
    if reference["host"] != candidate["host"] or old["settings"] != new["settings"]:
        raise ValueError("host or workload settings differ")
    if old["settings"]["scenario"] == "offline":
        if any(run["traffic"]["pacingOverruns"] for run in (old, new)):
            raise ValueError("the load generator missed its pacing deadlines")
    failed = False
    for budget in args.budget:
        path, maximum = budget.split("=", 1)
        phase, metric = path.split(".", 1)
        limit = float(maximum)
        before = old["phases"][phase][metric]
        after = new["phases"][phase][metric]
        if before is None or after is None or not all(
            math.isfinite(value) for value in (limit, before, after)
        ) or limit < 0:
            raise ValueError(f"invalid budget or observation for {path}")
        delta = after - before
        failed |= delta > limit
        print(f"{path}: {before:g} -> {after:g}, change {delta:+.3f}, limit +{limit:g}")
    return int(failed)


def positive(value: str) -> float:
    parsed = float(value)
    if not math.isfinite(parsed) or parsed <= 0:
        raise argparse.ArgumentTypeError("expected a finite positive number")
    return parsed


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    work = modes.add_parser("run", help="archive one command and its output")
    work.add_argument("--name", required=True)
    work.add_argument("--output-root", type=Path, default=ARCHIVE)
    work.add_argument("--timeout", type=positive)
    work.add_argument("command", nargs=argparse.REMAINDER)
    diff = modes.add_parser("compare", help="check allowed increases against a previous run")
    diff.add_argument("baseline", type=Path)
    diff.add_argument("candidate", type=Path)
    diff.add_argument("--budget", action="append", required=True, metavar="PHASE.METRIC=MAX_INCREASE")
    args = parser.parse_args()
    old_handler = signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        return run(args) if args.mode == "run" else compare(args)
    except (OSError, KeyError, TypeError, ValueError) as exc:
        print(f"verification: {exc}", file=sys.stderr)
        return 2
    finally:
        signal.signal(signal.SIGTERM, old_handler)


if __name__ == "__main__":
    sys.exit(main())
