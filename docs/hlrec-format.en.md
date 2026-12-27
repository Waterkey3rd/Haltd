# HLREC v2 / HLIDX v2 Binary Recording Format Specification

> [中文](hlrec-format.md) | **English**

Haltd v2 uses a single unified **`HLREC\x002\n`** recording format with a companion two-level **`HLIDX\x002\n`** index across:

- **Background 5-minute rolling buffer** (`.haltd/recordings/rolling/`)
- **Single-file archive recordings** (`*.hlrec` + sibling `*.hlidx`)
- **Multi-segment directory recordings** (`manifest.json` + `seg_NNNNNN_<unix_secs>.hlrec` / `.hlidx`, default 256 MiB compressed or `10⁸` samples per segment for 100 GB–1+ TB replay)

All fixed-width integers and IEEE-754 floats at the container level are **Little-Endian**. Bitstreams inside compressed sample blocks are **MSB-first**.

---

## 1. Layout & Segment Manifest (`manifest.json`)

### 1.1 Single-File Recording

```text
capture.hlrec      # Data stream (HLREC\x002\n)
capture.hlidx      # Sealed two-level index (optional; rebuilt if absent)
```

### 1.2 Multi-Segment Directory Recording

```text
<recording_dir>/
  manifest.json                  # Segment manifest (version = 2, atomically renamed)
  seg_000001_1735260000.hlrec    # Segment 1 data
  seg_000001_1735260000.hlidx    # Segment 1 index
  seg_000002_1735260600.hlrec    # Segment 2 data
  seg_000002_1735260600.hlidx    # Segment 2 index
```

`manifest.json` (UTF-8 JSON, `camelCase`):

```json
{
  "version": 2,
  "sessionId": "1735260000000000000",
  "status": "sealed",
  "activeSeq": 2,
  "retentionSecs": 0,
  "maxSizeBytes": 0,
  "device": "STM32H723VG",
  "elf": "build/app.elf",
  "workspace": "/path/to/project",
  "segments": [
    {
      "seq": 1,
      "file": "seg_000001_1735260000.hlrec",
      "startedUnixNs": 1735260000000000000,
      "tMinNs": 1000000,
      "tMaxNs": 60000000000,
      "samples": 960000,
      "bytes": 4123456,
      "status": "sealed"
    }
  ]
}
```

- `retentionSecs = 0` and `maxSizeBytes = 0` indicate an unbounded explicit recording; rolling buffers default to `retentionSecs = 300`, `maxSizeBytes = 536870912` (512 MiB).
- Segments rotate at 256 MiB compressed (explicit) or `100_000_000` samples so `u32` counts in `.hlidx` never overflow.

---

## 2. `.hlrec` v2 File Structure

### 2.1 Header (8 bytes)

| Offset | Length | Hex | Description |
| --- | --- | --- | --- |
| `0` | `8` | `48 4C 52 45 43 00 32 0A` | ASCII `HLREC\x002\n` |

> **Compatibility**: v2 readers accept `HLREC\x002\n` only; legacy `HLREC\x001\n` and `JLREC\x001\n` are rejected.

### 2.2 Frame Envelope

Sequential frames follow immediately after byte 8:

| Offset | Length | Type | Description |
| --- | --- | --- | --- |
| `0` | `1` | `u8` | `tag` |
| `1` | `4` | `u32` LE | `payload_len` |
| `5` | `payload_len` | `u8[]` | `payload` |

### 2.3 Frame Tags

| `tag` | Constant | Encoding | Description |
| --- | --- | --- | --- |
| `1` | `TAG_SERIES` | UTF-8 JSON | Channel registration (channels may be added mid-recording) |
| `2` | `TAG_SAMPLES` | Binary | Sample block for one series (`CODEC_RAW_SOA` or `CODEC_DOD_GORILLA`) |
| `3` | `TAG_EVENT` | UTF-8 JSON | Target lifecycle event (`Halted`, `Resumed`, `Reset`, `Reload`, `SamplingChanged`, `Fault`, `Disconnected`) |
| `4` | `TAG_SESSION_META` | UTF-8 JSON | Session metadata (first frame) |
| `5` | `TAG_CHECKPOINT` | UTF-8 JSON | Sealed checkpoint summary (trailing frame) |

---

## 3. `TAG_SAMPLES (2)` Sample Block Codec

Each `TAG_SAMPLES` payload starts with a 12-byte header:

| Offset | Length | Type | Description |
| --- | --- | --- | --- |
| `0` | `4` | `u32` LE | `series_id` |
| `4` | `4` | `u32` LE | `count` (`N`) |
| `8` | `1` | `u8` | `codec` (`0` = Raw SoA, `1` = DoD + Gorilla) |
| `9` | `3` | `u8[3]` | `reserved` (`0, 0, 0`) |
| `12` | `payload_len - 12` | `u8[]` | Encoded `body` |

Writers automatically select `codec = 1` only when compressed bytes are strictly smaller than `N * 16`, falling back to `codec = 0` otherwise.

### 3.1 `codec = 0`: Raw SoA (Zero-Copy)

`body` is exactly `N * 16` bytes:

| Offset (in `body`) | Length | Type | Description |
| --- | --- | --- | --- |
| `0` | `N * 8` | `i64[N]` LE | Timestamps in nanoseconds (`ns`) |
| `N * 8` | `N * 8` | `f64[N]` LE | IEEE-754 double-precision values |

Zero-copy readable directly from `mmap` via `memoryview` or `numpy.frombuffer(..., dtype="<i8")`.

### 3.2 `codec = 1`: Delta-of-Delta + Gorilla XOR (Bit-Exact Lossless)

`body` is one contiguous **MSB-first** bitstream (zero-padded to the final byte; **no byte alignment** between timestamps and values):

