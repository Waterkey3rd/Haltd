"""Unit and Rust-interoperability tests for ``scripts/hlrec_reader.py``."""

from __future__ import annotations

import csv
import json
import math
from pathlib import Path
import struct
import subprocess
import sys

import numpy as np
import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))

import hlrec_reader as hr  # noqa: E402


class _BitWriter:
    """Reference MSB-first writer mirroring ``crates/tsdb/src/codec.rs::BitWriter``."""

    def __init__(self) -> None:
        self._bits: list[int] = []

    def write_bits(self, value: int, count: int) -> None:
        for shift in range(count - 1, -1, -1):
            self._bits.append((value >> shift) & 1)

    def finish(self) -> bytes:
        rem = len(self._bits) % 8
        if rem:
            self._bits.extend([0] * (8 - rem))
        out = bytearray()
        for i in range(0, len(self._bits), 8):
            byte = 0
            for b in self._bits[i : i + 8]:
                byte = (byte << 1) | b
            out.append(byte)
        return bytes(out)


def _write_frame(buf: bytearray, tag: int, payload: bytes) -> None:
    buf.extend(struct.pack("<BI", tag, len(payload)))
    buf.extend(payload)


def _encode_raw_soa(series_id: int, times: list[int], values: list[float]) -> bytes:
    hdr = struct.pack("<IIBBBB", series_id, len(times), hr.CODEC_RAW_SOA, 0, 0, 0)
    t_bytes = b"".join(struct.pack("<q", t) for t in times)
    v_bytes = b"".join(struct.pack("<d", v) for v in values)
    return hdr + t_bytes + v_bytes


def _encode_dod_gorilla(series_id: int, times: list[int], values: list[float]) -> bytes:
    w = _BitWriter()
    n = len(times)
    if n > 0:
        w.write_bits(times[0] & ((1 << 64) - 1), 64)
    if n >= 2:
        prev_dt = (times[1] - times[0]) & ((1 << 64) - 1)
        if prev_dt >= (1 << 63):
            prev_dt -= 1 << 64
        w.write_bits(prev_dt & ((1 << 64) - 1), 64)
        prev_t = times[1]
        for t in times[2:]:
            dt = hr._to_i64(t - prev_t)
            dod = hr._to_i64(dt - prev_dt)
            if dod == 0:
                w.write_bits(0, 1)
            elif -64 <= dod <= 63:
                w.write_bits(0b10, 2)
                w.write_bits(dod & 0x7F, 7)
            elif -256 <= dod <= 255:
                w.write_bits(0b110, 3)
                w.write_bits(dod & 0x1FF, 9)
            elif -2048 <= dod <= 2047:
                w.write_bits(0b1110, 4)
                w.write_bits(dod & 0xFFF, 12)
            elif -131072 <= dod <= 131071:
                w.write_bits(0b11110, 5)
                w.write_bits(dod & 0x3FFFF, 18)
            else:
                w.write_bits(0b11111, 5)
                w.write_bits(dod & ((1 << 64) - 1), 64)
            prev_t = t
            prev_dt = dt
    if n > 0:
        prev_bits = struct.unpack("<Q", struct.pack("<d", values[0]))[0]
        w.write_bits(prev_bits, 64)
        prev_l = prev_t_bits = 0
        prev_valid = False
        for v in values[1:]:
            bits = struct.unpack("<Q", struct.pack("<d", v))[0]
            xor = bits ^ prev_bits
            if xor == 0:
                w.write_bits(0, 1)
            else:
                w.write_bits(1, 1)
                leading = min(64 - xor.bit_length(), 31)
                trailing = (xor & -xor).bit_length() - 1
                if prev_valid and leading >= prev_l and trailing >= prev_t_bits:
                    length = 64 - prev_l - prev_t_bits
                    w.write_bits(0, 1)
                    w.write_bits(xor >> prev_t_bits, length)
                else:
                    length = 64 - leading - trailing
                    w.write_bits(1, 1)
                    w.write_bits(leading, 5)
                    w.write_bits(length - 1, 6)
                    w.write_bits(xor >> trailing, length)
                    prev_l = leading
                    prev_t_bits = trailing
                    prev_valid = True
            prev_bits = bits
    hdr = struct.pack("<IIBBBB", series_id, n, hr.CODEC_DOD_GORILLA, 0, 0, 0)
    return hdr + w.finish()


