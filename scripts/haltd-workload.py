#!/usr/bin/env python3
"""Run an isolated Linux daemon workload or capture on a configured HIL board."""

from __future__ import annotations

import argparse
from contextlib import closing
import hashlib
import json
import math
import os
from pathlib import Path
import shlex
import signal
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request

from verify import positive, stop_child, write_json

NANOSECONDS = 1_000_000_000
CLOCK_TICKS = os.sysconf("SC_CLK_TCK") if sys.platform == "linux" else None


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def free_port() -> int:
    with closing(socket.socket()) as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def state(pid: int) -> dict:
    proc = Path("/proc") / str(pid)
    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    memory = {}
    for line in (proc / "status").read_text().splitlines():
        if line.startswith(("VmRSS:", "VmHWM:")):
            key, value, _ = line.split()
            memory[key[:-1]] = int(value) / 1024
    return {
        "monotonicSeconds": time.monotonic(),
        "cpuSeconds": (int(fields[11]) + int(fields[12])) / CLOCK_TICKS,
        "rssMiB": memory["VmRSS"],
        "processHighWaterMiB": memory["VmHWM"],
    }


def cpu_pct(first: dict, last: dict) -> float:
    elapsed = last["monotonicSeconds"] - first["monotonicSeconds"]
    return (last["cpuSeconds"] - first["cpuSeconds"]) * 100 / elapsed


def phase(rows: list[dict]) -> dict:
    first, last = rows[0], rows[-1]
    windows = []
    past = first
    for current in rows[1:]:
        if current["monotonicSeconds"] - past["monotonicSeconds"] >= 0.9:
            windows.append(cpu_pct(past, current))
            past = current
    return {
        "wallSeconds": round(last["monotonicSeconds"] - first["monotonicSeconds"], 6),
        "cpuAveragePct": round(cpu_pct(first, last), 3),
        "cpuWindowMaxPct": round(max(windows), 3) if windows else None,
        "sampledPeakRssMiB": max(row["rssMiB"] for row in rows),
        "endRssMiB": last["rssMiB"],
        "rssGrowthMiB": round(last["rssMiB"] - first["rssMiB"], 4),
        "processHighWaterMiB": last["processHighWaterMiB"],
    }


def request(url: str, method: str | None = None, **params) -> dict:
    data = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode() if method else None
    path = "/api/rpc" if method else "/api/identity"
    req = urllib.request.Request(url + path, data=data, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=5) as response:
        result = json.load(response)
    if not method:
        return result
    if "error" in result:
        raise RuntimeError(f"{method}: {result['error']}")
    return result["result"]


def run_cli(out: Path, label: str, binary: Path, arguments: list[str], env: dict) -> tuple[dict, dict]:
    cmd = [str(binary), *arguments, "--json"]
    time_path = out / f"{label}.time"
    cmd = ["/usr/bin/time", "-q", "-f", "%e %U %S %M", "-o", str(time_path), "--", *cmd]
    started = time.monotonic()
    with (out / f"{label}.json").open("wb") as output, (out / f"{label}.stderr.log").open("wb") as errors:
        result = subprocess.run(cmd, env=env, stdout=output, stderr=errors)
    if result.returncode != 0:
        raise RuntimeError(f"{label}: exit {result.returncode}, see {label}.json and {label}.stderr.log")
    wall = time.monotonic() - started
    _, user, kernel, peak = map(float, time_path.read_text().split())
    stats = {
        "wallSeconds": round(wall, 6),
        "cpuSeconds": user + kernel,
        "cpuAveragePct": round(100 * (user + kernel) / wall, 3) if wall >= 0.1 else None,
        "peakRssMiB": peak / 1024,
    }
    return json.loads((out / f"{label}.json").read_text()), stats


def inspect(out: Path, binary: Path, run_dir: Path, env: dict, expected: int) -> dict:
    result, measured = run_cli(out, "offline-inspect", binary, ["compat", "inspect", str(run_dir)], env)
    report = result["report"]
    if (report["completeness"]["status"] != "sealed"
            or report["readability"]["class"] != "fullRecomputable"
            or not report["inputUntouched"]
            or report["totalSamples"] != expected):
        raise RuntimeError(f"sealed run expected {expected} samples, see offline-inspect.json")
    measured["bytes"] = sum(file.stat().st_size for file in run_dir.iterdir() if file.is_file())
    return measured


def wait_ready(url: str, daemon: subprocess.Popen) -> dict:
    deadline = time.monotonic() + 8
    while daemon.poll() is None and time.monotonic() < deadline:
        try:
            identity = request(url)
        except (OSError, ValueError):
            time.sleep(0.05)
            continue
        if identity.get("pid") != daemon.pid or identity.get("channel") != "v2":
            raise RuntimeError("chosen port did not belong to the isolated v2 daemon")
        if identity.get("ready"):
            return identity
        time.sleep(0.05)
    raise RuntimeError("isolated daemon did not become ready, see daemon.log")


