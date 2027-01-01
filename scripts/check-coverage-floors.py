#!/usr/bin/env python3
"""Verify Rust, WebUI, and VS Code extension coverage against committed floors."""

from __future__ import annotations

from collections import defaultdict
import json
import logging
import os
from pathlib import Path
import sys
from typing import TypedDict

LOGGER = logging.getLogger("check-coverage-floors")
ROOT = Path(__file__).resolve().parent.parent
FLOORS_PATH = ROOT / ".coverage-floors.json"
RUST_SUMMARY_PATH = ROOT / "coverage" / "rust-summary.json"
WEBUI_SUMMARY_PATH = ROOT / "webui" / "coverage" / "coverage-summary.json"
VSCODE_SUMMARY_PATH = ROOT / "vscode-ext" / "coverage" / "coverage-summary.json"


class MetricResult(TypedDict):
    lines: float
    functions: float | None
    branches: float


def configure_logging() -> None:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")


def normalize_repo_path(raw_path: str, package_prefix: str) -> str:
    posix = raw_path.replace("\\", "/")
    for prefix in (package_prefix, "sdk/editor"):
        marker = f"/{prefix}/"
        if marker in posix:
            return f"{prefix}/{posix.rsplit(marker, 1)[1]}"
    if posix.startswith("src/"):
        return f"{package_prefix}/{posix}"
    return posix


def load_rust_coverage(summary_path: Path) -> tuple[float, dict[str, float]]:
    if not summary_path.is_file():
        raise FileNotFoundError(f"Missing Rust coverage summary: {summary_path}")
    payload = json.loads(summary_path.read_text(encoding="utf-8"))
    datum = payload["data"][0]
    workspace_pct = float(datum["totals"]["lines"]["percent"])

    crate_counts: dict[str, list[int]] = defaultdict(lambda: [0, 0])
    for file_entry in datum.get("files", []):
        posix = str(file_entry["filename"]).replace("\\", "/")
        crate_rel: str | None = None
        if "/crates/" in posix:
            crate_rel = "crates/" + posix.split("/crates/", 1)[1]
        elif posix.startswith("crates/"):
            crate_rel = posix
        if crate_rel is None or "/src/" not in crate_rel:
            continue
        crate_key = crate_rel.split("/src/", 1)[0]
        lines = file_entry["summary"]["lines"]
        crate_counts[crate_key][0] += int(lines["covered"])
        crate_counts[crate_key][1] += int(lines["count"])

    per_crate = {
        crate_key: (cov / tot * 100.0) if tot > 0 else 0.0
        for crate_key, (cov, tot) in crate_counts.items()
    }
    return workspace_pct, per_crate


def load_istanbul_coverage(summary_path: Path, package_prefix: str) -> dict[str, MetricResult]:
    if not summary_path.is_file():
        raise FileNotFoundError(f"Missing JS/TS coverage summary: {summary_path}")
    payload = json.loads(summary_path.read_text(encoding="utf-8"))
    results: dict[str, MetricResult] = {}
    for raw_key, metrics in payload.items():
        if raw_key == "total":
            continue
        rel_path = normalize_repo_path(str(raw_key), package_prefix)
        lines_pct = float(metrics["lines"]["pct"])
        funcs_block = metrics.get("functions")
        funcs_pct = float(funcs_block["pct"]) if funcs_block is not None else None
        # c8 reports 100% for an empty branch map after a failed source remap.
        branches = metrics["branches"]
        branches_pct = float(branches["pct"]) if branches["total"] else 0.0
        results[rel_path] = {
            "lines": lines_pct,
            "functions": funcs_pct,
            "branches": branches_pct,
        }
    return results


def evaluate_rust(
    floors_rust: dict[str, object],
    workspace_pct: float,
    per_crate: dict[str, float],
    failures: list[str],
) -> list[str]:
    lines = [
        "### Rust Coverage",
        "",
        "| Scope | Lines % | Floor % | Status |",
        "| --- | ---: | ---: | --- |",
    ]
    ws_floor = float(floors_rust["workspace_lines"])  # type: ignore[arg-type]
    ws_ok = workspace_pct >= ws_floor
    if not ws_ok:
        failures.append(f"rust workspace lines {workspace_pct:.2f}% < floor {ws_floor:.2f}%")
    lines.append(
        f"| **Workspace total** | {workspace_pct:.2f}% | {ws_floor:.2f}% | {'PASS' if ws_ok else 'FAIL'} |"
    )

    crates_floors = dict(floors_rust["crates"])  # type: ignore[arg-type]
    for crate_key, min_lines in sorted(crates_floors.items()):
        floor_val = float(min_lines)
        measured = per_crate.get(crate_key)
        if measured is None:
            failures.append(f"{crate_key}: missing from Rust coverage summary")
            lines.append(f"| `{crate_key}` | MISSING | {floor_val:.2f}% | FAIL |")
            continue
        ok = measured >= floor_val
        if not ok:
            failures.append(f"{crate_key}: lines {measured:.2f}% < floor {floor_val:.2f}%")
        lines.append(
            f"| `{crate_key}` | {measured:.2f}% | {floor_val:.2f}% | {'PASS' if ok else 'FAIL'} |"
        )
    lines.append("")
    return lines


