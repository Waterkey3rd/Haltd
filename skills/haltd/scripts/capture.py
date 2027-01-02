#!/usr/bin/env python3
"""Stdlib-only capture wrapper for haltd closed-loop verification."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import logging
from pathlib import Path
import re
import subprocess
import sys
from typing import Any

LOGGER = logging.getLogger("haltd.capture")
SKILL_VERSION = "0.10.3"


def _parse_scalar(text: str) -> Any:
    raw = text.strip()
    if not raw:
        return ""
    if (raw.startswith('"') and raw.endswith('"')) or (
        raw.startswith("'") and raw.endswith("'")
    ):
        return raw[1:-1]
    lower = raw.lower()
    if lower == "true":
        return True
    if lower == "false":
        return False
    if lower in ("null", "~"):
        return None
    if raw.startswith("{") or raw.startswith("["):
        return _parse_inline_collection(raw)
    if re.fullmatch(r"[+-]?\d+", raw):
        return int(raw)
    if re.fullmatch(r"[+-]?(?:\d+\.\d*|\.\d+)(?:[eE][+-]?\d+)?", raw):
        return float(raw)
    return raw


def _split_top_level(text: str, sep: str = ",") -> list[str]:
    parts: list[str] = []
    cur: list[str] = []
    depth = 0
    quote: str | None = None
    for ch in text:
        if quote is not None:
            cur.append(ch)
            if ch == quote:
                quote = None
            continue
        if ch in ('"', "'"):
            quote = ch
            cur.append(ch)
        elif ch in ("{", "["):
            depth += 1
            cur.append(ch)
        elif ch in ("}", "]"):
            depth = max(0, depth - 1)
            cur.append(ch)
        elif ch == sep and depth == 0:
            item = "".join(cur).strip()
            if item:
                parts.append(item)
            cur = []
        else:
            cur.append(ch)
    tail = "".join(cur).strip()
    if tail:
        parts.append(tail)
    return parts


def _parse_inline_collection(raw: str) -> Any:
    s = raw.strip()
    if s.startswith("[") and s.endswith("]"):
        inner = s[1:-1].strip()
        return [] if not inner else [_parse_scalar(item) for item in _split_top_level(inner)]
    if s.startswith("{") and s.endswith("}"):
        inner = s[1:-1].strip()
        out: dict[str, Any] = {}
        if not inner:
            return out
        for pair in _split_top_level(inner):
            if ":" not in pair:
                raise ValueError(f"invalid inline mapping entry: {pair!r}")
            k, v = pair.split(":", 1)
            out[k.strip().strip("\"'")] = _parse_scalar(v)
        return out
    return _parse_scalar(raw)


def _strip_yaml_comment(line: str) -> str:
    quote: str | None = None
    for idx, ch in enumerate(line):
        if quote is not None:
            if ch == quote:
                quote = None
            continue
        if ch in ('"', "'"):
            quote = ch
        elif ch == "#" and (idx == 0 or line[idx - 1].isspace()):
            return line[:idx]
    return line


def load_spec(path: Path) -> dict[str, Any]:
    """Load a JSON or simple YAML spec file using Python stdlib only."""
    text = path.read_text(encoding="utf-8")
    stripped = text.lstrip()
    if stripped.startswith("{"):
        loaded = json.loads(text)
        if not isinstance(loaded, dict):
            raise ValueError("spec root must be a mapping")
        return loaded

    tokens: list[tuple[int, str]] = []
    for raw_line in text.splitlines():
        cleaned = _strip_yaml_comment(raw_line).rstrip()
        if not cleaned.strip():
            continue
        indent = len(cleaned) - len(cleaned.lstrip(" "))
        tokens.append((indent, cleaned.lstrip(" ")))

    def parse_block(pos: int, base_indent: int) -> tuple[Any, int]:
        if pos >= len(tokens):
            return {}, pos
        if tokens[pos][1].startswith("- "):
            return parse_list(pos, base_indent)
        return parse_dict(pos, base_indent)

    def parse_dict(pos: int, base_indent: int) -> tuple[dict[str, Any], int]:
        out: dict[str, Any] = {}
        while pos < len(tokens):
            indent, content = tokens[pos]
            if indent < base_indent or content.startswith("- "):
                break
            if ":" not in content:
                raise ValueError(f"expected key: value at {content!r}")
            key, rest = content.split(":", 1)
            key = key.strip().strip("\"'")
            rest = rest.strip()
            pos += 1
            if rest:
                out[key] = _parse_scalar(rest)
            elif pos < len(tokens) and tokens[pos][0] > indent:
                child, pos = parse_block(pos, tokens[pos][0])
                out[key] = child
            else:
                out[key] = {}
        return out, pos

    def parse_list(pos: int, base_indent: int) -> tuple[list[Any], int]:
        items: list[Any] = []
        while pos < len(tokens):
            indent, content = tokens[pos]
            if indent < base_indent or not content.startswith("- "):
                break
            body = content[2:].strip()
            pos += 1
            if not body:
                if pos < len(tokens) and tokens[pos][0] > indent:
                    child, pos = parse_block(pos, tokens[pos][0])
                    items.append(child)
                else:
                    items.append(None)
            elif ":" in body and not body.startswith(("{", "[", '"', "'")):
                key, rest = body.split(":", 1)
                item_dict: dict[str, Any] = {key.strip().strip("\"'"): _parse_scalar(rest)}
                if pos < len(tokens) and tokens[pos][0] > indent:
                    extra, pos = parse_dict(pos, tokens[pos][0])
                    item_dict.update(extra)
                items.append(item_dict)
            else:
                items.append(_parse_scalar(body))
        return items, pos

    parsed, _ = parse_block(0, tokens[0][0] if tokens else 0)
    if not isinstance(parsed, dict):
        raise ValueError("spec root must be a mapping")
    return parsed


def _run_json_cmd(cmd: list[str]) -> tuple[int, dict[str, Any]]:
    LOGGER.debug("running: %s", " ".join(cmd))
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.stderr.strip():
        LOGGER.debug("stderr: %s", proc.stderr.strip())
    payload: dict[str, Any] = {}
    out = proc.stdout.strip()
    if out:
        try:
            decoded = json.loads(out)
            if isinstance(decoded, dict):
                payload = decoded
            else:
                payload = {"ok": proc.returncode == 0, "data": decoded}
        except json.JSONDecodeError:
            payload = {"ok": proc.returncode == 0, "raw": out}
    if not payload:
        payload = {
            "ok": proc.returncode == 0,
            "message": proc.stderr.strip() or f"exit code {proc.returncode}",
        }
    return proc.returncode, payload


def _git_head(cwd: Path) -> str | None:
    proc = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode == 0:
        return proc.stdout.strip() or None
    return None


def _check_haltd_version(haltd_bin: str) -> tuple[str | None, dict[str, Any] | None]:
    """Compare `haltd --version` against `SKILL_VERSION`; return (haltd_ver, mismatch_info)."""
    try:
        proc = subprocess.run(
            [haltd_bin, "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as exc:
        LOGGER.debug("version check failed: %s", exc)
        return None, None
    if proc.returncode != 0:
        return None, None
    tokens = proc.stdout.strip().split()
    haltd_ver = tokens[-1] if tokens else None
    if haltd_ver and haltd_ver != SKILL_VERSION:
        return haltd_ver, {
            "skillVersion": SKILL_VERSION,
            "haltdVersion": haltd_ver,
            "hint": "Run `haltd skill check --json` and update skill or haltd binary to match",
        }
    return haltd_ver, None


def _discover_project(haltd_bin: str) -> dict[str, Any]:
    """Query `haltd project --json` to inherit device/elf from `.haltd/`."""
    try:
        rc, payload = _run_json_cmd([haltd_bin, "project", "--json"])
    except OSError as exc:
        LOGGER.debug("project discovery failed: %s", exc)
        return {}
    return payload if rc == 0 and payload.get("ok") else {}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Haltd capture wrapper (stdlib only)")
    parser.add_argument("--spec", type=Path, required=True, help="Path to verify.yaml")
    parser.add_argument("--haltd", default="haltd", help="Path to haltd binary")
    parser.add_argument("--device", default=None, help="Override target device")
    parser.add_argument("--elf", type=Path, default=None, help="Override ELF path")
    parser.add_argument("--probe", default=None, help="Override probe backend (auto|jlink|probe-rs|xrdap)")
    parser.add_argument(
        "--selector",
        "--serial",
        dest="selector",
        default=None,
        help="Override probe selector or serial",
    )
    parser.add_argument(
        "--visualizer",
        action="append",
        default=[],
        help="Extra YAML/JSON visualizer file(s) (repeatable)",
    )
    parser.add_argument("--out-dir", type=Path, default=None, help="Run output directory")
    parser.add_argument(
        "--also-hlrec",
        action="store_true",
        help="Also preserve the sealed HLREC v3 Run directory",
    )
    parser.add_argument(
        "--allow-partial",
        action="store_true",
        help="Return exit code 0 when partial samples are preserved on probe disconnect",
    )
    parser.add_argument("--skip-inspect", action="store_true", help="Skip offline symbol preflight")
    parser.add_argument(
        "--skip-version-check",
        action="store_true",
        help="Skip comparing haltd binary version against SKILL_VERSION",
    )
    parser.add_argument("--port", type=int, default=None, help="Daemon HTTP/WS port")
    parser.add_argument("--verbose", action="store_true", help="Enable debug logging on stderr")
    args = parser.parse_args(argv)

    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.WARNING,
        format="%(levelname)s %(message)s",
    )

    haltd_version: str | None = None
    version_mismatch: dict[str, Any] | None = None
    if not args.skip_version_check:
        haltd_version, version_mismatch = _check_haltd_version(args.haltd)
        if version_mismatch is not None:
            LOGGER.warning(
                "haltd version (%s) differs from skill version (%s); run `haltd skill check --json`",
                version_mismatch["haltdVersion"],
                version_mismatch["skillVersion"],
            )

    try:
        spec = load_spec(args.spec)
    except (OSError, ValueError) as exc:
        print(json.dumps({"ok": False, "exitCode": 1, "code": "INVALID_SPEC", "message": str(exc)}))
        return 1

    target = spec.get("target") or {}
    capture = spec.get("capture") or {}
    device = args.device or target.get("device")
    elf_raw = args.elf or target.get("elf")
    probe = args.probe or target.get("probe")
    selector = args.selector or target.get("selector") or target.get("serial")
    visualizers = [str(v) for v in (target.get("visualizers") or [])] + list(args.visualizer)
    if not device or not elf_raw:
        discovered = _discover_project(args.haltd)
        device = device or discovered.get("device")
        elf_raw = elf_raw or discovered.get("elf")

    signals = list(capture.get("signals") or [])
    addrs = list(capture.get("addrs") or [])
    if not signals and not addrs:
        print(
            json.dumps(
                {
                    "ok": False,
                    "exitCode": 1,
                    "code": "INVALID_SPEC",
                    "message": "spec must define capture.signals or capture.addrs",
                }
            )
        )
        return 1

    if signals and not elf_raw and not args.skip_inspect:
        print(
            json.dumps(
                {
                    "ok": False,
                    "exitCode": 1,
                    "code": "INVALID_SPEC",
                    "message": "spec requires target.elf (or .haltd/project.yaml target.elf) to inspect signals",
                }
            )
        )
        return 1

    elf_path = Path(elf_raw) if elf_raw else None
    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_dir = args.out_dir or (Path(".haltd") / "runs" / timestamp)
    out_dir.mkdir(parents=True, exist_ok=True)
    csv_path = out_dir / "samples.csv"
    hlrec_path = out_dir / "run" if args.also_hlrec else None

    if not args.skip_inspect and elf_path is not None:
        for expr in signals:
            inspect_cmd = [args.haltd]
            for vis in visualizers:
                inspect_cmd.extend(["--visualizer", vis])
            inspect_cmd.extend(
                ["symbols", str(elf_path), "--inspect", str(expr), "--depth", "1", "--json"]
            )
            rc, reply = _run_json_cmd(inspect_cmd)
            if rc != 0:
                print(json.dumps(reply))
                return rc

    allow_partial = bool(args.allow_partial or capture.get("allow_partial", False))
    cmd = [args.haltd]
    if args.port is not None:
        cmd.extend(["--port", str(args.port)])
    for vis in visualizers:
        cmd.extend(["--visualizer", vis])
    cmd.append("capture")
    if elf_path is not None:
        cmd.extend(["--elf", str(elf_path)])
    if device:
        cmd.extend(["--device", str(device)])
    if probe:
        cmd.extend(["--probe", str(probe)])
    if selector:
        cmd.extend(["--selector", str(selector)])
    for expr in signals:
        cmd.extend(["--expr", str(expr)])
    for addr in addrs:
        cmd.extend(["--addr", str(addr)])
    mode = capture.get("mode", "auto")
    rate_hz = capture.get("rate_hz")
    duration_s = capture.get("duration_s", 2.0)
    cmd.extend(["--mode", str(mode), "--duration", f"{duration_s}s", "--out", str(csv_path), "--json"])
    if rate_hz is not None:
        cmd.extend(["--rate", str(rate_hz)])
    if capture.get("zoh", True):
        cmd.append("--zoh")
    if allow_partial:
        cmd.append("--allow-partial")
    if capture.get("trigger"):
        cmd.extend(["--trigger", str(capture["trigger"])])
    if hlrec_path is not None:
        cmd.extend(["--also-hlrec", str(hlrec_path)])

    rc, result = _run_json_cmd(cmd)
    elf_mtime = elf_path.stat().st_mtime if (elf_path is not None and elf_path.exists()) else None
    resolved_hlrec = result.get("alsoHlrec") or (str(hlrec_path) if hlrec_path else None)
    meta: dict[str, Any] = {
        "timestampUtc": timestamp,
        "gitCommit": _git_head(Path.cwd()),
        "skillVersion": SKILL_VERSION,
        "haltdVersion": haltd_version,
        "device": device,
        "probe": probe,
        "selector": selector,
        "elf": str(elf_path) if elf_path is not None else None,
        "elfMtime": elf_mtime,
        "spec": str(args.spec),
        "outDir": str(out_dir),
        "csv": str(csv_path),
        "hlrec": resolved_hlrec,
        "partial": bool(result.get("partial", False)),
        "stopReason": result.get("stopReason"),
        "captureResult": result,
    }
    if version_mismatch is not None:
        meta["versionMismatch"] = version_mismatch
    (out_dir / "meta.json").write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")

    summary: dict[str, Any] = {
        "ok": rc == 0,
        "partial": bool(result.get("partial", False)),
        "stopReason": result.get("stopReason"),
        "outDir": str(out_dir),
        "csv": str(csv_path),
        "capture": result,
    }
    if version_mismatch is not None:
        summary["versionMismatch"] = version_mismatch
    print(json.dumps(summary))
    return rc


if __name__ == "__main__":
    sys.exit(main())
