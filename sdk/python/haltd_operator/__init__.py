"""Haltd M3 offline read-only Operator Python SDK (pure Python standard library).

Operators consume typed chunk-size-agnostic input events (`BytesEvent`, `SampleEvent`,
`GapEvent`, `ResetEvent`, `ClockReanchorEvent`, `BuildChangedEvent`, `EndEvent`) over
stdin NDJSON pipes and emit generic read-only derived outputs (`waveform`, `table`,
`span`, `diagnostic`) over stdout. Operators never touch hardware, probes, or raw run files.
"""

from .protocol import (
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
    SampleEvent,
    TIME_QUALITY_HOST_ONLY,
    TIME_QUALITY_UNKNOWN,
    run_operator,
    run_operator_in_memory,
)

__all__ = [
    "BuildChangedEvent",
    "BytesEvent",
    "ClockReanchorEvent",
    "DerivedSink",
    "EndEvent",
    "EvidenceRef",
    "GapEvent",
    "InitContext",
    "InputEvent",
    "ReadOnlyOperator",
    "ResetEvent",
    "SampleEvent",
    "TIME_QUALITY_HOST_ONLY",
    "TIME_QUALITY_UNKNOWN",
    "run_operator",
    "run_operator_in_memory",
]
