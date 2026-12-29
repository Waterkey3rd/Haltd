#!/usr/bin/env python3
"""Read-only printf/ANSI log & key=value parser for Haltd RTT and UART byte streams."""

from __future__ import annotations

import base64
import json
import re
import sys
from typing import Any

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
KV_RE = re.compile(
    r"(?:^|[^A-Za-z0-9_.])([A-Za-z_][A-Za-z0-9_.]*)\s*[=:]\s*(-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?)"
)
LEVEL_RE = re.compile(
    r"^\s*(?:\[(E|ERR|ERROR|W|WARN|WARNING|I|INFO|D|DBG|DEBUG|TRACE)\]|(ERROR|WARN|INFO|DEBUG)[:\s])",
    re.IGNORECASE,
)
TARGET_RE = re.compile(r"^\s*\[([A-Za-z0-9_./:-]{1,32})\]\s*(.*)$")


def detect_level(text: str) -> tuple[str, str]:
    match = LEVEL_RE.match(text)
    if not match:
        return "info", text
    raw = (match.group(1) or match.group(2) or "info").upper()
    rest = text[match.end() :].lstrip()
    if raw in ("E", "ERR", "ERROR"):
        return "error", rest
    if raw in ("W", "WARN", "WARNING"):
        return "warn", rest
    if raw in ("D", "DBG", "DEBUG", "TRACE"):
        return "debug", rest
    return "info", rest


def parse_printf_line(raw_line: str) -> tuple[str, str, str, list[tuple[str, float]]]:
    clean = ANSI_RE.sub("", raw_line).rstrip("\r\n")
    level, body = detect_level(clean)
    target = ""
    tmatch = TARGET_RE.match(body)
    if tmatch:
        target = tmatch.group(1)
        body = tmatch.group(2)

    kvs: list[tuple[str, float]] = []
    for m in KV_RE.finditer(clean):
        name = m.group(1)
        tail = clean[m.end() :]
        if tail.startswith(".") or (
            m.group(2) in ("0", "-0") and tail[:1] in ("x", "X", "b", "B")
        ):
            continue
        try:
            val = float(m.group(2))
        except ValueError:
            continue
        kvs.append((name, val))
    return level, target, body, kvs


class PrintfParser:
    def __init__(self) -> None:
        self.streaming = False
        self.extract_kv = True
        self.prefix = "printf"
        self.buf = bytearray()
        self.line_t_ns = 0
        self.line_offset = 0
        self.line_channel = 0
        self.line_epoch = 0
        self.line_tq: dict[str, Any] = {"kind": "hostCaptureOnly"}
        self.span_seq = 0

    def reset_buf(self) -> None:
        self.buf.clear()

    def on_init(self, msg: dict[str, Any]) -> None:
        if not msg.get("readOnly", False):
            raise RuntimeError("printf-parser requires readOnly=true")
        self.streaming = bool(msg.get("streaming", False))
        cfg = msg.get("config") or {}
        self.extract_kv = bool(cfg.get("extractKv", True))
        self.prefix = str(cfg.get("signalPrefix", "printf")).strip() or "printf"

    def emit_line(self, out_lines: list[dict[str, Any]], end_offset: int) -> None:
        if not self.buf:
            return
        raw = self.buf.decode("utf-8", errors="replace")
        self.buf.clear()
        if not raw.strip():
            return
        level, target, message, kvs = parse_printf_line(raw)
        evidence = {
            "channel": self.line_channel,
            "byteOffsetStart": self.line_offset,
            "byteOffsetEnd": end_offset,
            "hostCaptureNs": self.line_t_ns,
            "timeQuality": self.line_tq,
        }
        out_lines.append(
            {
                "type": "tableRow",
                "tableId": "printf.logs",
                "tableName": "Printf Logs",
                "columns": ["level", "target", "message"],
                "row": {
                    "tNs": self.line_t_ns,
                    "clockEpoch": self.line_epoch,
                    "timeQuality": self.line_tq,
                    "cells": {"level": level, "target": target, "message": message},
                    "evidence": evidence,
                },
            }
        )
        if level == "error":
            self.span_seq += 1
            out_lines.append(
                {
                    "type": "span",
                    "span": {
                        "id": f"printf.err.{self.span_seq}",
                        "track": "printf.errors",
                        "startNs": self.line_t_ns,
                        "endNs": self.line_t_ns,
                        "label": message[:40] or "error",
                        "severity": "error",
                        "timeQuality": self.line_tq,
                        "detail": message,
                        "evidence": [evidence],
                    },
                }
            )
        if self.extract_kv:
            for name, val in kvs[:16]:
                tid = f"{self.prefix}.{name}"
                out_lines.append(
                    {
                        "type": "waveformPoint",
                        "trackId": tid,
                        "trackName": tid,
                        "unit": None,
                        "point": {
                            "tNs": self.line_t_ns,
                            "value": val,
                            "invalid": False,
                            "tentative": self.streaming,
                            "clockEpoch": self.line_epoch,
                            "timeQuality": self.line_tq,
                            "evidence": evidence,
                        },
                    }
                )

    def process_events(self, events: list[dict[str, Any]]) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for ev in events:
            kind = ev.get("kind")
            if kind in ("gap", "reset", "clockReanchor"):
                self.reset_buf()
                continue
            if kind == "end":
                self.emit_line(out, self.line_offset + len(self.buf))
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
                    self.line_channel = ch
                    self.line_offset = base_off + idx
                    self.line_t_ns = t_ns
                    self.line_epoch = epoch
                    self.line_tq = tq
                if b == 0x0A:  # '\n'
                    self.emit_line(out, base_off + idx + 1)
                elif b != 0x0D:  # skip '\r'
                    if len(self.buf) < 4096:
                        self.buf.append(b)
        return out


def main() -> None:
    parser = PrintfParser()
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
            out: list[dict[str, Any]] = []
            parser.emit_line(out, parser.line_offset + len(parser.buf))
            for rec in out:
                sys.stdout.write(json.dumps(rec, separators=(",", ":"), sort_keys=True) + "\n")
            sys.stdout.write('{"type":"done"}\n')
            sys.stdout.flush()
            return


if __name__ == "__main__":
    main()