def evaluate_ts_suite(
    title: str,
    floors_files: dict[str, dict[str, float]],
    measured_map: dict[str, MetricResult],
    failures: list[str],
) -> list[str]:
    lines = [
        f"### {title}",
        "",
        "| Module | Lines (Floor) | Functions (Floor) | Branches (Floor) | Status |",
        "| --- | ---: | ---: | ---: | --- |",
    ]
    for rel_path, floor_spec in sorted(floors_files.items()):
        measured = measured_map.get(rel_path)
        if measured is None:
            failures.append(f"{rel_path}: missing from {title} coverage summary")
            lines.append(f"| `{rel_path}` | MISSING | MISSING | MISSING | FAIL |")
            continue

        line_ok = measured["lines"] >= float(floor_spec["lines"])
        branch_ok = measured["branches"] >= float(floor_spec["branches"])
        func_floor = floor_spec.get("functions")
        func_measured = measured["functions"]
        func_ok = True
        if func_floor is not None:
            func_ok = func_measured is not None and func_measured >= float(func_floor)

        ok = line_ok and branch_ok and func_ok
        if not line_ok:
            failures.append(
                f"{rel_path}: lines {measured['lines']:.2f}% < floor {floor_spec['lines']:.2f}%"
            )
        if not func_ok and func_floor is not None:
            actual = 0.0 if func_measured is None else func_measured
            failures.append(f"{rel_path}: functions {actual:.2f}% < floor {func_floor:.2f}%")
        if not branch_ok:
            failures.append(
                f"{rel_path}: branches {measured['branches']:.2f}% < floor {floor_spec['branches']:.2f}%"
            )

        func_cell = (
            f"{func_measured:.2f}% ({float(func_floor):.0f}%)"
            if func_measured is not None and func_floor is not None
            else (f"{func_measured:.2f}% (-)" if func_measured is not None else "-")
        )
        lines.append(
            f"| `{rel_path}` | {measured['lines']:.2f}% ({float(floor_spec['lines']):.0f}%) | "
            f"{func_cell} | {measured['branches']:.2f}% ({float(floor_spec['branches']):.0f}%) | "
            f"{'PASS' if ok else 'FAIL'} |"
        )
    lines.append("")
    return lines


def write_summary(markdown: str) -> None:
    print(markdown)
    summary_file = os.environ.get("GITHUB_STEP_SUMMARY", "").strip()
    if summary_file:
        with Path(summary_file).open("a", encoding="utf-8") as handle:
            handle.write(markdown + "\n")


def main() -> int:
    configure_logging()
    floors = json.loads(FLOORS_PATH.read_text(encoding="utf-8"))
    failures: list[str] = []

    try:
        ws_pct, per_crate = load_rust_coverage(RUST_SUMMARY_PATH)
        webui_cov = load_istanbul_coverage(WEBUI_SUMMARY_PATH, "webui")
        vscode_cov = load_istanbul_coverage(VSCODE_SUMMARY_PATH, "vscode-ext")
    except FileNotFoundError as exc:
        LOGGER.error("%s", exc)
        return 1

    md_lines = ["## Coverage Summary & Floor Check", ""]
    md_lines.extend(evaluate_rust(floors["rust"], ws_pct, per_crate, failures))
    md_lines.extend(
        evaluate_ts_suite("WebUI Coverage", floors["webui"]["files"], webui_cov, failures)
    )
    md_lines.extend(
        evaluate_ts_suite(
            "VS Code Extension Coverage", floors["vscode_ext"]["files"], vscode_cov, failures
        )
    )
    write_summary("\n".join(md_lines))

    if failures:
        for err in failures:
            LOGGER.error("%s", err)
        return 1

    LOGGER.info("All Rust, WebUI, and VS Code extension coverage floors passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