1. **Timestamps (`N` signed `i64` values, wrapping 64-bit two's complement)**:
   - `t[0]`: 64 raw bits.
   - If `N >= 2`: `dt = t[1].wrapping_sub(t[0])`, 64 raw bits.
   - For `i = 2 .. N-1`, `dod = (t[i] - t[i-1]) - prev_dt` (wrapping `i64`):

     | Prefix | Extra Bits | Signed Range |
     | --- | --- | --- |
     | `0` | `0` | `dod == 0` |
     | `10` | `7` | `[-64, 63]` |
     | `110` | `9` | `[-256, 255]` |
     | `1110` | `12` | `[-2048, 2047]` |
     | `11110` | `18` | `[-131072, 131071]` |
     | `11111` | `64` | Full 64-bit `i64` |

2. **Values (`N` IEEE-754 `f64` bit patterns; bit-exact for `-0.0`, subnormals, Inf, and NaN payloads)**:
   - `v[0]`: 64 raw bits (`prev_bits`).
   - For `i = 1 .. N-1`, `xor = v[i].to_bits() ^ prev_bits`:
     - `xor == 0`: emit `0`.
     - `xor != 0`: emit `1`, compute `leading = min(clz(xor), 31)`, `trailing = ctz(xor)`:
       - Reuse window if initialized and `leading >= prev_leading && trailing >= prev_trailing`:
         emit `0` followed by `len = 64 - prev_leading - prev_trailing` bits of `xor >> prev_trailing`.
       - New window otherwise:
         emit `1`, 5-bit `leading`, 6-bit `len - 1` (`len` in `1..=64`, `leading + len <= 64`), and `len` bits of `xor >> trailing`; set `prev_leading = leading`, `prev_trailing = 64 - leading - len`.

---

## 4. `.hlidx` v2 Companion Index Format

Sealed `.hlidx` files store contiguous fixed-size arrays enabling O(1) cold open (2 positional reads) and zero-copy `mmap` access to `FrameEntry`, `L0Node`, and 64-byte `SummaryNode` pyramids.

### 4.1 Layout

```text
+---------------------------------------------------+  offset 0
| Header (32 B): "HLIDX\x002\n", version, spans     |
+---------------------------------------------------+  offset 32
| Series 0: FrameEntry[] | L0Node[] | L1[] | L2[].. |
| Series 1: FrameEntry[] | L0Node[] | L1[] | L2[].. |
| ...                                               |
+---------------------------------------------------+  offset = dir_offset
| IndexDirectory (UTF-8 JSON, dir_len bytes)        |
+---------------------------------------------------+  file_len - 24
| Footer (24 B): dir_offset, dir_len, "IDX2END\n"   |
+---------------------------------------------------+  file_len
```

### 4.2 Header (32 bytes) & Footer (24 bytes)

- **Header**: `[0..8]` `"HLIDX\x002\n"`, `[8..12]` `version: u32 = 2`, `[12..16]` `flags: u32 = 1`, `[16..20]` `l0_span: u32 = 64`, `[20..24]` `l1_span: u32 = 1024`, `[24..28]` `fanout: u32 = 16`, `[28..32]` `reserved = 0`.
- **Footer**: `[0..8]` `dir_offset: u64`, `[8..16]` `dir_len: u64`, `[16..24]` `"IDX2END\n"`.

### 4.3 Fixed-Size Records (Little-Endian)

- **`FrameEntry` (32 B)**: `first_index: u64`, `t_first_ns: i64`, `file_offset: u64`, `sample_count: u32`, `frame_bytes: u32`.
- **`L0Node` (16 B)**: `t_first_ns: i64`, `min: f32` (rounded down), `max: f32` (rounded up).
- **`SummaryNode` (64 B, cache-line-aligned)**:
  `t_first_ns: i64` (`0..8`), `min: f64` (`8..16`), `max: f64` (`16..24`), `mean: f64` (`24..32`), `m2: f64` (`32..40`), `bit_or: u32` (`40..44`), `bit_and: u32` (`44..48`), `max_abs_dv: f32` (`48..52`), `max_dt_us: u32` (`52..56`), `count: u32` (`56..60`), `flags: u32` (`60..64`: bit0 `HAS_NAN`, bit1 `BITS_VALID`, bit2 `CROSSES_HALT`, bit3 `PARTIAL`).

---

## 5. Crash Recovery

If recording terminates mid-frame, trailing incomplete bytes (< 5-byte envelope or < `payload_len`) are ignored and reported as `dropped_tail_bytes` while preserving all preceding complete frames. Missing or mismatched `.hlidx` files fall back transparently to frame scanning (or rebuild in `ReplayStore`).

---

## 6. Python Zero-Copy Reader

Use [`scripts/hlrec_reader.py`](../scripts/hlrec_reader.py) (zero external dependencies; optional NumPy fast path with zero-copy `mmap` views for raw SoA frames and `.hlidx` structured arrays):

```python
from scripts.hlrec_reader import HlrecReader

with HlrecReader("capture.hlrec") as rec:
    print([s.name for s in rec.series])
    t_ns, val = rec.read_series("g_motor.iq")
    t_win, v_win = rec.read_series("g_motor.iq", t0_ns=1_000_000_000, t1_ns=2_000_000_000)
    l1 = rec.summary_nodes("g_motor.iq", level=0)  # zero-copy mmap structured ndarray
```

CLI usage:

```bash
python3 scripts/hlrec_reader.py info capture.hlrec
python3 scripts/hlrec_reader.py summary capture.hlrec --series g_motor.iq --level 0
python3 scripts/hlrec_reader.py dump capture.hlrec --series g_motor.iq --limit 20
```
