#!/usr/bin/env python3
"""Reference custom binary protocol parser (simultaneous logs + waveforms + spans).

Wire packet layout:
  [0]     0xAA (sync0)
  [1]     0x55 (sync1)
  [2]     msg_type (0x01 = log event, 0x02 = dual-f32 telemetry)
  [3]     seq (u8 monotonic counter)
  [4]     payload_len (u8, 0..240)
  [5..5+len] payload:
          - msg_type 0x01: u8 level (0=debug,1=info,2=warn,3=error), u16le code, utf8 message
          - msg_type 0x02: f32le ch0, f32le ch1
  [5+len] crc8 (SMBUS poly=0x07 over bytes [2..5+len])
"""

from __future__ import annotations

import base64
import json
import struct
import sys
from typing import Any

SYNC = b"\xaa\x55"
LEVEL_NAMES = {0: "debug", 1: "info", 2: "warn", 3: "error"}


def crc8_smbus(data: bytes) -> int:
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if (crc & 0x80) else (crc << 1) & 0xFF
    return crc


def build_log_packet(seq: int, level: int, code: int, message: str) -> bytes:
    """Helper for tests & firmware generators."""
    payload = struct.pack("<BH", level, code) + message.encode("utf-8")
    body = bytes([0x01, seq & 0xFF, len(payload)]) + payload
    return SYNC + body + bytes([crc8_smbus(body)])


def build_telemetry_packet(seq: int, ch0: float, ch1: float) -> bytes:
    """Helper for tests & firmware generators."""
    payload = struct.pack("<ff", ch0, ch1)
    body = bytes([0x02, seq & 0xFF, len(payload)]) + payload
    return SYNC + body + bytes([crc8_smbus(body)])


class CustomProtoParser:
    def __init__(self) -> None:
        self.streaming = False
        self.alert_threshold = 10.0
        self.buf = bytearray()
        self.meta: list[tuple[int, int, int, int, dict[str, Any]]] = []
        self.last_seq: int | None = None
        self.span_id = 0

    def reset_state(self) -> None:
        self.buf.clear()
        self.meta.clear()
        self.last_seq = None

    def on_init(self, msg: dict[str, Any]) -> None:
        if not msg.get("readOnly", False):
            raise RuntimeError("custom-proto-parser requires readOnly=true")
        self.streaming = bool(msg.get("streaming", False))
        cfg = msg.get("config") or {}
        self.alert_threshold = float(cfg.get("alertThreshold", 10.0))

    def _consume(self, count: int) -> None:
        del self.buf[:count]
        del self.meta[:count]

    def _drain_frames(self, out: list[dict[str, Any]]) -> None:
        while len(self.buf) >= 6:
            if self.buf[0] != 0xAA or self.buf[1] != 0x55:
                self._consume(1)
                continue
            payload_len = self.buf[4]
            if payload_len > 240:
                self._consume(2)
                continue
            total = 6 + payload_len
            if len(self.buf) < total:
                return
            body = bytes(self.buf[2 : 5 + payload_len])
            expected_crc = self.buf[5 + payload_len]
            if crc8_smbus(body) != expected_crc:
                self._consume(2)
                continue

            ch, start_off, t_ns, epoch, tq = self.meta[0]
            end_off = start_off + total
            msg_type = body[0]
            seq = body[1]
            payload = body[3:]
            self._consume(total)

            evidence = {
                "channel": ch,
                "byteOffsetStart": start_off,
                "byteOffsetEnd": end_off,
                "hostCaptureNs": t_ns,
                "timeQuality": tq,
            }

            if self.last_seq is not None:
                delta = (seq - self.last_seq) & 0xFF
                if delta > 1:
                    out.append(
                        {
                            "type": "warning",
                            "message": f"custom-proto lost {delta - 1} packet(s) before seq={seq}",
                        }
                    )
            self.last_seq = seq

            if msg_type == 0x01 and len(payload) >= 3:
                lvl_code, code = struct.unpack_from("<BH", payload, 0)
                level = LEVEL_NAMES.get(lvl_code, "info")
                text = payload[3:].decode("utf-8", errors="replace")
                out.append(
                    {
                        "type": "tableRow",
                        "tableId": "proto.logs",
                        "tableName": "Custom Protocol Logs",
                        "columns": ["level", "target", "message", "code", "seq"],
                        "row": {
                            "tNs": t_ns,
                            "clockEpoch": epoch,
                            "timeQuality": tq,
                            "cells": {
                                "level": level,
                                "target": "proto",
                                "message": text,
                                "code": f"0x{code:04X}",
                                "seq": seq,
                            },
                            "evidence": evidence,
                        },
                    }
                )
                if level == "error":
                    self.span_id += 1
                    out.append(
                        {
                            "type": "span",
                            "span": {
                                "id": f"proto.err.{self.span_id}",
                                "track": "proto.alerts",
                                "startNs": t_ns,
                                "endNs": t_ns,
                                "label": f"ERR 0x{code:04X}",
                                "severity": "error",
                                "timeQuality": tq,
                                "detail": text,
                                "evidence": [evidence],
                            },
                        }
                    )
            elif msg_type == 0x02 and len(payload) >= 8:
                ch0, ch1 = struct.unpack_from("<ff", payload, 0)
                for tid, val in (("proto.ch0", ch0), ("proto.ch1", ch1)):
                    out.append(
                        {
                            "type": "waveformPoint",
                            "trackId": tid,
                            "trackName": tid,
                            "unit": None,
                            "point": {
                                "tNs": t_ns,
                                "value": float(val),
                                "invalid": False,
                                "tentative": self.streaming,
                                "clockEpoch": epoch,
                                "timeQuality": tq,
                                "evidence": evidence,
                            },
                        }
                    )
                if abs(ch0) >= self.alert_threshold:
                    self.span_id += 1
                    out.append(
                        {
                            "type": "span",
                            "span": {
                                "id": f"proto.alert.{self.span_id}",
                                "track": "proto.alerts",
                                "startNs": t_ns,
                                "endNs": t_ns,
                                "label": f"ch0={ch0:.2f}",
                                "severity": "warn",
                                "timeQuality": tq,
                                "detail": f"proto.ch0 ({ch0:.3f}) >= {self.alert_threshold:.3f}",
                                "evidence": [evidence],
                            },
                        }
                    )

    def process_events(self, events: list[dict[str, Any]]) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for ev in events:
            kind = ev.get("kind")
            if kind in ("gap", "reset", "clockReanchor"):
                self.reset_state()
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
                self.buf.append(b)
                self.meta.append((ch, base_off + idx, t_ns, epoch, tq))
            self._drain_frames(out)
        return out


def main() -> None:
    parser = CustomProtoParser()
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
