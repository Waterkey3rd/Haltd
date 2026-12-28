#!/usr/bin/env python3
"""Verify workspace version sync, Python hygiene, Git ignore rules, and crate safety."""

from __future__ import annotations

import json
import logging
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

LOGGER = logging.getLogger("check-repo-consistency")
ROOT = Path(__file__).resolve().parent.parent
CFG_ATTR_RE = re.compile(r"#\[cfg\((?:[^()]|\([^()]*\))*\)\]")
TEST_WORD_RE = re.compile(r"\btest\b")


def is_test_cfg_attr(line: str) -> bool:
    if line == "#[test]":
        return True
    match = CFG_ATTR_RE.search(line)
    return bool(match and TEST_WORD_RE.search(match.group(0)))


def configure_logging() -> None:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")


def tracked_files(root: Path) -> list[str]:
    output = subprocess.check_output(["git", "ls-files"], cwd=root, text=True)
    return [line for line in output.splitlines() if line]


def check_versions_and_members(root: Path) -> list[str]:
    errors: list[str] = []
    cargo_data = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    workspace_pkg = cargo_data.get("workspace", {}).get("package", {})
    expected_version = workspace_pkg.get("version")
    if not isinstance(expected_version, str) or not expected_version:
        return ["Cargo.toml missing [workspace.package].version"]

    for pkg_dir in ("webui", "vscode-ext"):
        pkg_path = root / pkg_dir / "package.json"
        pkg_json = json.loads(pkg_path.read_text(encoding="utf-8"))
        pkg_ver = pkg_json.get("version")
        if pkg_ver != expected_version:
            errors.append(
                f"{pkg_dir}/package.json version {pkg_ver!r} != Cargo workspace version {expected_version!r}"
            )

        lock_path = root / pkg_dir / "package-lock.json"
        lock_json = json.loads(lock_path.read_text(encoding="utf-8"))
        lock_ver = lock_json.get("version")
        root_pkg_ver = lock_json.get("packages", {}).get("", {}).get("version")
        if lock_ver != expected_version or root_pkg_ver != expected_version:
            errors.append(
                f"{pkg_dir}/package-lock.json version ({lock_ver!r} / {root_pkg_ver!r}) != {expected_version!r}"
            )

    members = cargo_data.get("workspace", {}).get("members", [])
    for member in members:
        manifest_path = root / str(member) / "Cargo.toml"
        if not manifest_path.is_file():
            errors.append(f"Workspace member missing Cargo.toml: {member}")
            continue
        member_data = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        version_cfg = member_data.get("package", {}).get("version")
        if version_cfg != {"workspace": True}:
            errors.append(f"{member}/Cargo.toml must set version.workspace = true (got {version_cfg!r})")
        lints_cfg = member_data.get("lints")
        if lints_cfg != {"workspace": True}:
            errors.append(f"{member}/Cargo.toml must set [lints] workspace = true")

    errors.extend(check_skill_versions(root, expected_version))
    errors.extend(check_udev_rules_version(root, expected_version))
    return errors


def check_udev_rules_version(root: Path, expected_version: str) -> list[str]:
    rules_path = root / "packaging" / "udev" / "69-haltd.rules"
    if not rules_path.is_file():
        return ["packaging/udev/69-haltd.rules not found"]
    text = rules_path.read_text(encoding="utf-8")
    match = re.search(r"^#\s*haltd-udev-version:\s*(\S+)", text, re.MULTILINE)
    if not match or match.group(1) != expected_version:
        got = match.group(1) if match else None
        return [
            f"packaging/udev/69-haltd.rules version {got!r} != Cargo workspace version {expected_version!r}"
        ]
    return []


def check_skill_versions(root: Path, expected_version: str) -> list[str]:
    errors: list[str] = []
    skill_md = root / "skills" / "haltd" / "SKILL.md"
    if not skill_md.is_file():
        return ["skills/haltd/SKILL.md not found"]
    text = skill_md.read_text(encoding="utf-8")
    fm_match = re.match(r"\A---\r?\n(.*?)\r?\n---\r?\n", text, re.DOTALL)
    if not fm_match:
        errors.append("skills/haltd/SKILL.md missing YAML frontmatter")
    else:
        frontmatter = fm_match.group(1)
        ver_match = re.search(
            r'^\s*version:\s*["\']?([^"\'\s#]+)["\']?', frontmatter, re.MULTILINE
        )
        if not ver_match or ver_match.group(1) != expected_version:
            got = ver_match.group(1) if ver_match else None
            errors.append(
                f"skills/haltd/SKILL.md version {got!r} != Cargo workspace version {expected_version!r}"
            )
        min_match = re.search(
            r'^\s*min_haltd_version:\s*["\']?([^"\'\s#]+)["\']?', frontmatter, re.MULTILINE
        )
        if min_match and min_match.group(1) != expected_version:
            errors.append(
                f"skills/haltd/SKILL.md min_haltd_version {min_match.group(1)!r} != {expected_version!r}"
            )

    capture_py = root / "skills" / "haltd" / "scripts" / "capture.py"
    if capture_py.is_file():
        cap_text = capture_py.read_text(encoding="utf-8")
        cap_match = re.search(
            r'^SKILL_VERSION\s*=\s*["\']([^"\']+)["\']', cap_text, re.MULTILINE
        )
        if not cap_match or cap_match.group(1) != expected_version:
            got = cap_match.group(1) if cap_match else None
            errors.append(
                f"skills/haltd/scripts/capture.py SKILL_VERSION {got!r} != {expected_version!r}"
            )

    return errors


