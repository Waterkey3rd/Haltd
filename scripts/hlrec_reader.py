#!/usr/bin/env python3
"""Zero-copy mmap reader for Haltd HLREC v2 (.hlrec) and HLIDX v2 (.hlidx) recordings.

Supports single-file ``*.hlrec`` archives and multi-segment recording directories
(``manifest.json`` + ``seg_*.hlrec`` / ``.hlidx``) using Python's standard library,
with optional NumPy zero-copy views over ``mmap`` for raw SoA sample frames and
``.hlidx`` binary index tables.
"""

from __future__ import annotations

import argparse
from array import array
import bisect
from dataclasses import dataclass, field
import json
import logging
import mmap
from pathlib import Path
import struct
import sys
from typing import Any, Iterator, NamedTuple

try:
    import numpy as _np
except ImportError:  # pragma: no cover - pure-stdlib fallback
    _np = None

LOGGER = logging.getLogger("hlrec_reader")

HLREC_MAGIC_V2, HLIDX_MAGIC_V2, HLIDX_FOOTER_MAGIC = b"HLREC\x002\n", b"HLIDX\x002\n", b"IDX2END\n"
HLIDX_HEADER_LEN, HLIDX_FOOTER_LEN, SAMPLE_HEADER_LEN = 32, 24, 12
TAG_SERIES, TAG_SAMPLES, TAG_EVENT, TAG_SESSION_META, TAG_CHECKPOINT = 1, 2, 3, 4, 5
CODEC_RAW_SOA, CODEC_DOD_GORILLA = 0, 1
FRAME_ENTRY_SIZE, L0_NODE_SIZE, SUMMARY_NODE_SIZE = 32, 16, 64
FLAG_HAS_NAN, FLAG_BITS_VALID, FLAG_CROSSES_HALT, FLAG_PARTIAL = 1, 2, 4, 8

_FRAME_HDR = struct.Struct("<BI")
_SAMPLE_HDR = struct.Struct("<IIBBBB")
_FRAME_ENTRY_STRUCT = struct.Struct("<QqQII")
_L0_NODE_STRUCT = struct.Struct("<qff")
_SUMMARY_NODE_STRUCT = struct.Struct("<qddddIIfIII")
_HLIDX_FOOTER_STRUCT = struct.Struct("<QQ8s")
_MASK64, _SIGN64 = (1 << 64) - 1, 1 << 63

FRAME_ENTRY_DTYPE = (
    _np.dtype([("first_index", "<u8"), ("t_first_ns", "<i8"), ("file_offset", "<u8"), ("sample_count", "<u4"), ("frame_bytes", "<u4")])
    if _np is not None
    else None
)
L0_NODE_DTYPE = _np.dtype([("t_first_ns", "<i8"), ("min", "<f4"), ("max", "<f4")]) if _np is not None else None
SUMMARY_NODE_DTYPE = (
    _np.dtype(
        [
            ("t_first_ns", "<i8"), ("min", "<f8"), ("max", "<f8"), ("mean", "<f8"), ("m2", "<f8"),
            ("bit_or", "<u4"), ("bit_and", "<u4"), ("max_abs_dv", "<f4"), ("max_dt_us", "<u4"),
            ("count", "<u4"), ("flags", "<u4"),
        ]
    )
    if _np is not None
    else None
)


class SeriesMeta(NamedTuple):
    id: int
    name: str
    group: str | None = None
    color: str | None = None


class EventRecord(NamedTuple):
    seq: int
    t_ns: int
    kind: str
    detail: Any


class FrameEntry(NamedTuple):
    first_index: int
    t_first_ns: int
    file_offset: int
    sample_count: int
    frame_bytes: int


class L0Node(NamedTuple):
    t_first_ns: int
    min: float
    max: float


class SummaryNode(NamedTuple):
    t_first_ns: int
    min: float
    max: float
    mean: float
    m2: float
    bit_or: int
    bit_and: int
    max_abs_dv: float
    max_dt_us: int
    count: int
    flags: int


