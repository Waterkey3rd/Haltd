#!/usr/bin/env python3
"""Minimal read-only Python cross-batch 4-byte framing decoder (`AA 55 <u16 LE>`).

Reference Python counterpart verifying identical output to Rust `SyncU16FrameDecoder`:
- Byte-by-byte, split-header, and whole-batch inputs produce identical decoded values.
- `Gap`, `Reset`, `ClockReanchor`, and `BuildChanged` immediately drop partial state.
- Trailing incomplete bytes at `End` are discarded without zero-padding.
- Preserves raw `timeQuality` without fabricating bus timing precision.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import struct
import sys
from typing import Any, Sequence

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
    run_operator,
)


@dataclass(frozen=True)
class _StampedByte:
    byte: int
    byte_offset: int
    host_capture_ns: int
    clock_epoch: int
    time_quality: dict[str, Any]


class PythonSyncU16Decoder(ReadOnlyOperator):
    """Decode 4-byte `AA 55 <u16 LE>` frames with strict discontinuity fencing."""

    def __init__(self, channel: int = 3) -> None:
        self._channel = channel
        self._buf: list[_StampedByte] = []
        self._frames_decoded = 0
        self._resync_drops = 0
        self._discontinuities = 0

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
                self._discontinuities += 1
            elif isinstance(ev, (ResetEvent, ClockReanchorEvent, BuildChangedEvent)):
                self._buf.clear()
                self._discontinuities += 1
            elif isinstance(ev, EndEvent):
                self._buf.clear()

    def on_finish(self, sink: DerivedSink) -> None:
        self._buf.clear()
        sink.emit_diagnostic(
            card_id="sync_u16.summary",
            title="Sync U16 Decoder Summary",
            severity="info",
            summary=(
                f"Decoded {self._frames_decoded} frames "
                f"({self._resync_drops} resync drops, {self._discontinuities} discontinuity resets)"
            ),
            metrics={
                "framesDecoded": self._frames_decoded,
                "resyncDrops": self._resync_drops,
                "discontinuities": self._discontinuities,
            },
            note="Read-only derived framing; host capture timestamps do not establish bus jitter.",
        )

    def _drain_frames(self, sink: DerivedSink) -> None:
        i = 0
        buf = self._buf
        n = len(buf)
        while i < n:
            if buf[i].byte != 0xAA:
                self._resync_drops += 1
                i += 1
                continue
            if i + 1 >= n:
                break
            if buf[i + 1].byte != 0x55:
                self._resync_drops += 1
                i += 1
                continue
            if i + 4 > n:
                break

            first = buf[i]
            last = buf[i + 3]
            val = struct.unpack("<H", bytes((buf[i + 2].byte, buf[i + 3].byte)))[0]
            ev_ref = EvidenceRef(
                channel=self._channel,
                byte_offset_start=first.byte_offset,
                byte_offset_end=last.byte_offset + 1,
                host_capture_ns=first.host_capture_ns,
                time_quality=first.time_quality,
            )
            sink.emit_waveform_point(
                track_id="sync_u16.value",
                track_name="Sync U16 Value",
                unit="raw",
                t_ns=first.host_capture_ns,
                value=float(val),
                clock_epoch=first.clock_epoch,
                time_quality=first.time_quality,
                evidence=ev_ref,
            )
            sink.emit_table_row(
                table_id="sync_u16.frames",
                table_name="Decoded Sync U16 Frames",
                columns=("byteOffset", "value"),
                t_ns=first.host_capture_ns,
                clock_epoch=first.clock_epoch,
                time_quality=first.time_quality,
                cells={"byteOffset": first.byte_offset, "value": val},
                evidence=ev_ref,
            )
            self._frames_decoded += 1
            i += 4

        if i > 0:
            del self._buf[:i]


def main() -> None:
    run_operator(PythonSyncU16Decoder())


if __name__ == "__main__":
    main()