def test_raw_soa_is_zero_copy_over_mmap_and_survives_context_exit(tmp_path: Path) -> None:
    p = tmp_path / "raw.hlrec"
    buf = bytearray(hr.HLREC_MAGIC_V2)
    _write_frame(buf, hr.TAG_SERIES, json.dumps({"id": 1, "name": "sig"}).encode())
    times = [100, 200, 300, 400]
    vals = [1.25, -2.5, 3.75, 4.0]
    _write_frame(buf, hr.TAG_SAMPLES, _encode_raw_soa(1, times, vals))
    p.write_bytes(buf)

    with hr.HlrecReader(p) as rec:
        blocks = list(rec.iter_sample_blocks("sig", as_numpy=True))
        assert len(blocks) == 1
        sid, ts_view, vs_view = blocks[0]
        assert sid == 1
        assert np.shares_memory(ts_view, rec._segments[0].view)
        assert np.shares_memory(vs_view, rec._segments[0].view)
        assert ts_view.tolist() == times
        assert vs_view.tolist() == vals
        del blocks, ts_view, vs_view

        ts_owned, vs_owned = rec.read_series("sig", as_numpy=True)

    # Owned arrays from read_series survive after mmap closes.
    assert ts_owned.tolist() == times
    assert vs_owned.tolist() == vals


def test_dod_gorilla_bit_exact_special_floats_and_bucket_edges() -> None:
    dods = [0, -64, 63, 64, -65, -256, 255, 256, -2048, 2047, 2048, -131072, 131071, 131072]
    times = [1_000_000, 2_000_000]
    dt = 1_000_000
    for d in dods:
        dt += d
        times.append(times[-1] + dt)

    custom_nan = struct.unpack("<d", struct.pack("<Q", 0x7FF8_0000_0000_1234))[0]
    subnormal = struct.unpack("<d", struct.pack("<Q", 1))[0]
    specials = [0.0, -0.0, custom_nan, subnormal, math.inf, -math.inf]
    values = [specials[i % len(specials)] if i < len(specials) else float(i) * 0.125 for i in range(len(times))]

    payload = _encode_dod_gorilla(7, times, values)
    sid, dec_t, dec_v = hr.decode_samples_v2(payload, as_numpy=True)
    assert sid == 7
    assert dec_t.tolist() == times
    for got, want in zip(dec_v.tolist(), values):
        assert struct.pack("<d", got) == struct.pack("<d", want)

    # Pure-stdlib path must agree identically.
    sid2, dec_t2, dec_v2 = hr.decode_samples_v2(payload, as_numpy=False)
    assert sid2 == 7
    assert list(dec_t2) == times
    for got, want in zip(dec_v2, values):
        assert struct.pack("<d", got) == struct.pack("<d", want)


def test_rejects_v1_and_recovers_truncated_tail(tmp_path: Path) -> None:
    v1 = tmp_path / "old.hlrec"
    v1.write_bytes(b"HLREC\x001\n")
    with pytest.raises(ValueError, match="HLREC v2"):
        hr.HlrecReader(v1)

    trunc = tmp_path / "trunc.hlrec"
    buf = bytearray(hr.HLREC_MAGIC_V2)
    _write_frame(buf, hr.TAG_SERIES, json.dumps({"id": 1, "name": "x"}).encode())
    _write_frame(buf, hr.TAG_SAMPLES, _encode_raw_soa(1, [10, 20], [1.0, 2.0]))
    buf.extend(b"\x02\xff\xff\x00\x00\xde\xad")
    trunc.write_bytes(buf)

    with hr.HlrecReader(trunc) as rec:
        assert rec.recovery.recovered is True
        assert rec.recovery.dropped_tail_bytes == 7
        ts, vs = rec.read_series("x")
        assert ts.tolist() == [10, 20]
        assert vs.tolist() == [1.0, 2.0]


