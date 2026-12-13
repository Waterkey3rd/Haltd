#!/usr/bin/env python3
"""Enforce per-file line limits and historical ceiling ratchets for source files."""

from __future__ import annotations

import json
import logging
from pathlib import Path
import subprocess
import sys
from typing import TypedDict

LOGGER = logging.getLogger("check-size-ratchet")
ROOT = Path(__file__).resolve().parent.parent
RATCHET_PATH = ROOT / ".size-ratchet.json"


class RatchetConfig(TypedDict):
    default_max_lines: int
    ceilings: dict[str, int]


def configure_logging() -> None:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")


def load_ratchet_config(path: Path) -> RatchetConfig:
    raw = json.loads(path.read_text(encoding="utf-8"))
    default_max = int(raw["default_max_lines"])
    ceilings = {str(k): int(v) for k, v in dict(raw["ceilings"]).items()}
    return {"default_max_lines": default_max, "ceilings": ceilings}


def tracked_source_files(root: Path) -> list[str]:
    output = subprocess.check_output(
        ["git", "ls-files", "*.rs", "*.ts", "*.tsx"],
        cwd=root,
        text=True,
    )
    return [line for line in output.splitlines() if line]


def is_test_file(rel_path: str) -> bool:
    path = Path(rel_path)
    if "tests" in path.parts or "__tests__" in path.parts:
        return True
    name = path.name
    return name == "tests.rs" or name.endswith(".test.ts") or name.endswith(".test.tsx")


def count_lines(path: Path) -> int:
    with path.open("rb") as handle:
        return sum(1 for _ in handle)


def main() -> int:
    configure_logging()
    config = load_ratchet_config(RATCHET_PATH)
    default_max = config["default_max_lines"]
    ceilings = config["ceilings"]

    errors: list[str] = []
    tracked = tracked_source_files(ROOT)
    checked = 0
    retired_hints = 0

    for rel_path, ceiling in sorted(ceilings.items()):
        full_path = ROOT / rel_path
        if not full_path.is_file():
            errors.append(
                f"Ratchet ceiling entry missing on disk (remove stale key): {rel_path}"
            )
            continue
        if ceiling <= default_max:
            LOGGER.info(
                "%s ceiling (%d) is already <= %d and can be removed from .size-ratchet.json",
                rel_path,
                ceiling,
                default_max,
            )

    for rel_path in tracked:
        if is_test_file(rel_path):
            continue
        full_path = ROOT / rel_path
        if not full_path.is_file():
            continue
        checked += 1
        lines = count_lines(full_path)

        if rel_path in ceilings:
            ceiling = ceilings[rel_path]
            if lines > ceiling:
                errors.append(
                    f"{rel_path}: {lines} lines exceeds ratchet ceiling {ceiling} (+{lines - ceiling})"
                )
            elif lines <= default_max:
                retired_hints += 1
                LOGGER.info(
                    "%s shrank to %d lines (<= %d); remove it from .size-ratchet.json",
                    rel_path,
                    lines,
                    default_max,
                )
        elif lines > default_max:
            errors.append(
                f"{rel_path}: {lines} lines exceeds limit {default_max} (+{lines - default_max})"
            )

    if errors:
        for err in errors:
            LOGGER.error("%s", err)
        return 1

    LOGGER.info(
        "Size ratchet passed (%d production files checked, %d grandfathered ceilings, default limit %d, %d ready to retire).",
        checked,
        len(ceilings),
        default_max,
        retired_hints,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
