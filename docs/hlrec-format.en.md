# HLREC v3 & Offline Bundle v1 Format Specification

> [中文](hlrec-format.md) | **English**

Haltd v2 retires the legacy HLREC v2 / `.hlidx` rolling buffer and standardizes on immutable **HLREC v3 Runs** (`crates/run`) and portable **Offline Bundles v1** for explicit waveform recording, fault evidence archiving, boardless read-only operator analysis, and cross-host replay.

All fixed-width integers and IEEE-754 floats at the container level are **Little-Endian**. Raw segments are immutable once sealed; read-only inspection and derived operator caches never mutate source Runs in place.

---

## 1. Run Directory Layout (`.haltd/runs/<run_id>/`)

```text
<run_dir>/
  run_manifest.json      # Atomic O(1) Run summary & segment manifest (version = 3)
  seg_000001.hlrec3      # Immutable binary segment #1 (sealed with blake3)
  seg_000002.hlrec3      # Immutable binary segment #2 (rotated by size/sample bounds)
```

- On normal stop (`run.stop`), the writer appends `TAG_SEAL` (including `contentBlake3`) and atomically replaces `run_manifest.json`.
- **Raw vs derived isolation**: probe-free external `role: "source"` streams fan out losslessly into active `HLREC v3` Runs (preserving `sourceSeq`, `TimeQuality`, `Missing`/`Invalid`, and raw bytes), while `role: "derived"` operator outputs never enter raw `HLREC v3` segments.
- If `run_manifest.json` is missing or corrupt, readers fall back strictly read-only to scanning raw `.hlrec3` segments and report `IncompleteReason::MissingIndex` without modifying disk.
- If capture terminates mid-frame (power loss / crash), trailing partial bytes are discarded cleanly and reported via `droppedTailBytes`, preserving all prior complete frames.

---

## 2. `.hlrec3` Segment Structure (`crates/run/src/format.rs`)

### 2.1 20-Byte Header

| Offset | Length | Type / Value | Description |
| --- | --- | --- | --- |
| `0` | `8` | `48 4C 52 45 43 00 33 0A` | ASCII magic `HLREC\x003\n` |
| `8` | `4` | `u32` LE | `version = 3` (newer format versions such as `v4` fail fast with `UnknownVersion`) |
| `12` | `4` | `u32` LE | `required_features` bitmask (currently `0`; any unknown required bit fails fast) |
| `16` | `4` | `u32` LE | `optional_features` bitmask (unknown optional bits are skipped and recorded) |

### 2.2 Frame Envelope & Forward Compatibility

Sequential frames follow byte 20: `u8 tag` + `u8 flags` + `u32 payload_len (LE)` + `u8 payload[payload_len]` (max frame `64 MiB`):
- `flags & RECORD_FLAG_REQUIRED (0x01)`: unknown required tags fail fast instead of being ignored silently.
- Unknown optional tags (such as reserved compatibility vector Tag `6`) are skipped by `payload_len` and recorded in `skippedOptionalTags`.

### 2.3 Frame Tags

| `tag` | Constant | Description |
| --- | --- | --- |
| `1` | `TAG_RUN_HEADER` | Run metadata (`RunMetadata` JSON) |
| `2` | `TAG_SOURCE_DESC` | Signal source descriptor (`SourceId`, name, unit, `schemaRev`, `TimeQuality`) |
| `3` | `TAG_BATCH` | Raw sample batch (`sourceSeq`, `hostCaptureNs`, optional `rawTick`, bit-exact `f64`) |
| `4` | `TAG_BOUNDARY` | Lifecycle boundary event (halt/resume/reset/reload/disconnect/pin) |
| `5` | `TAG_SEAL` | Segment seal (`samples`, time bounds, revision bounds, `contentBlake3`) |
| `6` | *(reserved)* | Intentionally unassigned optional unknown-tag compatibility vector |
| `7` | `TAG_RAW_RTT` | Raw RTT chunk bytes |
| `8` | `TAG_CLOCK_SEGMENT` | Clock re-anchor segment (`ClockSegment`, arch-neutral `ClockDomain::TargetCycleCounter` with `targetCyccnt` alias) |
| `9` | `TAG_FAULT_CARD` | Architecture-neutral fault evidence card (`FaultCard`: `arch`, `u64` PC frames, generic `faultRegisters: BTreeMap<String, u64>`, ready for Cortex-M and 64-bit RISC-V) |
| `10` | `TAG_RESOLVED_PLAN` | Admitted capture plan snapshot (`ResolvedPlan`) |
| `11` | `TAG_RTT_DESC` | RTT channel descriptor (`RttChannelDesc`) |
| `12` | `TAG_BATCH_COMPRESSED` | Bit-exact lossless compressed sample batch (falls back to `TAG_BATCH` on high-entropy data) |

---

## 3. Offline Bundle v1 (`bundle_manifest.json`)

Exported via `bundle.export` RPC or the Timeline **Bundle / Compat** panel for portable boardless sharing:

```text
<bundle_dir>/
  bundle_manifest.json   # version = 1, executesCode = false, per-file blake3 & missing resources
  segments/
    seg_000001.hlrec3
```

- `executesCode` is permanently `false`: opening or inspecting a Bundle never executes arbitrary code.
- Readable on empty-cache, boardless hosts; verifies per-file `blake3` hashes and explicitly lists missing resources (`MissingElf`, `MissingIndex`).

---

## 4. Offline CLI Inspection, Export & Analysis

Operate on any HLREC v3 Run or Bundle v1 with zero probe access:

```bash
# Strictly read-only compatibility & integrity check (never mutates source; exit 0=readable)
haltd compat inspect .haltd/runs/<run_id> --json

# Export Run to CSV (supports --zoh, --series, --absolute-time)
haltd export .haltd/runs/<run_id> --csv out.csv --zoh --json

# Offline FFT, read-only operator execution, and run-to-run diff
haltd analyze fft .haltd/runs/<run_id> --series g_motor.iq --window hann --json
haltd analyze run-operator .haltd/runs/<run_id> --operator builtin:stats --json
haltd analyze diff .haltd/runs/<base> .haltd/runs/<target> --json

# Generate & verify the 9-case compatibility corpus and frozen surface descriptor
haltd compat generate-corpus /tmp/haltd-corpus --json
haltd compat verify-matrix /tmp/haltd-corpus --markdown
haltd compat frozen-surface --json
```
