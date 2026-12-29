"""Typed NDJSON pipe protocol and base class for Haltd read-only offline operators."""

from __future__ import annotations

from abc import ABC, abstractmethod
import base64
from dataclasses import dataclass, field
import json
import sys
from typing import Any, Callable, Mapping, Sequence, TextIO, Union

TIME_QUALITY_UNKNOWN: dict[str, Any] = {"kind": "unknown"}
TIME_QUALITY_HOST_ONLY: dict[str, Any] = {"kind": "hostCaptureOnly"}


@dataclass(frozen=True)
class InitContext:
    schema_version: int
    run_id: str
    operator_id: str
    config: Mapping[str, Any]
    read_only: bool
    elf_path: str | None = None
    firmware_digest: str | None = None
    workspace: str | None = None


@dataclass(frozen=True)
class BytesEvent:
    channel: int
    byte_offset: int
    host_capture_ns: int
    raw_tick: int | None
    clock_epoch: int
    time_quality: dict[str, Any]
    read_boundary: bool
    data: bytes


@dataclass(frozen=True)
class SampleEvent:
    source_id: int
    source_name: str
    unit: str | None
    source_seq: int
    host_capture_ns: int
    raw_tick: int | None
    clock_epoch: int
    time_quality: dict[str, Any]
    value: float | None
    invalid: bool


@dataclass(frozen=True)
class GapEvent:
    channel: int | None
    source_id: int | None
    host_time_ns: int
    missed: int | None
    reason: str


@dataclass(frozen=True)
class ResetEvent:
    host_time_ns: int


@dataclass(frozen=True)
class ClockReanchorEvent:
    host_time_ns: int
    previous_epoch: int
    new_epoch: int


@dataclass(frozen=True)
class BuildChangedEvent:
    host_time_ns: int
    firmware_digest: str | None


@dataclass(frozen=True)
class EndEvent:
    host_time_ns: int | None


InputEvent = Union[
    BytesEvent,
    SampleEvent,
    GapEvent,
    ResetEvent,
    ClockReanchorEvent,
    BuildChangedEvent,
    EndEvent,
]


@dataclass(frozen=True)
class EvidenceRef:
    run_id: str | None = None
    channel: int | None = None
    source_id: int | None = None
    byte_offset_start: int | None = None
    byte_offset_end: int | None = None
    source_seq: int | None = None
    host_capture_ns: int | None = None
    time_quality: dict[str, Any] = field(default_factory=lambda: dict(TIME_QUALITY_UNKNOWN))

    def to_wire(self) -> dict[str, Any]:
        return {
            "runId": self.run_id,
            "channel": self.channel,
            "sourceId": self.source_id,
            "byteOffsetStart": self.byte_offset_start,
            "byteOffsetEnd": self.byte_offset_end,
            "sourceSeq": self.source_seq,
            "hostCaptureNs": self.host_capture_ns,
            "timeQuality": dict(self.time_quality),
        }


class DerivedSink:
    """Read-only output sink emitting generic waveforms, tables, spans, and diagnostics."""

    def __init__(self, emit_fn: Callable[[dict[str, Any]], None]) -> None:
        self._emit = emit_fn

    def emit_waveform_point(
        self,
        *,
        track_id: str,
        track_name: str,
        t_ns: int,
        value: float | None,
        time_quality: Mapping[str, Any],
        unit: str | None = None,
        clock_epoch: int = 0,
        invalid: bool = False,
        tentative: bool = False,
        evidence: EvidenceRef | None = None,
    ) -> None:
        self._emit(
            {
                "type": "waveformPoint",
                "trackId": track_id,
                "trackName": track_name,
                "unit": unit,
                "point": {
                    "tNs": int(t_ns),
                    "value": value,
                    "invalid": bool(invalid),
                    "tentative": bool(tentative),
                    "clockEpoch": int(clock_epoch),
                    "timeQuality": dict(time_quality),
                    "evidence": (evidence or EvidenceRef()).to_wire(),
                },
            }
        )

    def emit_table_row(
        self,
        *,
        table_id: str,
        table_name: str,
        columns: Sequence[str],
        t_ns: int,
        cells: Mapping[str, Any],
        time_quality: Mapping[str, Any],
        clock_epoch: int = 0,
        evidence: EvidenceRef | None = None,
    ) -> None:
        self._emit(
            {
                "type": "tableRow",
                "tableId": table_id,
                "tableName": table_name,
                "columns": list(columns),
                "row": {
                    "tNs": int(t_ns),
                    "clockEpoch": int(clock_epoch),
                    "timeQuality": dict(time_quality),
                    "cells": dict(cells),
                    "evidence": (evidence or EvidenceRef()).to_wire(),
                },
            }
        )

    def emit_span(
        self,
        *,
        span_id: str,
        track: str,
        start_ns: int,
        end_ns: int,
        label: str,
        severity: str,
        time_quality: Mapping[str, Any],
        detail: str,
        evidence: Sequence[EvidenceRef] = (),
    ) -> None:
        self._emit(
            {
                "type": "span",
                "span": {
                    "id": span_id,
                    "track": track,
                    "startNs": int(start_ns),
                    "endNs": int(end_ns),
                    "label": label,
                    "severity": severity,
                    "timeQuality": dict(time_quality),
                    "detail": detail,
                    "evidence": [ev.to_wire() for ev in evidence],
                },
            }
        )

    def emit_diagnostic(
        self,
        *,
        card_id: str,
        title: str,
        severity: str,
        summary: str,
        t_ns: int | None = None,
        metrics: Mapping[str, Any] | None = None,
        evidence: Sequence[EvidenceRef] = (),
        note: str = "",
    ) -> None:
        self._emit(
            {
                "type": "diagnostic",
                "card": {
                    "id": card_id,
                    "title": title,
                    "severity": severity,
                    "tNs": t_ns,
                    "summary": summary,
                    "metrics": dict(metrics or {}),
                    "evidence": [ev.to_wire() for ev in evidence],
                    "note": note,
                },
            }
        )

    def emit_warning(self, message: str) -> None:
        self._emit({"type": "warning", "message": str(message)})


