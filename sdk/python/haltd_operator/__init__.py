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
from .wire import (
    BYTES_FLAG_ABSOLUTE_TIME,
    BYTES_FLAG_READ_BOUNDARY,
    BYTES_FLAG_RESET,
    BytesFrameView,
    DecodedSamplesFrame,
    KIND_BYTES,
    KIND_SAMPLES,
    SAMPLE_FLAG_ABSOLUTE_TIME,
    SAMPLE_FLAG_DERIVED,
    SampleBlockView,
    WIRE_VERSION,
    decode_bytes_frame,
    decode_samples_frame,
    encode_bytes_frame,
    encode_samples_frame,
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