def measure_idle(pid: int, seconds: int) -> list[dict]:
    rows = [state(pid)]
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        time.sleep(max(0, min(0.25, deadline - time.monotonic())))
        rows.append(state(pid))
    return rows


def feed(args: argparse.Namespace, url: str, pid: int, out: Path, series: list[int]) -> tuple[list, dict]:
    counts = {"accepted": 0, "pacingOverruns": 0, "spectrumQueries": 0}
    rows = [state(pid)]
    start = rows[0]["monotonicSeconds"]
    last_f0 = None
    with (out / "ingest.jsonl").open("w", encoding="utf-8") as log:
        for tick in range(1, args.seconds * 10 + 1):
            begin = (tick - 1) * args.rate // 10
            end = tick * args.rate // 10
            samples = [[point * NANOSECONDS // args.rate, math.sin(math.tau * 50 * point / args.rate)]
                       for point in range(begin + 1, end + 1)]
            for series_id in series:
                reply = request(url, "timeline.push", seriesId=series_id, samples=samples, timeMode="relative")
                print(json.dumps({"tick": tick, "seriesId": series_id, **reply}), file=log, flush=True)
                if reply["accepted"] != len(samples) or reply["recording"] != "queued":
                    raise RuntimeError(f"ingest shortfall at tick {tick}, see ingest.jsonl")
                counts["accepted"] += reply["accepted"]
            if args.spectrum and tick % 3 == 0:
                reply = request(url, "analysis.spectrum", seriesId=series[0],
                                t0=max(0, end * NANOSECONDS // args.rate - 2 * NANOSECONDS),
                                t1=end * NANOSECONDS // args.rate + 1, format="json")
                counts["spectrumQueries"] += 1
                last_f0 = reply["f0Hz"]
            remaining = start + tick / 10 - time.monotonic()
            if remaining < 0:
                counts["pacingOverruns"] += 1
            else:
                time.sleep(remaining)
            rows.append(state(pid))
    if last_f0 is not None:
        counts["lastFundamentalHz"] = last_f0
        if abs(last_f0 - 50) > 2:
            raise RuntimeError(f"expected a 50 Hz sine, got {last_f0}")
    return rows, counts


def offline(args: argparse.Namespace, out: Path, env: dict, results: dict) -> None:
    if args.elf:
        elf = args.elf.resolve(strict=True)
        results["settings"]["elfSha256"] = digest(elf)
        for name, cache_hit in (("symbols-cold", False), ("symbols-warm", True)):
            reply, results["phases"][name] = run_cli(out, name, args.haltd, ["symbols", str(elf)], env)
            if reply.get("cacheHit") is not cache_hit:
                raise RuntimeError(f"{name}: unexpected index cache state, see {name}.json")

    http, dap = free_port(), free_port()
    while dap == http:
        dap = free_port()
    url = f"http://127.0.0.1:{http}"
    with (out / "daemon.log").open("wb") as log:
        daemon = subprocess.Popen([str(args.haltd), "--port", str(http), "serve", "--dap-port",
                                   str(dap), "--idle-exit-secs", "0"], env=env,
                                  stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            write_json(out / "identity.json", wait_ready(url, daemon))
            idle = measure_idle(daemon.pid, args.idle_seconds)
            write_json(out / "idle-resources.json", idle)
            results["phases"]["idle"] = phase(idle)
            series = [request(url, "source.register", name=f"ch{i}", role="source",
                              sourceGroup="verify", ownerId="haltd.verify")["seriesId"]
                      for i in range(args.series)]
            capture = request(url, "run.start", dir=str(out / "runs"), attachLive=True)
            rows, traffic = feed(args, url, daemon.pid, out, series)
            results["traffic"] = traffic
            write_json(out / "capture-resources.json", rows)
            results["phases"]["capture"] = phase(rows)
            write_json(out / "run-stop.json", request(url, "run.stop"))
        finally:
            stop_child(daemon)

    expected = args.rate * args.seconds * args.series
    results["phases"]["offline-inspect"] = inspect(out, args.haltd, Path(capture["dir"]), env, expected)


def hardware(args: argparse.Namespace, out: Path, env: dict, results: dict) -> None:
    if not args.device or not args.selector or not args.elf.is_file() or not args.expressions:
        raise ValueError("HIL requires a device, selector, existing firmware ELF and at least one expression")
    if args.probe == "probe-rs" and args.sampling == "hss":
        raise ValueError("use poll with probe-rs")
    elf = args.elf.resolve()
    results["settings"].update(device=args.device, probe=args.probe, selector=args.selector,
                               sampling=args.sampling, speedKHz=args.speed, expressions=args.expressions,
                               elfSha256=digest(elf))
    capture_root = out / "capture.hlrec"
    options = ["capture", "--no-daemon", "--probe", args.probe, "--device", args.device,
               "--serial", args.selector, "--speed", str(args.speed), "--elf", str(elf),
               "--duration", f"{args.seconds}s", "--mode", args.sampling, "--rate", str(args.rate),
               "--out", str(capture_root)]
    for expression in args.expressions:
        options.extend(["--expr", expression])
    report, measured = run_cli(out, "capture", args.haltd, options, env)
    results["phases"]["capture"] = measured
    results["traffic"] = {key: report[key] for key in ("samples", "actualRateHz", "dropped", "stopReason")}
    modes = sorted({item["actualMode"] for item in report["series"]})
    results["traffic"]["actualModes"] = modes
    if report["partial"] or report["stopReason"] != "completed" or not report["samples"]:
        raise RuntimeError("HIL capture was partial or empty, see capture.json")
    if modes != [args.sampling]:
        raise RuntimeError(f"expected {args.sampling}, actual modes {modes}; see capture.json")
    manifests = sorted(capture_root.glob("*/run_manifest.json"))
    if len(manifests) != 1:
        raise RuntimeError("expected one captured Run")
    results["phases"]["offline-inspect"] = inspect(out, args.haltd, manifests[0].parent, env, report["samples"])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--haltd", type=Path, default=Path("target/release/haltd"))
    parser.add_argument("--profile", choices=("release", "dist", "debug", "custom"), default="release")
    modes = parser.add_subparsers(dest="scenario", required=True)
    synthetic = modes.add_parser("offline", help="no probe, isolated daemon and deterministic source")
    synthetic.add_argument("--seconds", type=int, choices=range(1, 1801), metavar="1..1800", default=10)
    synthetic.add_argument("--idle-seconds", type=int, choices=range(1, 61), metavar="1..60", default=5)
    synthetic.add_argument("--series", type=int, choices=range(1, 33), metavar="1..32", default=10)
    synthetic.add_argument("--rate", type=int, choices=range(200, 2001), metavar="200..2000", default=1000)
    synthetic.add_argument("--spectrum", action="store_true")
    synthetic.add_argument("--elf", type=Path)
    hil = modes.add_parser("hil", help="capture on an explicitly configured J-Link or probe-rs rig")
    hil.add_argument("--probe", choices=("jlink", "probe-rs"), default=os.getenv("HALTD_HIL_PROBE", "jlink"))
    hil.add_argument("--device", default=os.getenv("HALTD_HIL_TARGET", ""))
    hil.add_argument("--selector", default=os.getenv("HALTD_HIL_SELECTOR", ""))
    hil.add_argument("--elf", type=Path, default=os.getenv("HALTD_HIL_ELF", ""))
    hil.add_argument("--expr", dest="expressions", action="append")
    hil.add_argument("--sampling", choices=("poll", "hss"), default=os.getenv("HALTD_HIL_MODE", "poll"))
    hil.add_argument("--rate", type=int, default=os.getenv("HALTD_HIL_RATE", "100"))
    hil.add_argument("--speed", type=int, default=os.getenv("HALTD_HIL_SPEED_KHZ", "4000"))
    hil.add_argument("--seconds", type=positive, default=10.0)
    args = parser.parse_args()
    destination = os.environ.get("HALTD_VERIFY_DIR")
    if not destination or sys.platform != "linux" or not Path("/usr/bin/time").is_file():
        parser.error("use scripts/verify.py run on Linux with GNU time installed")
    old_handler = signal.signal(signal.SIGTERM, signal.default_int_handler)
    out = Path(destination).resolve(strict=True)
    cache = out / "haltd-cache"
    env = {**os.environ, "HALTD_CACHE_DIR": str(cache), "HALTD_LAUNCH_ROOT": str(cache), "HALTD_LOG": "warn"}
    results = {"schemaVersion": 1, "settings": {"scenario": args.scenario, "seconds": args.seconds,
               "profile": args.profile, "rateHz": args.rate, "diskDevice": out.stat().st_dev, "python": sys.version.split()[0]}, "phases": {}}
    try:
        args.haltd = args.haltd.resolve(strict=True)
        results["artifact"] = {"path": str(args.haltd), "sha256": digest(args.haltd),
                               "version": subprocess.check_output([args.haltd, "--version"], text=True).strip()}
        if args.scenario == "offline":
            results["settings"].update(series=args.series, idleSeconds=args.idle_seconds, spectrum=args.spectrum)
            offline(args, out, env, results)
        else:
            if args.probe not in ("jlink", "probe-rs") or args.sampling not in ("poll", "hss") or args.rate < 1 or args.speed < 1:
                raise ValueError("invalid HIL probe, mode, rate or speed")
            args.expressions = args.expressions or shlex.split(os.getenv("HALTD_HIL_EXPRESSIONS", ""))
            hardware(args, out, env, results)
    except (OSError, KeyError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        print(f"workload: {exc}", file=sys.stderr)
        return 2
    finally:
        write_json(out / "metrics.json", results)
        signal.signal(signal.SIGTERM, old_handler)
    print(json.dumps(results["phases"], indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