def check_python_and_git_hygiene(root: Path, tracked: list[str]) -> list[str]:
    errors: list[str] = []

    for rel_path in tracked:
        parts = Path(rel_path).parts
        if "__pycache__" in parts or rel_path.endswith(".pyc"):
            errors.append(f"Compiled Python artifact tracked in git: {rel_path}")

    gitignore_lines = [
        line.strip()
        for line in (root / ".gitignore").read_text(encoding="utf-8").splitlines()
    ]
    for forbidden in ("/.github", ".github"):
        if forbidden in gitignore_lines:
            errors.append(f".gitignore must not ignore workflows ({forbidden!r})")

    py_files = [
        rel_path
        for rel_path in tracked
        if rel_path.endswith(".py") and Path(rel_path).parts[0] in {"skills", "scripts", "sdk"}
    ]
    if py_files:
        env = dict(os.environ)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        proc = subprocess.run(
            [sys.executable, "-m", "py_compile", *py_files],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            errors.append(f"Python syntax check failed:\n{proc.stderr.strip()}")

    return errors


def strip_rust_comments_and_literals(source: str) -> list[str]:
    """Return source lines with comments, strings, and char literals blanked out."""
    out: list[str] = []
    n = len(source)
    i = 0

    def emit_newlines(start: int, end: int) -> None:
        out.append("\n" * source[start:end].count("\n"))

    while i < n:
        ch = source[i]

        # Line comment
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            end = source.find("\n", i)
            if end == -1:
                break
            out.append("\n")
            i = end + 1
            continue

        # Nested block comment
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            start = i
            i += 2
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            emit_newlines(start, i)
            continue

        # Raw string literal: r"..." / r#"..."# / br#"..."#
        raw_start = i
        prefix_ok = i == 0 or not (source[i - 1].isalnum() or source[i - 1] == "_")
        if prefix_ok and (ch == "r" or (ch == "b" and i + 1 < n and source[i + 1] == "r")):
            j = i + (2 if ch == "b" else 1)
            hashes = 0
            while j < n and source[j] == "#":
                hashes += 1
                j += 1
            if j < n and source[j] == '"':
                j += 1
                closing = '"' + ("#" * hashes)
                end = source.find(closing, j)
                i = n if end == -1 else end + len(closing)
                emit_newlines(raw_start, i)
                continue

        # Regular or byte string literal
        if ch == '"' or (ch == "b" and prefix_ok and i + 1 < n and source[i + 1] == '"'):
            start = i
            i += 2 if ch == "b" else 1
            while i < n:
                if source[i] == "\\":
                    i += 2
                elif source[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            emit_newlines(start, i)
            continue

        # Character or byte-character literal (avoid lifetimes like 'a or 'static)
        if ch == "'":
            if i + 2 < n and source[i + 1] != "\\" and source[i + 1] != "'" and source[i + 2] == "'":
                i += 3
                continue
            if i + 1 < n and source[i + 1] == "\\":
                j = i + 2
                while j < n and source[j] not in {"'", "\n"}:
                    j += 1
                if j < n and source[j] == "'":
                    i = j + 1
                    continue

        out.append(ch)
        i += 1

    return "".join(out).splitlines()


def scan_crate_non_test_unwraps(root: Path) -> list[str]:
    errors: list[str] = []
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        return ["crates/ directory not found"]

    for crate_dir in sorted(p for p in crates_dir.iterdir() if p.is_dir()):
        src_dir = crate_dir / "src"
        if not src_dir.is_dir():
            continue
        for rs_path in sorted(src_dir.rglob("*.rs")):
            rel_to_src = rs_path.relative_to(src_dir)
            if (
                rs_path.name == "tests.rs"
                or rs_path.name.endswith("_tests.rs")
                or "tests" in rel_to_src.parts
            ):
                continue

            lines = strip_rust_comments_and_literals(rs_path.read_text(encoding="utf-8"))
            pending_cfg_test = False
            in_cfg_test_item = False
            brace_depth = 0

            for line_no, raw_line in enumerate(lines, start=1):
                stripped = raw_line.strip()
                if not stripped:
                    continue

                if in_cfg_test_item:
                    brace_depth += stripped.count("{") - stripped.count("}")
                    if brace_depth <= 0:
                        in_cfg_test_item = False
                        brace_depth = 0
                    continue

                if is_test_cfg_attr(stripped):
                    pending_cfg_test = True
                    continue

                if pending_cfg_test:
                    if stripped.startswith("#["):
                        continue
                    if "{" in stripped:
                        brace_depth = stripped.count("{") - stripped.count("}")
                        in_cfg_test_item = brace_depth > 0
                        pending_cfg_test = False
                        continue
                    if stripped.endswith(";"):
                        pending_cfg_test = False
                    continue

                if ".unwrap(" in stripped:
                    rel_file = rs_path.relative_to(root).as_posix()
                    errors.append(
                        f"{rel_file}:{line_no}: non-test .unwrap( is disallowed in library crates"
                    )

    return errors


def main() -> int:
    configure_logging()
    tracked = tracked_files(ROOT)
    errors: list[str] = []
    errors.extend(check_versions_and_members(ROOT))
    errors.extend(check_python_and_git_hygiene(ROOT, tracked))
    errors.extend(scan_crate_non_test_unwraps(ROOT))

    if errors:
        for err in errors:
            LOGGER.error("%s", err)
        return 1

    LOGGER.info(
        "Repository consistency checks passed (versions, workspace lints, Python scripts, .gitignore, 0 library .unwrap() calls)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