@dataclass
class RecoveryInfo:
    recovered: bool = False
    dropped_tail_bytes: int = 0


@dataclass
class SegmentState:
    hlrec_path: Path
    hlidx_path: Path
    file_obj: Any
    mm: mmap.mmap | None
    view: memoryview
    hlidx: HlidxReader | None = None
    recovery: RecoveryInfo = field(default_factory=RecoveryInfo)


class _BitReader:
    """MSB-first bitstream reader matching ``crates/tsdb/src/codec.rs::BitReader``."""

    __slots__ = ("_data", "_len", "_pos", "_acc", "_bits")

    def __init__(self, data: memoryview | bytes) -> None:
        self._data, self._len, self._pos, self._acc, self._bits = data, len(data), 0, 0, 0

    def read_bits(self, count: int) -> int:
        if count == 0:
            return 0
        acc, bits, pos, data, length = self._acc, self._bits, self._pos, self._data, self._len
        while bits < count:
            if pos >= length:
                raise ValueError("truncated compressed sample bitstream")
            acc = (acc << 8) | data[pos]
            pos += 1
            bits += 8
        bits -= count
        val = (acc >> bits) & ((1 << count) - 1)
        self._acc = acc & ((1 << bits) - 1) if bits else 0
        self._bits, self._pos = bits, pos
        return val


def _to_i64(val: int) -> int:
    val &= _MASK64
    return val - (1 << 64) if (val & _SIGN64) else val


def _sign_extend(val: int, bits: int) -> int:
    sign = 1 << (bits - 1)
    return (val ^ sign) - sign


def _decode_dod_gorilla(body: memoryview | bytes, count: int, as_numpy: bool) -> tuple[Any, Any]:
    if count == 0:
        return (
            (_np.empty(0, dtype="<i8"), _np.empty(0, dtype="<f8"))
            if (as_numpy and _np is not None)
            else (array("q"), array("d"))
        )

    r = _BitReader(body)
    times = array("q")
    prev_t = _to_i64(r.read_bits(64))
    times.append(prev_t)
    if count >= 2:
        prev_dt = _to_i64(r.read_bits(64))
        prev_t = _to_i64(prev_t + prev_dt)
        times.append(prev_t)
        for _ in range(2, count):
            if r.read_bits(1) == 0:
                dod = 0
            elif r.read_bits(1) == 0:
                dod = _sign_extend(r.read_bits(7), 7)
            elif r.read_bits(1) == 0:
                dod = _sign_extend(r.read_bits(9), 9)
            elif r.read_bits(1) == 0:
                dod = _sign_extend(r.read_bits(12), 12)
            elif r.read_bits(1) == 0:
                dod = _sign_extend(r.read_bits(18), 18)
            else:
                dod = _to_i64(r.read_bits(64))
            prev_dt = _to_i64(prev_dt + dod)
            prev_t = _to_i64(prev_t + prev_dt)
            times.append(prev_t)

    val_bits = array("Q")
    prev_bits = r.read_bits(64)
    val_bits.append(prev_bits)
    prev_leading = prev_trailing = 0
    prev_valid = False
    for _ in range(1, count):
        if r.read_bits(1) != 0:
            if r.read_bits(1) == 0:
                if not prev_valid:
                    raise ValueError("corrupt Gorilla block: reused window before init")
                prev_bits ^= r.read_bits(64 - prev_leading - prev_trailing) << prev_trailing
            else:
                leading, length = r.read_bits(5), r.read_bits(6) + 1
                if leading + length > 64:
                    raise ValueError("corrupt Gorilla block: bit window exceeds 64 bits")
                trailing = 64 - leading - length
                prev_bits ^= r.read_bits(length) << trailing
                prev_leading, prev_trailing, prev_valid = leading, trailing, True
        val_bits.append(prev_bits)

    if as_numpy and _np is not None:
        return _np.frombuffer(times, dtype="<i8").copy(), _np.frombuffer(val_bits, dtype="<f8").copy()
    values = array("d")
    values.frombytes(val_bits.tobytes())
    return times, values


