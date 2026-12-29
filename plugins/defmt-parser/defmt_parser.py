#!/usr/bin/env python3
"""Read-only defmt binary log parser for Haltd RTT and UART byte streams.

Supports:
1. Streaming chunk-invariant rzCOBS frame splitting (0x00 frame delimiter).
2. Automatic ELF path reception from Haltd `init.context.elfPath`.
3. Decoding via `defmt-print --elf <elf>` when installed on host, deterministic
   `config.defmtTable` string-table lookup for tests, or structured hex frame
   fallback with a read-only DiagnosticCard when no `.defmt` decoder is installed.
"""

from __future__ import annotations

import base64
import json
import pathlib
import shutil
import subprocess
import sys
from typing import Any


def decode_rzcobs(encoded: bytes) -> bytes:
    """Decode one reverse zero-compressing COBS (rzCOBS) frame (without trailing 0x00).

    Follows dirbaio/rzcobs wire layout:
    - `0x01..=0x7F`: 7-byte bitmap (1-bit = 0x00, 0-bit = literal byte; bit6=first, bit0=last)
    - `0x80..=0xFE`: `(b & 0x7F) + 7` non-zero bytes followed by an implicit 0x00
    - `0xFF`: 134 non-zero bytes without an implicit 0x00
    """
    if not encoded:
        return b""
    out = bytearray()
    i = len(encoded) - 1
    while i >= 0:
        b = encoded[i]
        i -= 1
        if b == 0xFF:
            for _ in range(134):
                if i < 0:
                    break
                out.append(encoded[i])
                i -= 1
        elif b >= 0x80:
            out.append(0x00)
            count = (b & 0x7F) + 7
            for _ in range(count):
                if i < 0:
                    break
                out.append(encoded[i])
                i -= 1
        elif b >= 0x01:
            for bit in range(7):
                if (b >> bit) & 1:
                    out.append(0x00)
                elif i >= 0:
                    out.append(encoded[i])
                    i -= 1
    out.reverse()
    return bytes(out)


def decode_uleb128(data: bytes, offset: int = 0) -> tuple[int, int]:
    """Decode an unsigned LEB128 integer starting at `offset`, returning `(value, next_offset)`."""
    val = 0
    shift = 0
    idx = offset
    while idx < len(data):
        byte = data[idx]
        idx += 1
        val |= (byte & 0x7F) << shift
        if (byte & 0x80) == 0:
            return val, idx
        shift += 7
        if shift > 63:
            break
    return val, idx


