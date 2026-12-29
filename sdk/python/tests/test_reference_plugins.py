"""Unit & chunk-invariance tests for built-in reference plugins."""

from __future__ import annotations

import base64
import importlib.util
import pathlib
import unittest
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[3]


def _load_module(rel_path: str, name: str) -> Any:
    spec = importlib.util.spec_from_file_location(name, REPO_ROOT / rel_path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _chunk_bytes(payload: bytes, chunk_size: int, channel: int = 100) -> list[dict[str, Any]]:
    events: list[dict[str, Any]] = []
    for off in range(0, len(payload), chunk_size):
        piece = payload[off : off + chunk_size]
        events.append(
            {
                "kind": "bytes",
                "channel": channel,
                "byteOffset": off,
                "hostCaptureNs": 1_000_000,
                "clockEpoch": 0,
                "timeQuality": {"kind": "hostCaptureOnly"},
                "readBoundary": True,
                "dataBase64": base64.b64encode(piece).decode("ascii"),
            }
        )
    events.append({"kind": "end", "hostTimeNs": 1_000_000})
    return events


class ReferencePluginsTest(unittest.TestCase):
    def test_printf_parser_extracts_logs_kv_and_spans_invariantly(self) -> None:
        mod = _load_module("plugins/printf-parser/printf_parser.py", "printf_parser")
        stream = (
            b"\x1b[32m[I] [foc] speed=120.5 iq=1.75\r\n"
            b"[E] [drv] overcurrent fault code=42\n"
        )
        outputs = []
        for size in (1, 7, 1024):
            p = mod.PrintfParser()
            p.on_init({"readOnly": True, "streaming": False, "config": {}})
            outputs.append(p.process_events(_chunk_bytes(stream, size)))
        self.assertEqual(outputs[0], outputs[1])
        self.assertEqual(outputs[1], outputs[2])

        rows = [r for r in outputs[0] if r["type"] == "tableRow"]
        wfs = [r for r in outputs[0] if r["type"] == "waveformPoint"]
        spans = [r for r in outputs[0] if r["type"] == "span"]
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["row"]["cells"]["level"], "info")
        self.assertEqual(rows[0]["row"]["cells"]["target"], "foc")
        self.assertEqual(rows[1]["row"]["cells"]["level"], "error")
        self.assertEqual({w["trackId"] for w in wfs}, {"printf.speed", "printf.iq", "printf.code"})
        self.assertEqual(len(spans), 1)

    def test_defmt_parser_rzcobs_and_table_decode_invariantly(self) -> None:
        mod = _load_module("plugins/defmt-parser/defmt_parser.py", "defmt_parser")
        # rzCOBS 7-byte bitmap 0x3F (0b0011_1111): bit6=0 (literal byte at index 0), bits0..5=1 (six 0x00s).
        raw_stream = bytes([0x03, 0x3F, 0x00, 0x07, 0x3F, 0x00])
        cfg = {
            "defmtTable": {
                "3": {"level": "info", "format": "motor init ok", "location": "main.rs:12"},
                "7": {"level": "error", "format": "bus uvlo", "location": "power.rs:88"},
            }
        }
        outputs = []
        for size in (1, 2, 64):
            p = mod.DefmtParser()
            p.defmt_print_bin = None  # deterministic table path
            p.on_init({"readOnly": True, "streaming": False, "config": cfg, "context": {"elfPath": "/tmp/fw.elf"}})
            self.assertEqual(p.elf_path, "/tmp/fw.elf")
            outputs.append(p.process_events(_chunk_bytes(raw_stream, size)))
        self.assertEqual(outputs[0], outputs[1])
        self.assertEqual(outputs[1], outputs[2])
        self.assertEqual(len(outputs[0]), 2)
        self.assertIn("motor init ok", outputs[0][0]["row"]["cells"]["message"])
        self.assertEqual(outputs[0][1]["row"]["cells"]["level"], "error")

    def test_custom_proto_parser_emits_logs_waveforms_and_spans_invariantly(self) -> None:
        mod = _load_module("plugins/custom-proto-parser/custom_proto_parser.py", "custom_proto_parser")
        stream = (
            b"\x00\x99"  # leading noise skipped cleanly
            + mod.build_log_packet(1, 1, 0x0010, "boot ok")
            + mod.build_telemetry_packet(2, 12.5, -3.25)
            + mod.build_log_packet(3, 3, 0xDEAD, "overtemp")
        )
        outputs = []
        for size in (1, 5, 256):
            p = mod.CustomProtoParser()
            p.on_init({"readOnly": True, "streaming": False, "config": {"alertThreshold": 10.0}})
            outputs.append(p.process_events(_chunk_bytes(stream, size)))
        self.assertEqual(outputs[0], outputs[1])
        self.assertEqual(outputs[1], outputs[2])

        rows = [r for r in outputs[0] if r["type"] == "tableRow"]
        wfs = [r for r in outputs[0] if r["type"] == "waveformPoint"]
        spans = [r for r in outputs[0] if r["type"] == "span"]
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["row"]["cells"]["message"], "boot ok")
        self.assertEqual(rows[1]["row"]["cells"]["code"], "0xDEAD")
        self.assertEqual(len(wfs), 2)
        self.assertAlmostEqual(wfs[0]["point"]["value"], 12.5, places=4)
        self.assertAlmostEqual(wfs[1]["point"]["value"], -3.25, places=4)
        self.assertEqual(len(spans), 2)  # 1 threshold alert + 1 error log span


if __name__ == "__main__":
    unittest.main()
