"""Pure-stdlib unit tests for the Haltd M3 read-only Python Operator SDK and examples."""

from __future__ import annotations

from pathlib import Path
import struct
import sys
import unittest

SDK_ROOT = Path(__file__).resolve().parent.parent
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from examples.can_decoder import PythonCanDecoder  # noqa: E402
from examples.sync_u16_decoder import PythonSyncU16Decoder  # noqa: E402
from haltd_operator import (  # noqa: E402
    BytesEvent,
    EndEvent,
    GapEvent,
    InputEvent,
    ResetEvent,
    TIME_QUALITY_HOST_ONLY,
    run_operator_in_memory,
)


def _encode_can(can_id: int, payload: bytes) -> bytes:
    dlc = len(payload)
    header = struct.pack("<IB", can_id, dlc)
    xor_val = 0
    for b in header + payload:
        xor_val ^= b
    return b"\xAA\x55" + header + payload + bytes((xor_val,))


def _chunk_bytes(raw: bytes, chunk_size: int, channel: int = 3, base_off: int = 0) -> list[BytesEvent]:
    events: list[BytesEvent] = []
    pos = 0
    while pos < len(raw):
        piece = raw[pos : pos + chunk_size]
        events.append(
            BytesEvent(
                channel=channel,
                byte_offset=base_off + pos,
                host_capture_ns=1_000_000,
                raw_tick=None,
                clock_epoch=0,
                time_quality=dict(TIME_QUALITY_HOST_ONLY),
                read_boundary=(pos == 0),
                data=piece,
            )
        )
        pos += chunk_size
    return events


class TestReadOnlyPythonSdk(unittest.TestCase):
    def test_sync_u16_chunk_invariance_1_3_7_whole(self) -> None:
        raw = bytes([0xAA, 0x55, 0x00, 0x00, 0xAA, 0x55, 0x34, 0x12])
        baseline = run_operator_in_memory(
            PythonSyncU16Decoder(channel=3),
            [[*_chunk_bytes(raw, len(raw)), EndEvent(host_time_ns=1_000_000)]],
        )
        values = [m["point"]["value"] for m in baseline if m["type"] == "waveformPoint"]
        self.assertEqual(values, [0.0, 4660.0])

        for chunk_sz in (1, 3, 7):
            batched: list[list[InputEvent]] = [[ev] for ev in _chunk_bytes(raw, chunk_sz)]
            batched.append([EndEvent(host_time_ns=1_000_000)])
            got = run_operator_in_memory(PythonSyncU16Decoder(channel=3), batched)
            self.assertEqual(got, baseline, f"mismatch at chunk_size={chunk_sz}")

    def test_sync_u16_gap_reset_noise_and_tail(self) -> None:
        batches: list[list[InputEvent]] = [
            [
                BytesEvent(
                    channel=3,
                    byte_offset=0,
                    host_capture_ns=100,
                    raw_tick=None,
                    clock_epoch=0,
                    time_quality=dict(TIME_QUALITY_HOST_ONLY),
                    read_boundary=True,
                    data=bytes([0x99, 0xAA, 0x55, 0x34]),
                ),
                GapEvent(channel=3, source_id=None, host_time_ns=200, missed=4, reason="drop"),
                BytesEvent(
                    channel=3,
                    byte_offset=8,
                    host_capture_ns=300,
                    raw_tick=None,
                    clock_epoch=0,
                    time_quality=dict(TIME_QUALITY_HOST_ONLY),
                    read_boundary=True,
                    data=bytes([0x12, 0xAA, 0x55, 0x78]),
                ),
                ResetEvent(host_time_ns=400),
                BytesEvent(
                    channel=3,
                    byte_offset=12,
                    host_capture_ns=500,
                    raw_tick=None,
                    clock_epoch=0,
                    time_quality=dict(TIME_QUALITY_HOST_ONLY),
                    read_boundary=True,
                    data=bytes([0x56, 0xAA, 0x55, 0x05, 0x00, 0xAA, 0x55, 0x99]),
                ),
                EndEvent(host_time_ns=600),
            ]
        ]
        out = run_operator_in_memory(PythonSyncU16Decoder(channel=3), batches)
        points = [m["point"] for m in out if m["type"] == "waveformPoint"]
        self.assertEqual([p["value"] for p in points], [5.0])
        self.assertEqual(points[0]["timeQuality"], TIME_QUALITY_HOST_ONLY)

    def test_can_decoder_emits_waveform_table_spans_and_diagnostic(self) -> None:
        f1 = _encode_can(0x201, struct.pack("<h", 250))  # 2.50 Nm
        bad = bytearray(_encode_can(0x201, struct.pack("<h", 100)))
        bad[-1] ^= 0xFF
        raw = b"\xDE\xAD" + f1 + bytes(bad) + b"\xAA\x55\x01"
        baseline = run_operator_in_memory(
            PythonCanDecoder(channel=2),
            [[*_chunk_bytes(raw, len(raw), channel=2), EndEvent(host_time_ns=1_000_000)]],
        )
        byte_by_byte = run_operator_in_memory(
            PythonCanDecoder(channel=2),
            [[ev] for ev in _chunk_bytes(raw, 1, channel=2)] + [[EndEvent(host_time_ns=1_000_000)]],
        )
        self.assertEqual(byte_by_byte, baseline)
        self.assertEqual(
            [m["point"]["value"] for m in baseline if m["type"] == "waveformPoint"],
            [2.5],
        )
        self.assertEqual(len([m for m in baseline if m["type"] == "tableRow"]), 1)
        self.assertEqual(len([m for m in baseline if m["type"] == "span"]), 1)
        self.assertEqual(len([m for m in baseline if m["type"] == "diagnostic"]), 1)


if __name__ == "__main__":
    unittest.main()