def decode_samples_v2(payload: memoryview | bytes, *, as_numpy: bool = True) -> tuple[int, Any, Any]:
    """Decode one ``TAG_SAMPLES`` v2 payload into ``(series_id, times_ns, values)``.

    ``CODEC_RAW_SOA`` frames return zero-copy views backed directly by ``payload``.
    """
    view = payload if isinstance(payload, memoryview) else memoryview(payload)
    if len(view) < SAMPLE_HEADER_LEN:
        raise ValueError("corrupt TAG_SAMPLES v2 frame: header shorter than 12 bytes")
    series_id, count, codec, _, _, _ = _SAMPLE_HDR.unpack_from(view, 0)
    body = view[SAMPLE_HEADER_LEN:]

    if codec == CODEC_RAW_SOA:
        if len(body) != count * 16:
            raise ValueError(f"corrupt raw TAG_SAMPLES v2 frame: expected {count * 16} B, got {len(body)}")
        mid = count * 8
        t_slice, v_slice = body[:mid], body[mid:]
        if as_numpy and _np is not None:
            return series_id, _np.frombuffer(t_slice, dtype="<i8", count=count), _np.frombuffer(v_slice, dtype="<f8", count=count)
        return series_id, t_slice.cast("q"), v_slice.cast("d")
    if codec == CODEC_DOD_GORILLA:
        ts, vs = _decode_dod_gorilla(body, count, as_numpy=as_numpy)
        return series_id, ts, vs
    raise ValueError(f"unsupported TAG_SAMPLES v2 codec {codec}")


class HlidxReader:
    """Zero-copy ``mmap`` reader for sealed ``HLIDX\\x002\\n`` companion index files."""

    def __init__(self, path: Path | str) -> None:
        self.path = Path(path)
        self._file = self.path.open("rb")
        try:
            size = self.path.stat().st_size
            if size < HLIDX_HEADER_LEN + HLIDX_FOOTER_LEN:
                raise ValueError(f"hlidx file too short: {self.path}")
            self._mm = mmap.mmap(self._file.fileno(), 0, access=mmap.ACCESS_READ)
            self._view = memoryview(self._mm)
            if bytes(self._view[:8]) != HLIDX_MAGIC_V2:
                raise ValueError(f"not a sealed HLIDX v2 file: {self.path}")
            dir_off, dir_len, footer_magic = _HLIDX_FOOTER_STRUCT.unpack_from(self._view, size - HLIDX_FOOTER_LEN)
            if footer_magic != HLIDX_FOOTER_MAGIC or dir_off + dir_len != size - HLIDX_FOOTER_LEN:
                raise ValueError(f"corrupt or unsealed HLIDX footer: {self.path}")
            self.directory: dict[str, Any] = json.loads(bytes(self._view[dir_off : dir_off + dir_len]).decode("utf-8"))
            self._series_by_id: dict[int, dict[str, Any]] = {
                int(s["meta"]["id"]): s for s in self.directory.get("series", [])
            }
        except Exception:
            self.close()
            raise

    def close(self) -> None:
        if hasattr(self, "_view"):
            self._view.release()
        if hasattr(self, "_mm"):
            self._mm.close()
        if hasattr(self, "_file") and not self._file.closed:
            self._file.close()

    def __enter__(self) -> HlidxReader:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    @property
    def hlrec_bytes(self) -> int:
        return int(self.directory.get("hlrecBytes", 0))

    def _read_table(
        self, offset: int, count: int, item_size: int, dtype: Any, fmt: struct.Struct, cls: type[Any],
        *, as_numpy: bool, copy: bool,
    ) -> Any:
        if count == 0:
            return _np.empty(0, dtype=dtype) if (as_numpy and _np is not None) else []
        buf = self._view[offset : offset + count * item_size]
        if as_numpy and _np is not None:
            arr = _np.frombuffer(buf, dtype=dtype, count=count)
            return arr.copy() if copy else arr
        return [cls(*row) for row in fmt.iter_unpack(buf)]

    def frames(self, series_id: int, *, as_numpy: bool = True, copy: bool = False) -> Any:
        e = self._series_by_id.get(series_id)
        off, cnt = (int(e["framesOffset"]), int(e["framesCount"])) if e else (0, 0)
        return self._read_table(off, cnt, FRAME_ENTRY_SIZE, FRAME_ENTRY_DTYPE, _FRAME_ENTRY_STRUCT, FrameEntry, as_numpy=as_numpy, copy=copy)

    def l0_nodes(self, series_id: int, *, as_numpy: bool = True, copy: bool = False) -> Any:
        e = self._series_by_id.get(series_id)
        off, cnt = (int(e["l0Offset"]), int(e["l0Count"])) if e else (0, 0)
        return self._read_table(off, cnt, L0_NODE_SIZE, L0_NODE_DTYPE, _L0_NODE_STRUCT, L0Node, as_numpy=as_numpy, copy=copy)

    def summary_nodes(self, series_id: int, level: int = 0, *, as_numpy: bool = True, copy: bool = False) -> Any:
        e = self._series_by_id.get(series_id)
        levels = e.get("levels", []) if e else []
        off, cnt = (int(levels[level]["offset"]), int(levels[level]["count"])) if 0 <= level < len(levels) else (0, 0)
        return self._read_table(off, cnt, SUMMARY_NODE_SIZE, SUMMARY_NODE_DTYPE, _SUMMARY_NODE_STRUCT, SummaryNode, as_numpy=as_numpy, copy=copy)