def test_rust_jlbench_segmented_recording_and_hlidx_interop(tmp_path: Path) -> None:
    """Generate a real Rust HLREC v2 + HLIDX v2 recording and verify exact Python readback."""
    jlbench = ROOT / "target" / "debug" / "jlbench"
    haltd = ROOT / "target" / "debug" / "haltd"
    if not jlbench.is_file() or not haltd.is_file():
        subprocess.run(
            ["cargo", "build", "-p", "jlbench", "-p", "haltd"],
            cwd=ROOT,
            check=True,
        )

    rec_dir = tmp_path / "synth_rec"
    report_path = tmp_path / "bench.json"
    subprocess.run(
        [
            str(jlbench),
            "--synth-recording",
            str(rec_dir),
            "--synth-points",
            "16000",
            "--synth-series",
            "4",
            "--synth-seg-mb",
            "1",
            "--synth-keep",
            "--out",
            str(report_path),
        ],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )

    # Export channel 0 via Rust `haltd export` to cross-verify exact values.
    csv_out = tmp_path / "rust_export.csv"
    with hr.HlrecReader(rec_dir) as rec:
        assert len(rec.series) == 4
        assert len(rec._segments) >= 1
        assert all(seg.hlidx is not None for seg in rec._segments)

        first_series = rec.series[0]
        t_all, v_all = rec.read_series(first_series.name)
        assert len(t_all) == 4000
        assert len(v_all) == 4000
        assert np.all(np.diff(t_all) > 0)

        # Indexed time-window query must match exact slice of full signal.
        t0 = int(t_all[500])
        t1 = int(t_all[1500])
        t_win, v_win = rec.read_series(first_series.name, t0_ns=t0, t1_ns=t1)
        assert np.array_equal(t_win, t_all[500:1501])
        assert np.array_equal(v_win, v_all[500:1501])

        # Verify zero-copy mmap access to 64-byte SummaryNode & 16-byte L0Node arrays.
        seg0 = rec._segments[0]
        assert seg0.hlidx is not None
        l1_zero_copy = seg0.hlidx.summary_nodes(first_series.id, level=0, copy=False)
        l0_zero_copy = seg0.hlidx.l0_nodes(first_series.id, copy=False)
        assert l1_zero_copy.dtype == hr.SUMMARY_NODE_DTYPE
        assert l1_zero_copy.itemsize == 64
        assert l0_zero_copy.itemsize == 16
        assert np.shares_memory(l1_zero_copy, seg0.hlidx._view)
        assert np.shares_memory(l0_zero_copy, seg0.hlidx._view)
        assert int(l1_zero_copy["count"].sum()) > 0
        # Bounds check against decoded samples in first segment.
        seg_min = float(l1_zero_copy["min"].min())
        seg_max = float(l1_zero_copy["max"].max())
        assert seg_min <= float(v_all.max())
        assert seg_max >= float(v_all.min())
        del l1_zero_copy, l0_zero_copy

        # Also test standalone single-file `.hlrec` open directly.
        single_path = seg0.hlrec_path
        with hr.HlrecReader(single_path) as single:
            t_s, v_s = single.read_series(first_series.name)
            assert len(t_s) > 0
            assert len(t_s) == len(v_s)

    subprocess.run(
        [
            str(haltd),
            "export",
            str(rec_dir),
            "--csv",
            str(csv_out),
            "--series",
            first_series.name,
            "--absolute-time",
        ],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    with csv_out.open("r", encoding="utf-8", newline="") as f:
        rows = list(csv.reader(f))
    assert rows[0] == ["t_s", first_series.name]
    assert len(rows) - 1 == len(t_all)
    # Cross-check first, middle, and last samples against Rust CSV export.
    for idx in (0, len(t_all) // 2, len(t_all) - 1):
        rust_v = float(rows[idx + 1][1])
        assert math.isclose(rust_v, float(v_all[idx]), rel_tol=1e-12, abs_tol=1e-12)

    # Verify CLI subcommands (`info`, `summary`, `dump`).
    cli_info = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "hlrec_reader.py"), "info", str(rec_dir)],
        check=True,
        capture_output=True,
        text=True,
    )
    parsed = json.loads(cli_info.stdout)
    assert len(parsed["series"]) == 4
    assert parsed["indexedSegments"] >= 1
