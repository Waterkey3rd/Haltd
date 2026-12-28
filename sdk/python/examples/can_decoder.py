#!/usr/bin/env python3
"""Example third-party read-only Python CAN-over-RTT decoder (Gate H reference).

Demonstrates adding a brand-new CAN waveform, decoded frame table, anomaly spans,
and summary diagnostic card without modifying the Haltd kernel, gateway, or WebUI.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import struct
import sys
from typing import Any, Sequence

# Allow direct subprocess invocation from manifest without pip installation.
SDK_ROOT = Path(__file__).resolve().parent.parent
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from haltd_operator import (  # noqa: E402
    BuildChangedEvent,
    BytesEvent,
    ClockReanchorEvent,
    DerivedSink,
    EndEvent,
    EvidenceRef,
    GapEvent,
    InitContext,
    InputEvent,
    ReadOnlyOperator,
    ResetEvent,
    TIME_QUALITY_HOST_ONLY,
    run_operator,
)


@dataclass(frozen=True)
class _StampedByte:
    byte: int
    byte_offset: int
    host_capture_ns: int
    clock_epoch: int
    time_quality: dict[str, Any]


class PythonCanDecoder(ReadOnlyOperator):
    """Stateful cross-batch CAN frame decoder (`AA 55 <id:u32le> <dlc:u8> <payload> <xor>`)."""

    def __init__(self, channel: int = 2) -> None:
        self._channel = channel
        self._buf: list[_StampedByte] = []
        self._frames_ok = 0
        self._crc_errors = 0
        self._gaps_seen = 0
        self._host_only_seen = False

    def on_init(self, ctx: InitContext) -> None:
        if "channel" in ctx.config:
            self._channel = int(ctx.config["channel"])

    def process_batch(self, events: Sequence[InputEvent], sink: DerivedSink) -> None:
        for ev in events:
            if isinstance(ev, BytesEvent) and ev.channel == self._channel:
                for idx, byte_val in enumerate(ev.data):
                    self._buf.append(
                        _StampedByte(
                            byte=byte_val,
                            byte_offset=ev.byte_offset + idx,
                            host_capture_ns=ev.host_capture_ns,
                            clock_epoch=ev.clock_epoch,
                            time_quality=ev.time_quality,
                        )
                    )
                self._drain_frames(sink)
            elif isinstance(ev, GapEvent) and (ev.channel is None or ev.channel == self._channel):
                self._buf.clear()
                self._gaps_seen += 1
                missed_str = str(ev.missed) if ev.missed is not None else "unknown"
                sink.emit_span(
                    span_id=f"can.gap.{ev.host_time_ns}.{self._gaps_seen}",
                    track="can.anomalies",
                    start_ns=ev.host_time_ns,
                    end_ns=ev.host_time_ns,
                    label="RTT byte gap",
                    severity="warn",
                    time_quality=TIME_QUALITY_HOST_ONLY,
                    detail=f"partial frame cleared on gap ({ev.reason}, missed={missed_str})",
                )
            elif isinstance(ev, (ResetEvent, ClockReanchorEvent, BuildChangedEvent, EndEvent)):
                self._buf.clear()

    def on_finish(self, sink: DerivedSink) -> None:
        self._buf.clear()
        note = (
            "Input carries HostCaptureOnly timestamps; 2 ms CAN bus jitter claims are not supported."
            if self._host_only_seen
            else "All frames carried target-synced timestamps."
        )
        sink.emit_diagnostic(
            card_id="can.summary",
            title="CAN Frame Decoder Summary",
            severity="warn" if self._crc_errors > 0 else "info",
            summary=(
                f"Decoded {self._frames_ok} valid CAN frames "
                f"({self._crc_errors} checksum errors, {self._gaps_seen} gaps)"
            ),
            metrics={
                "framesOk": self._frames_ok,
                "crcErrors": self._crc_errors,
                "gapsSeen": self._gaps_seen,
            },
            note=note,
        )

    def _drain_frames(self, sink: DerivedSink) -> None:
        i = 0
        buf = self._buf
        n = len(buf)
        while i < n:
            if buf[i].byte != 0xAA:
                i += 1
                continue
            if i + 1 >= n:
                break
            if buf[i + 1].byte != 0x55:
                i += 1
                continue
            if i + 7 > n:
                break
            dlc = buf[i + 6].byte
            if dlc > 8:
                i += 1
                continue
            frame_len = 8 + dlc
            if i + frame_len > n:
                break

            xor_val = dlc
            for b in buf[i + 2 : i + 6]:
                xor_val ^= b.byte
            for b in buf[i + 7 : i + 7 + dlc]:
                xor_val ^= b.byte
            crc = buf[i + frame_len - 1].byte
            first = buf[i]
            last = buf[i + frame_len - 1]
            if first.time_quality.get("kind") != "targetSynced":
                self._host_only_seen = True

            ev_ref = EvidenceRef(
                channel=self._channel,
                byte_offset_start=first.byte_offset,
                byte_offset_end=last.byte_offset + 1,
                host_capture_ns=first.host_capture_ns,
                time_quality=first.time_quality,
            )
            if xor_val != crc:
                self._crc_errors += 1
                sink.emit_span(
                    span_id=f"can.crc_err.{first.byte_offset}",
                    track="can.anomalies",
                    start_ns=first.host_capture_ns,
                    end_ns=last.host_capture_ns,
                    label="CAN checksum error",
                    severity="error",
                    time_quality=first.time_quality,
                    detail=(
                        f"expected xor 0x{xor_val:02x}, got 0x{crc:02x} "
                        f"at byte_offset {first.byte_offset}"
                    ),
                    evidence=(ev_ref,),
                )
                i += 1
                continue

            can_id = struct.unpack("<I", bytes(b.byte for b in buf[i + 2 : i + 6]))[0]
            payload = bytes(b.byte for b in buf[i + 7 : i + 7 + dlc])
            torque_nm: float | None = None
            if len(payload) >= 2:
                raw_i16 = struct.unpack("<h", payload[:2])[0]
                torque_nm = raw_i16 * 0.01

            sink.emit_waveform_point(
                track_id="can.torque_nm",
                track_name="CAN Torque",
                unit="Nm",
                t_ns=first.host_capture_ns,
                value=torque_nm,
                clock_epoch=first.clock_epoch,
                time_quality=first.time_quality,
                evidence=ev_ref,
            )
            sink.emit_table_row(
                table_id="can.frames",
                table_name="Decoded CAN Frames",
                columns=("canId", "dlc", "payloadHex", "torqueNm"),
                t_ns=first.host_capture_ns,
                clock_epoch=first.clock_epoch,
                time_quality=first.time_quality,
                cells={
                    "canId": f"0x{can_id:03X}",
                    "dlc": dlc,
                    "payloadHex": payload.hex(),
                    "torqueNm": torque_nm,
                },
                evidence=ev_ref,
            )
            self._frames_ok += 1
            i += frame_len

        if i > 0:
            del self._buf[:i]


def main() -> None:
    run_operator(PythonCanDecoder())


if __name__ == "__main__":
    main()
