"""Zero-copy stdlib `memoryview` codecs for Haltd 8-byte-aligned binary WS frames.

Mirrors `crates/protocol/src/frames.rs` byte-for-byte with zero third-party dependencies.
NumPy users may wrap the returned `memoryview` slices via `np.asarray(block.values)`.
"""

from __future__ import annotations

from dataclasses import dataclass
import struct
from typing import Sequence

KIND_SAMPLES = 1
KIND_RTT = 2
KIND_EVENT = 3
KIND_BYTES = 8
WIRE_VERSION = 2

SAMPLE_FLAG_ABSOLUTE_TIME = 1 << 0
SAMPLE_FLAG_DERIVED = 1 << 1

BYTES_FLAG_ABSOLUTE_TIME = 1 << 0
BYTES_FLAG_READ_BOUNDARY = 1 << 1
BYTES_FLAG_RESET = 1 << 2

_SAMPLES_FRAME_HDR = struct.Struct("<BBHI")
_SAMPLES_BLOCK_HDR = struct.Struct("<IIqII")
_BYTES_FRAME_HDR = struct.Struct("<BBHIQqII")


@dataclass(frozen=True)
class SampleBlockView:
    series_id: int
    dropped: int
    flags: int
    t_ns: memoryview
    values: memoryview


@dataclass(frozen=True)
class DecodedSamplesFrame:
    seq: int
    blocks: list[SampleBlockView]


@dataclass(frozen=True)
class BytesFrameView:
    flags: int
    channel: int
    byte_offset: int
    t_ns: int
    clock_epoch: int
    payload: memoryview


def encode_samples_frame(
    seq: int,
    blocks: Sequence[tuple[int, Sequence[int], Sequence[float], int, int]],
    origin_ns: int = 0,
) -> bytes:
    """Encode `(series_id, t_ns, values, dropped, flags)` blocks into an 8B-aligned frame."""
    valid = [b for b in blocks if len(b[1]) > 0 and len(b[1]) == len(b[2])]
    parts: list[bytes] = [_SAMPLES_FRAME_HDR.pack(KIND_SAMPLES, WIRE_VERSION, len(valid), seq)]
    for series_id, ts, vs, dropped, flags in valid:
        n = len(ts)
        rel_ts = [int(t) - origin_ns for t in ts]
        parts.append(_SAMPLES_BLOCK_HDR.pack(series_id, n, rel_ts[0], dropped, flags))
        parts.append(struct.pack(f"<{n}q", *rel_ts))
        parts.append(struct.pack(f"<{n}d", *(float(v) for v in vs)))
    return b"".join(parts)


def decode_samples_frame(buf: bytes | bytearray | memoryview) -> DecodedSamplesFrame:
    """Decode an 8-byte-aligned `KIND_SAMPLES` frame with zero-copy `memoryview` slices."""
    mv = memoryview(buf)
    if len(mv) < _SAMPLES_FRAME_HDR.size:
        raise ValueError("KIND_SAMPLES frame shorter than 8-byte header")
    kind, ver, block_count, seq = _SAMPLES_FRAME_HDR.unpack_from(mv, 0)
    if kind != KIND_SAMPLES or ver < WIRE_VERSION:
        raise ValueError(f"unsupported KIND_SAMPLES header: kind={kind}, ver={ver}")
    offset = _SAMPLES_FRAME_HDR.size
    blocks: list[SampleBlockView] = []
    for _ in range(block_count):
        if offset + _SAMPLES_BLOCK_HDR.size > len(mv):
            raise ValueError("truncated KIND_SAMPLES block header")
        series_id, count, _first_t, dropped, flags = _SAMPLES_BLOCK_HDR.unpack_from(mv, offset)
        offset += _SAMPLES_BLOCK_HDR.size
        t_end = offset + count * 8
        v_end = t_end + count * 8
        if v_end > len(mv):
            raise ValueError("truncated KIND_SAMPLES block payload")
        t_view = mv[offset:t_end].cast("q")
        v_view = mv[t_end:v_end].cast("d")
        blocks.append(
            SampleBlockView(
                series_id=series_id,
                dropped=dropped,
                flags=flags,
                t_ns=t_view,
                values=v_view,
            )
        )
        offset = v_end
    return DecodedSamplesFrame(seq=seq, blocks=blocks)


def encode_bytes_frame(
    *,
    channel: int,
    byte_offset: int,
    t_ns: int,
    payload: bytes | bytearray | memoryview,
    clock_epoch: int = 0,
    flags: int = BYTES_FLAG_READ_BOUNDARY,
) -> bytes:
    """Encode an 8-byte-aligned `KIND_BYTES` frame."""
    raw = memoryview(payload).tobytes()
    hdr = _BYTES_FRAME_HDR.pack(
        KIND_BYTES,
        WIRE_VERSION,
        flags,
        channel,
        byte_offset,
        t_ns,
        clock_epoch,
        len(raw),
    )
    return hdr + raw


def decode_bytes_frame(buf: bytes | bytearray | memoryview) -> BytesFrameView:
    """Zero-copy decode of a `KIND_BYTES` binary frame."""
    mv = memoryview(buf)
    if len(mv) < _BYTES_FRAME_HDR.size:
        raise ValueError("KIND_BYTES frame shorter than 32-byte header")
    kind, ver, flags, channel, byte_offset, t_ns, clock_epoch, length = _BYTES_FRAME_HDR.unpack_from(
        mv, 0
    )
    if kind != KIND_BYTES or ver < WIRE_VERSION:
        raise ValueError(f"unsupported KIND_BYTES header: kind={kind}, ver={ver}")
    end = _BYTES_FRAME_HDR.size + length
    if end > len(mv):
        raise ValueError("truncated KIND_BYTES payload")
    return BytesFrameView(
        flags=flags,
        channel=channel,
        byte_offset=byte_offset,
        t_ns=t_ns,
        clock_epoch=clock_epoch,
        payload=mv[_BYTES_FRAME_HDR.size : end],
    )