class HlrecReader:
    """High-speed reader for single ``.hlrec`` v2 files or multi-segment directories."""

    def __init__(self, path: Path | str, *, use_index: bool = True) -> None:
        self.path = Path(path)
        self.manifest: dict[str, Any] | None = None
        self.session_meta: dict[str, Any] | None = None
        self.series: list[SeriesMeta] = []
        self.events: list[EventRecord] = []
        self.recovery = RecoveryInfo()
        self._segments: list[SegmentState] = []
        self._series_by_id: dict[int, SeriesMeta] = {}
        self._series_by_name: dict[str, SeriesMeta] = {}
        try:
            for seg_path in self._discover_segments():
                self._segments.append(self._open_segment(seg_path, use_index=use_index))
            self._load_metadata()
        except Exception:
            self.close()
            raise

    def _discover_segments(self) -> list[Path]:
        if self.path.is_dir():
            manifest_path = self.path / "manifest.json"
            if manifest_path.is_file():
                self.manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                segs = sorted(self.manifest.get("segments", []), key=lambda s: int(s.get("seq", 0)))
                existing = [self.path / str(s["file"]) for s in segs if (self.path / str(s["file"])).is_file()]
                if existing:
                    return existing
            found = sorted(self.path.glob("*.hlrec"))
            if not found:
                raise FileNotFoundError(f"no .hlrec segments found in {self.path}")
            return found
        if not self.path.is_file():
            raise FileNotFoundError(f"recording not found: {self.path}")
        return [self.path]

    def _open_segment(self, hlrec_path: Path, *, use_index: bool) -> SegmentState:
        file_obj = hlrec_path.open("rb")
        size = hlrec_path.stat().st_size
        if size < len(HLREC_MAGIC_V2):
            file_obj.close()
            raise ValueError(f"not a valid HLREC v2 file (too short): {hlrec_path}")
        mm = mmap.mmap(file_obj.fileno(), 0, access=mmap.ACCESS_READ)
        view = memoryview(mm)
        if bytes(view[:8]) != HLREC_MAGIC_V2:
            view.release()
            mm.close()
            file_obj.close()
            raise ValueError(f"unsupported recording magic in {hlrec_path} (only HLREC v2 is supported)")
        hlidx_path = hlrec_path.with_suffix(".hlidx")
        hlidx: HlidxReader | None = None
        if use_index and hlidx_path.is_file():
            try:
                cand = HlidxReader(hlidx_path)
                if cand.hlrec_bytes == size:
                    hlidx = cand
                else:
                    cand.close()
            except (OSError, ValueError) as exc:
                LOGGER.debug("ignoring unusable hlidx %s: %s", hlidx_path, exc)
        return SegmentState(hlrec_path, hlidx_path, file_obj, mm, view, hlidx)

    def _register_series(self, raw: dict[str, Any]) -> None:
        meta = SeriesMeta(int(raw["id"]), str(raw["name"]), raw.get("group"), raw.get("color"))
        if meta.id not in self._series_by_id:
            self.series.append(meta)
            self._series_by_id[meta.id] = meta
            self._series_by_name[meta.name] = meta

    def _append_event(self, ev: dict[str, Any]) -> None:
        self.events.append(EventRecord(int(ev["seq"]), int(ev["t"]), str(ev["kind"]), ev.get("detail")))

    def _load_metadata(self) -> None:
        for seg in self._segments:
            if seg.hlidx is not None:
                d = seg.hlidx.directory
                if self.session_meta is None and d.get("sessionMeta"):
                    self.session_meta = d["sessionMeta"]
                for s_entry in d.get("series", []):
                    self._register_series(s_entry["meta"])
                for ev in d.get("events", []):
                    self._append_event(ev)
            else:
                for tag, payload in self._scan_segment_frames(seg):
                    if tag == TAG_SESSION_META and self.session_meta is None:
                        self.session_meta = json.loads(bytes(payload).decode("utf-8"))
                    elif tag == TAG_SERIES:
                        self._register_series(json.loads(bytes(payload).decode("utf-8")))
                    elif tag == TAG_EVENT:
                        self._append_event(json.loads(bytes(payload).decode("utf-8")))
        self.events.sort(key=lambda e: (e.t_ns, e.seq))

    def _scan_segment_frames(self, seg: SegmentState) -> Iterator[tuple[int, memoryview]]:
        view, pos, total = seg.view, len(HLREC_MAGIC_V2), len(seg.view)
        while pos < total:
            if pos + 5 > total:
                self._mark_truncated(seg, total - pos)
                break
            tag, payload_len = _FRAME_HDR.unpack_from(view, pos)
            end = pos + 5 + payload_len
            if end > total:
                self._mark_truncated(seg, total - pos)
                break
            yield tag, view[pos + 5 : end]
            pos = end

    def _mark_truncated(self, seg: SegmentState, dropped: int) -> None:
        if not seg.recovery.recovered:
            seg.recovery.recovered, seg.recovery.dropped_tail_bytes = True, dropped
            self.recovery.recovered = True
            self.recovery.dropped_tail_bytes += dropped

    def close(self) -> None:
        for seg in self._segments:
            if seg.hlidx is not None:
                seg.hlidx.close()
            seg.view.release()
            if seg.mm is not None:
                seg.mm.close()
            if not seg.file_obj.closed:
                seg.file_obj.close()
        self._segments.clear()

    def __enter__(self) -> HlrecReader:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def resolve_series_id(self, name_or_id: str | int) -> int:
        if isinstance(name_or_id, int):
            if name_or_id in self._series_by_id:
                return name_or_id
            raise KeyError(f"unknown series id: {name_or_id}")
        if name_or_id in self._series_by_name:
            return self._series_by_name[name_or_id].id
        if name_or_id.isdigit() and int(name_or_id) in self._series_by_id:
            return int(name_or_id)
        raise KeyError(f"unknown series: {name_or_id!r}")

    def _iter_indexed_frames(
        self, seg: SegmentState, series_id: int, t0_ns: int | None, t1_ns: int | None
    ) -> Iterator[memoryview]:
        assert seg.hlidx is not None
        frames = seg.hlidx.frames(series_id, as_numpy=False)
        if not frames:
            return
        t_firsts = [f.t_first_ns for f in frames]
        start = max(0, bisect.bisect_right(t_firsts, t0_ns) - 1) if t0_ns is not None else 0
        end = bisect.bisect_right(t_firsts, t1_ns) if t1_ns is not None else len(frames)
        view = seg.view
        for entry in frames[start:end]:
            off = entry.file_offset
            tag, payload_len = _FRAME_HDR.unpack_from(view, off)
            if tag != TAG_SAMPLES:
                raise ValueError(f"hlidx offset {off} points to tag {tag}, expected TAG_SAMPLES")
            yield view[off + 5 : off + 5 + payload_len]

    def iter_sample_blocks(
        self, name_or_id: str | int | None = None, *, t0_ns: int | None = None, t1_ns: int | None = None, as_numpy: bool = True
    ) -> Iterator[tuple[int, Any, Any]]:
        """Yield ``(series_id, times_ns, values)`` blocks (zero-copy for raw SoA frames)."""
        target_id = None if name_or_id is None else self.resolve_series_id(name_or_id)
        for seg in self._segments:
            if target_id is not None and seg.hlidx is not None:
                for payload in self._iter_indexed_frames(seg, target_id, t0_ns, t1_ns):
                    yield decode_samples_v2(payload, as_numpy=as_numpy)
            else:
                for tag, payload in self._scan_segment_frames(seg):
                    if tag != TAG_SAMPLES:
                        continue
                    sid = _SAMPLE_HDR.unpack_from(payload, 0)[0]
                    if target_id is None or sid == target_id:
                        yield decode_samples_v2(payload, as_numpy=as_numpy)

    def read_series(
        self, name_or_id: str | int, *, t0_ns: int | None = None, t1_ns: int | None = None, as_numpy: bool = True
    ) -> tuple[Any, Any]:
        """Read one channel across all segments, optionally sliced to ``[t0_ns, t1_ns]``."""
        t_chunks: list[Any] = []
        v_chunks: list[Any] = []
        for _, ts, vs in self.iter_sample_blocks(name_or_id, t0_ns=t0_ns, t1_ns=t1_ns, as_numpy=as_numpy):
            if len(ts) == 0:
                continue
            if as_numpy and _np is not None:
                lo = int(_np.searchsorted(ts, t0_ns, side="left")) if t0_ns is not None else 0
                hi = int(_np.searchsorted(ts, t1_ns, side="right")) if t1_ns is not None else len(ts)
            else:
                lo = bisect.bisect_left(ts, t0_ns) if t0_ns is not None else 0
                hi = bisect.bisect_right(ts, t1_ns) if t1_ns is not None else len(ts)
            if lo < hi:
                t_chunks.append(ts[lo:hi])
                v_chunks.append(vs[lo:hi])

        if as_numpy and _np is not None:
            if not t_chunks:
                return _np.empty(0, dtype="<i8"), _np.empty(0, dtype="<f8")
            if len(t_chunks) == 1:
                t0_a, v0_a = t_chunks[0], v_chunks[0]
                return (t0_a.copy() if t0_a.base is not None else t0_a), (v0_a.copy() if v0_a.base is not None else v0_a)
            return _np.concatenate(t_chunks), _np.concatenate(v_chunks)
        t_out, v_out = array("q"), array("d")
        for tc, vc in zip(t_chunks, v_chunks):
            t_out.extend(tc)
            v_out.extend(vc)
        return t_out, v_out

    def _concat_index_chunks(self, chunks: list[Any], dtype: Any, *, as_numpy: bool) -> Any:
        non_empty = [c for c in chunks if len(c) > 0]
        if as_numpy and _np is not None:
            if not non_empty:
                return _np.empty(0, dtype=dtype)
            return non_empty[0] if len(non_empty) == 1 else _np.concatenate(non_empty)
        return [item for chunk in non_empty for item in chunk]

    def summary_nodes(self, name_or_id: str | int, *, level: int = 0, as_numpy: bool = True, copy: bool = True) -> Any:
        """Return 64-byte ``SummaryNode`` blocks across indexed segments."""
        sid = self.resolve_series_id(name_or_id)
        chunks = [seg.hlidx.summary_nodes(sid, level=level, as_numpy=as_numpy, copy=copy) for seg in self._segments if seg.hlidx is not None]
        return self._concat_index_chunks(chunks, SUMMARY_NODE_DTYPE, as_numpy=as_numpy)

    def l0_nodes(self, name_or_id: str | int, *, as_numpy: bool = True, copy: bool = True) -> Any:
        """Return 16-byte ``L0Node`` envelopes across indexed segments."""
        sid = self.resolve_series_id(name_or_id)
        chunks = [seg.hlidx.l0_nodes(sid, as_numpy=as_numpy, copy=copy) for seg in self._segments if seg.hlidx is not None]
        return self._concat_index_chunks(chunks, L0_NODE_DTYPE, as_numpy=as_numpy)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Read Haltd HLREC v2 / HLIDX v2 recordings.")
    sub = parser.add_subparsers(dest="cmd", required=True)
    p_info = sub.add_parser("info", help="Print recording metadata and series list as JSON.")
    p_info.add_argument("path", type=Path)
    p_info.add_argument("--no-index", action="store_true")

    p_sum = sub.add_parser("summary", help="Print 64-byte SummaryNode entries from .hlidx.")
    p_sum.add_argument("path", type=Path)
    p_sum.add_argument("--series", required=True)
    p_sum.add_argument("--level", type=int, default=0)
    p_sum.add_argument("--limit", type=int, default=20)

    p_dump = sub.add_parser("dump", help="Dump decoded samples as CSV (t_ns,value).")
    p_dump.add_argument("path", type=Path)
    p_dump.add_argument("--series", required=True)
    p_dump.add_argument("--t0-ns", type=int, default=None)
    p_dump.add_argument("--t1-ns", type=int, default=None)
    p_dump.add_argument("--limit", type=int, default=50)
    p_dump.add_argument("--no-index", action="store_true")

    args = parser.parse_args(argv)
    with HlrecReader(args.path, use_index=not getattr(args, "no_index", False)) as rec:
        if args.cmd == "info":
            print(json.dumps({
                "path": str(rec.path),
                "segments": len(rec._segments),
                "indexedSegments": sum(1 for s in rec._segments if s.hlidx is not None),
                "sessionMeta": rec.session_meta,
                "series": [s._asdict() for s in rec.series],
                "events": len(rec.events),
                "recovered": rec.recovery.recovered,
                "droppedTailBytes": rec.recovery.dropped_tail_bytes,
            }, indent=2, ensure_ascii=False))
        elif args.cmd == "summary":
            for idx, n in enumerate(rec.summary_nodes(args.series, level=args.level, as_numpy=False)[: args.limit]):
                print(f"[{idx}] t0={n.t_first_ns} n={n.count} min={n.min:.6g} max={n.max:.6g} mean={n.mean:.6g} max_dv={n.max_abs_dv:.6g} max_dt_us={n.max_dt_us} flags=0x{n.flags:x}")
        else:
            ts, vs = rec.read_series(args.series, t0_ns=args.t0_ns, t1_ns=args.t1_ns, as_numpy=False)
            n = min(len(ts), args.limit) if args.limit > 0 else len(ts)
            print("t_ns,value")
            for i in range(n):
                print(f"{ts[i]},{vs[i]:.17g}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