class DefmtParser:
    def __init__(self) -> None:
        self.streaming = False
        self.elf_path: str | None = None
        self.encoding = "rzcobs"
        self.defmt_table: dict[int, dict[str, Any]] = {}
        self.defmt_print_bin: str | None = shutil.which("defmt-print")
        self.buf = bytearray()
        self.frame_t_ns = 0
        self.frame_off = 0
        self.frame_ch = 0
        self.frame_epoch = 0
        self.frame_tq: dict[str, Any] = {"kind": "hostCaptureOnly"}
        self.emitted_diag = False

    def on_init(self, msg: dict[str, Any]) -> None:
        if not msg.get("readOnly", False):
            raise RuntimeError("defmt-parser requires readOnly=true")
        self.streaming = bool(msg.get("streaming", False))
        cfg = msg.get("config") or {}
        ctx = msg.get("context") or {}
        self.elf_path = ctx.get("elfPath") or cfg.get("elfPath")
        self.encoding = str(cfg.get("encoding", "rzcobs")).lower()
        raw_table = cfg.get("defmtTable") or {}
        self.defmt_table = {int(k): dict(v) for k, v in raw_table.items()}

    def _decode_with_defmt_print(self, wire_frame_with_zero: bytes) -> list[tuple[str, str, str]]:
        if not self.defmt_print_bin or not self.elf_path or not pathlib.Path(self.elf_path).is_file():
            return []
        try:
            proc = subprocess.run(
                [self.defmt_print_bin, "-e", self.elf_path],
                input=wire_frame_with_zero,
                capture_output=True,
                timeout=1.5,
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            return []
        if proc.returncode != 0 or not proc.stdout:
            return []
        lines: list[tuple[str, str, str]] = []
        for raw in proc.stdout.decode("utf-8", errors="replace").splitlines():
            text = raw.strip()
            if not text:
                continue
            level = "info"
            upper = text.upper()
            if upper.startswith("ERROR") or "[ERROR]" in upper:
                level = "error"
            elif upper.startswith("WARN") or "[WARN]" in upper:
                level = "warn"
            elif upper.startswith("DEBUG") or upper.startswith("TRACE"):
                level = "debug"
            lines.append((level, "defmt", text))
        return lines

    def _decode_frame(self, raw_frame: bytes, end_offset: int, out: list[dict[str, Any]]) -> None:
        if not raw_frame:
            return
        evidence = {
            "channel": self.frame_ch,
            "byteOffsetStart": self.frame_off,
            "byteOffsetEnd": end_offset,
            "hostCaptureNs": self.frame_t_ns,
            "timeQuality": self.frame_tq,
        }

        # 1. Try external `defmt-print` with active ELF if available.
        decoded_lines = self._decode_with_defmt_print(raw_frame + b"\x00")
        if decoded_lines:
            for level, target, text in decoded_lines:
                out.append(self._row(level, target, text, "", evidence))
            return

        # 2. Decode rzCOBS payload & index.
        payload = decode_rzcobs(raw_frame) if self.encoding == "rzcobs" else raw_frame
        if not payload:
            return
        index, pos = decode_uleb128(payload, 0)
        args_hex = payload[pos:].hex()

        # 3. Deterministic config.defmtTable lookup (used for offline fixtures & custom tables).
        if index in self.defmt_table:
            entry = self.defmt_table[index]
            level = str(entry.get("level", "info"))
            loc = str(entry.get("location", ""))
            fmt = str(entry.get("format", f"idx={index}"))
            msg = f"{fmt} [{args_hex}]".strip() if args_hex else fmt
            out.append(self._row(level, "defmt", msg, loc, evidence))
            return

        # 4. Graceful diagnostic + structured frame inspection fallback.
        if not self.emitted_diag:
            self.emitted_diag = True
            reason = (
                "No `defmt-print` binary on PATH; displaying decoded rzCOBS frame indices."
                if not self.defmt_print_bin
                else f"ELF {self.elf_path!r} unavailable or missing .defmt symbols; displaying raw frame indices."
            )
            out.append(
                {
                    "type": "diagnostic",
                    "card": {
                        "id": "defmt.decoder_notice",
                        "title": "defmt symbol table not active",
                        "severity": "warn",
                        "tNs": self.frame_t_ns,
                        "summary": reason,
                        "metrics": {"elfPath": self.elf_path or "", "encoding": self.encoding},
                        "evidence": [evidence],
                        "note": "Install `defmt-print` (cargo install defmt-print) and bind a defmt-enabled ELF, or pass config.defmtTable.",
                    },
                }
            )
        out.append(
            self._row(
                "info",
                "defmt",
                f"frame#{index} payload={args_hex or '(empty)'}",
                self.elf_path or "",
                evidence,
            )
        )

    def _row(
        self,
        level: str,
        target: str,
        message: str,
        location: str,
        evidence: dict[str, Any],
    ) -> dict[str, Any]:
        return {
            "type": "tableRow",
            "tableId": "defmt.logs",
            "tableName": "defmt Logs",
            "columns": ["level", "target", "message", "location"],
            "row": {
                "tNs": self.frame_t_ns,
                "clockEpoch": self.frame_epoch,
                "timeQuality": self.frame_tq,
                "cells": {
                    "level": level,
                    "target": target,
                    "message": message,
                    "location": location,
                },
                "evidence": evidence,
            },
        }

    def process_events(self, events: list[dict[str, Any]]) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for ev in events:
            kind = ev.get("kind")
            if kind in ("gap", "reset", "clockReanchor"):
                self.buf.clear()
                continue
            if kind != "bytes":
                continue
            data = base64.b64decode(ev["dataBase64"])
            ch = int(ev["channel"])
            base_off = int(ev["byteOffset"])
            t_ns = int(ev["hostCaptureNs"])
            epoch = int(ev.get("clockEpoch", 0))
            tq = dict(ev.get("timeQuality", {"kind": "hostCaptureOnly"}))
            for idx, b in enumerate(data):
                if not self.buf:
                    self.frame_ch = ch
                    self.frame_off = base_off + idx
                    self.frame_t_ns = t_ns
                    self.frame_epoch = epoch
                    self.frame_tq = tq
                if b == 0x00:
                    frame = bytes(self.buf)
                    self.buf.clear()
                    self._decode_frame(frame, base_off + idx + 1, out)
                elif len(self.buf) < 4096:
                    self.buf.append(b)
        return out


def main() -> None:
    parser = DefmtParser()
    for line in sys.stdin:
        stripped = line.strip()
        if not stripped:
            continue
        msg = json.loads(stripped)
        mtype = msg.get("type")
        if mtype == "init":
            parser.on_init(msg)
        elif mtype == "batch":
            for rec in parser.process_events(msg.get("events", [])):
                sys.stdout.write(json.dumps(rec, separators=(",", ":"), sort_keys=True) + "\n")
            if parser.streaming:
                sys.stdout.write('{"type":"batchDone"}\n')
            sys.stdout.flush()
        elif mtype == "finish":
            sys.stdout.write('{"type":"done"}\n')
            sys.stdout.flush()
            return


if __name__ == "__main__":
    main()