class ReadOnlyOperator(ABC):
    """Base class for user-supplied offline read-only operators."""

    def on_init(self, ctx: InitContext) -> None:
        """Optional hook called once when the host initializes the operator."""

    @abstractmethod
    def process_batch(self, events: Sequence[InputEvent], sink: DerivedSink) -> None:
        """Consume one batch of input events and emit derived records to `sink`."""

    def on_finish(self, sink: DerivedSink) -> None:
        """Optional hook called after all batches have been delivered."""


def parse_input_event(raw: Mapping[str, Any]) -> InputEvent:
    kind = raw.get("kind")
    if kind == "bytes":
        return BytesEvent(
            channel=int(raw["channel"]),
            byte_offset=int(raw["byteOffset"]),
            host_capture_ns=int(raw["hostCaptureNs"]),
            raw_tick=raw.get("rawTick"),
            clock_epoch=int(raw.get("clockEpoch", 0)),
            time_quality=dict(raw.get("timeQuality", TIME_QUALITY_UNKNOWN)),
            read_boundary=bool(raw.get("readBoundary", False)),
            data=base64.b64decode(raw["dataBase64"]),
        )
    if kind == "sample":
        return SampleEvent(
            source_id=int(raw["sourceId"]),
            source_name=str(raw["sourceName"]),
            unit=raw.get("unit"),
            source_seq=int(raw["sourceSeq"]),
            host_capture_ns=int(raw["hostCaptureNs"]),
            raw_tick=raw.get("rawTick"),
            clock_epoch=int(raw.get("clockEpoch", 0)),
            time_quality=dict(raw.get("timeQuality", TIME_QUALITY_UNKNOWN)),
            value=raw.get("value"),
            invalid=bool(raw.get("invalid", False)),
        )
    if kind == "gap":
        return GapEvent(
            channel=raw.get("channel"),
            source_id=raw.get("sourceId"),
            host_time_ns=int(raw["hostTimeNs"]),
            missed=raw.get("missed"),
            reason=str(raw.get("reason", "")),
        )
    if kind == "reset":
        return ResetEvent(host_time_ns=int(raw["hostTimeNs"]))
    if kind == "clockReanchor":
        return ClockReanchorEvent(
            host_time_ns=int(raw["hostTimeNs"]),
            previous_epoch=int(raw["previousEpoch"]),
            new_epoch=int(raw["newEpoch"]),
        )
    if kind == "buildChanged":
        return BuildChangedEvent(
            host_time_ns=int(raw["hostTimeNs"]),
            firmware_digest=raw.get("firmwareDigest"),
        )
    if kind == "end":
        return EndEvent(host_time_ns=raw.get("hostTimeNs"))
    raise ValueError(f"unsupported operator input event kind: {kind!r}")


def run_operator(
    operator: ReadOnlyOperator,
    stdin: TextIO | None = None,
    stdout: TextIO | None = None,
) -> None:
    """Run a `ReadOnlyOperator` over NDJSON stdin/stdout pipes."""
    in_stream = stdin if stdin is not None else sys.stdin
    out_stream = stdout if stdout is not None else sys.stdout

    def emit(msg: dict[str, Any]) -> None:
        out_stream.write(json.dumps(msg, separators=(",", ":"), sort_keys=True) + "\n")
        out_stream.flush()

    sink = DerivedSink(emit)
    streaming = False
    for line in in_stream:
        stripped = line.strip()
        if not stripped:
            continue
        msg = json.loads(stripped)
        msg_type = msg.get("type")
        if msg_type == "init":
            if not msg.get("readOnly", False):
                raise RuntimeError("M3 Python SDK only allows readOnly=true sessions")
            streaming = bool(msg.get("streaming", False))
            raw_ctx = msg.get("context") or {}
            cfg = dict(msg.get("config", {}))
            ctx = InitContext(
                schema_version=int(msg["schemaVersion"]),
                run_id=str(msg["runId"]),
                operator_id=str(msg["operatorId"]),
                config=cfg,
                read_only=True,
                elf_path=raw_ctx.get("elfPath") or cfg.get("elfPath"),
                firmware_digest=raw_ctx.get("firmwareDigest"),
                workspace=raw_ctx.get("workspace"),
            )
            operator.on_init(ctx)
        elif msg_type == "batch":
            events = [parse_input_event(ev) for ev in msg.get("events", [])]
            operator.process_batch(events, sink)
            if streaming:
                emit({"type": "batchDone"})
        elif msg_type == "finish":
            operator.on_finish(sink)
            emit({"type": "done"})
            return
        else:
            raise ValueError(f"unknown host message type: {msg_type!r}")


def run_operator_in_memory(
    operator: ReadOnlyOperator,
    batches: Sequence[Sequence[InputEvent]],
    *,
    run_id: str = "in-memory-run",
    operator_id: str = "in-memory-op",
    config: Mapping[str, Any] | None = None,
) -> list[dict[str, Any]]:
    """Run an operator purely in memory for fast stdlib unit tests."""
    emitted: list[dict[str, Any]] = []
    sink = DerivedSink(emitted.append)
    operator.on_init(
        InitContext(
            schema_version=1,
            run_id=run_id,
            operator_id=operator_id,
            config=dict(config or {}),
            read_only=True,
        )
    )
    for batch in batches:
        operator.process_batch(batch, sink)
    operator.on_finish(sink)
    return emitted
