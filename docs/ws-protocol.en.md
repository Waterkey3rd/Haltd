# Haltd Data Channel Protocol (`WS` + `HTTP /api/rpc`)

> [中文](ws-protocol.md) | **English**

The Haltd daemon listens on `127.0.0.1:47110` (configurable via `--port`) and exposes both a low-latency WebSocket stream and a stateless HTTP JSON-RPC endpoint for IDE views, CLI forwarding, and automation scripts.

All binary wire discriminators, CLI exit-code mappings, and shared JSON-RPC DTOs are defined in [`crates/protocol`](../crates/protocol/src/lib.rs) (`haltd-protocol`) as the single source of truth (SSOT), with TypeScript definitions centered in [`webui/src/protocol.ts`](../webui/src/protocol.ts) and re-exported by [`vscode-ext/src/shared/protocol.ts`](../vscode-ext/src/shared/protocol.ts).

## Endpoints & Origin Policy

| Endpoint | Transport | Purpose |
|---|---|---|
| `ws://127.0.0.1:47110/ws` | WebSocket | JSON-RPC 2.0 requests + pushed binary sample/RTT/event frames + binary `timeline.query` replies |
| `http://127.0.0.1:47110/api/rpc` | HTTP `POST` | Stateless JSON-RPC 2.0 dispatch (returns `400 Bad Request` on invalid JSON; rejects binary-only replies such as `timeline.query` with `-32000`) |
| `http://127.0.0.1:47110/api/export.csv` | HTTP `GET` | Direct CSV export from TSDB window or `.hlrec` recording |
| `http://127.0.0.1:47110/api/recording.hlrec` | HTTP `GET` | Download current or specified `.hlrec` recording |
| `http://127.0.0.1:47110/timeline`, `/rtt`, `/watch`, `/info` | HTTP `GET` | Embedded Web UI pages (Timeline, RTT, Live Watch, Info & Memory Map) |

**Origin check (`crates/server/src/http.rs`)**:
- Native CLI/Python clients that omit the `Origin` header are allowed.
- Browser requests are allowed only when `Origin` starts with `http://127.0.0.1` or `http://localhost` (with optional port). Any other `Origin` receives `403 Forbidden`.

---

## JSON-RPC 2.0 Envelope

Request:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "eval.read",
  "params": { "target": "g_state.speed", "count": 1, "width": 4 }
}
```

Success response (`200 OK` on `/api/rpc`):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": { ... }
}
```

Error response:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "error": {
    "code": -32000,
    "message": "...",
    "data": { "code": "...", "message": "...", "causes": [], "actions": [] }
  }
}
```

Standard error codes (`crates/server/src/rpc.rs` / `http.rs`):
- `-32700`: Invalid JSON body
- `-32601`: Method not found
- `-32602`: Invalid parameters
- `-32000`: Server / target / diagnostic error (includes HTTP `timeline.query` binary-only rejection)

---

## JSON-RPC Methods

### Session, Project & Diagnostics
- `session.status` `{}` — returns backend state (`connected`, `nowNs`, `recordingInfo`, `lastRecordingPath`, `rolling`, `currentSource`, `playback`, and whether an active DAP `controller` holds run-control).
- `session.stats` `{ "includeCalls"?: bool }` — sampler throughput, HSS utilization, and optional detailed probe call stats.
- `session.fault` `{}` — reads Cortex-M fault registers (`CFSR`, `HFSR`, `MMFAR`, `BFAR`, `AFSR`, stacked frame) via the active controller.
- `project.discover` `{ "dir"?: string, "workspace"?: string }` — discovers `device`, `family`, `interface`, `speedKhz`, `probeKind`, `probeSelector`, `serial` (`string | null`), `dll`, `elf`, `elfMtimeMs`, `buildCommand`, `projectYaml`, `localYaml`, `configSource`, `flash`, `runToMain`, `maskInterruptsOnStep`, `vectorCatch`, `freezeOnHalt`, `activePreset`, `discoveredElfs`, and per-field `provenance` from `.haltd/project.yaml` + `.haltd/local.yaml` (plus CMake/Makefile/`.ioc` fallback, decoupled from `.vscode/`).
- `project.patch` `{ "dir"?: string, "workspace"?: string, "project"?: object, "local"?: object }` — comment-preserving partial edit of `.haltd/project.yaml` and `.haltd/local.yaml` (shared by the Info panel and `haltd project set`).
- `svd.resolve` `{ "device": string, "configured"?: string, "manufacturer"?: string, "mirror"?: string }` — resolves an SVD file across explicit path, `<cache_root>/svd/files/`, and installed ST/Ozone directories, plus candidate official download URLs.
- `svd.fetch` `{ "device": string, "manufacturer"?: string, "mirror"?: string, "force"?: bool }` — downloads, validates XML, and caches an official CMSIS-SVD file.
- `paths.info` `{}` — returns host cache directory paths (`{ cacheRoot, serveLog, recordingsDir }`).
- `probe.list` `{ "includeLan"?: bool, "timeoutMs"?: number }` — passively enumerates available probes, returning `{ probes, warnings? }`. `includeLan` defaults to `false` (zero LAN traffic); when `true`, runs an opt-in mDNS browse for XR-DAP with `timeoutMs` in `200..=5000` (default `1500`).
- `probe.select` `{ "dir"?: string, "workspace"?: string, "kind": "auto"|"jlink"|"probe-rs"|"xrdap", "selector"?: string, "dryRun"?: bool, "expectedHash"?: string }` — validates probe kind/selector (including typed XR-DAP `usb:`/`serial:`/`mdns:`/`tcp:` syntax) and saves machine-local probe selection to `.haltd/local.yaml` while preserving comments (supports `dryRun` preview and `expectedHash` optimistic locking).
- `devices.list` `{ "filter"?: string, "dll"?: string }` — No probe required. Unions built-in probe-rs and available J-Link DLL catalogs by case-insensitive model name. Returns `{ devices: [{ name, core, manufacturer, flashSize, ramSize, family, sources, matchedPackage? }] }`. Shared entries keep the DLL spelling and Registry sizes. `sources` indicates catalog membership, not debug or flash capability. A package match includes the matching template in `matchedPackage`.
- `target.describe` `{ "device": string, "family"?: string }` — No probe required. Strictly resolves a single device and returns `{ ok, name, familyName, manufacturer, core, source, flashSize, ramSize, memoryRegions, flashAlgorithms, overlay }` (including `postConnect` writes and `freeze` peripheral addresses/bits).

### Symbols (Live Target or Offline ELF)
- `symbols.complete` `{ "query"?: string, "limit"?: number, "elf"?: string, "workspace"?: string }` — prefixes matching ELF globals (`{ items: [{ name, type, address }] }`); works offline via cached `SymbolDb` when `elf` or `workspace` is provided.
- `symbols.resolve` `{ "candidates": string[], "elf"?: string, "workspace"?: string }` — returns `{ resolved, matched, address, type }` for the first matching candidate (supports offline ELF fallback).
- `symbols.inspect` `{ "expr": string, "depth"?: number, "maxChildren"?: number, "visualizers"?: string[], "elf"?: string, "workspace"?: string }` — offline type tree & leaf signal inspection using built-in and workspace Lua visualizers (`{ ok, elf, node, leaves }`).
- `symbols.list` `{ "filter"?: string, "limit"?: number, "elf"?: string, "workspace"?: string }` — lists ELF global/static symbols (`{ ok, elf, items }`).
- `symbols.sizes` `{ "top"?: number, "elf"?: string, "workspace"?: string }` — returns Flash/RAM usage and largest globals/functions (`{ ok, elf, flashBytes, ramBytes, sections, largestGlobals, largestFunctions }`).
- `symbols.memoryMap` `{ "elf"?: string, "workspace"?: string, "device"?: string, "maxSymbols"?: number }` — computes PT_LOAD region usage (counting `.data` in both Flash LMA and RAM VMA) and DWARF-attributed symbols (`{ ok, elf, device, flashBytes, ramBytes, regions, sections, symbols }`).

### Live Watch
- `watch.list` `{}` — list current watch entries.
- `watch.add` `{ "expr": string, "rateHz"?: number }` — add watch root (`WatchInfo`).
- `watch.modify` `{ "id": number, "expr": string }` — replace expression.
- `watch.remove` `{ "id": number }` — remove watch entry.
- `watch.expand` `{ "id": number }` / `watch.collapse` `{ "id": number }` — expand/collapse child members.
- `watch.setRate` `{ "id": number, "rateHz": number }` — set per-node polling rate (`0–20` Hz).
- `watch.write` `{ "id": number, "value": string }` — write scalar watch value to target memory.

### Direct Memory / Expression Evaluation
- `eval.read` `{ "target": string, "count"?: number, "width"?: 1|2|4 }` — evaluates an ELF expression, pointer cast (`*(T*)0x...`), or hex address without modifying Live Watch.
- `eval.readBatch` `{ "items": [{ "target": string, "count"?: number, "width"?: 1|2|4 }] }` — reads 1..=256 targets, executing hex-address items in a single probe actor job (`{ items }`).
- `eval.write` `{ "target": string, "value": string, "width"?: 1|2|4 }` — writes a scalar value or hex integer to an ELF expression or hex address.
- `eval.truthy` `{ "expr": string }` — evaluates a C/C++ expression to a boolean scalar via `SymbolDb::evaluate_number_virtual` (`{ ok, expr, value }`).
- `visualizers.reload` `{ "files"?: string[] }` — reloads `.haltd/visualizers.lua` and optional extra Lua files on the active daemon (`{ reloaded }`).

### Timeline, Presets & Recording
- `timeline.list` `{}` — active scalar & RTT plot series (`{ source, series }`); transparently reads active `PlaybackSession` when opened.
- `timeline.add` `{ "expr": string, "mode"?: "auto"|"hss"|"hw"|"probe-timed"|"poll", "group"?: string, "color"?: string, "priority"?: number }` (`actualMode` may be `"hss"`, `"probe-timed"`, `"poll"`, `"rtt"`, `"off"`, `"none"`, or `"playback"`) OR `{ "rttSignal": string, "group"?: string }`.
- `timeline.remove` `{ "seriesId": number }` / `timeline.clear` `{}`.
- `timeline.update` `{ "seriesId": number, "group"?: string, "color"?: string }`.
- `timeline.applyBatch` `{ "replace"?: bool, "rateHz"?: number, "signals": [{ "kind": "expr"|"rtt", "expr": string, "mode"?: string, "group"?: string, "color"?: string }] }`.
- `timeline.rate` `{}` / `timeline.setRate` `{ "rateHz": number }`.
- `timeline.subscribe` `{ "seriesIds": number[], "replace"?: bool }` / `timeline.unsubscribe` `{ "seriesIds": number[] }` — WebSocket only: streams `KIND_SAMPLES` frames and `KIND_EVENT` notifications.
- `timeline.query` `{ "seriesIds": number[], "t0": i64, "t1": i64, "widthPx": number, "ifChangedSince"?: u32, "maxRawPoints"?: number }` — **WebSocket only** (numeric `id` required; returns binary `KIND_QUERY`, `KIND_QUERY_RAW`, or `KIND_QUERY_UNCHANGED`); serves active `PlaybackSession` during offline playback.
- `timeline.stats` `{ "seriesIds": number[], "t0": i64, "t1": i64 }` — O(log N) exact window statistics (`count`, `min`, `max`, `mean`, `rms`, `std`, `p2p`, `maxAbsDv`, `maxDtUs`, `hasNan`, `crossesHalt`, `nonuniformWarning`) across both live and offline playback sources.
- `timeline.search` `{ "seriesId": number, "t0": i64, "t1": i64, "predicate": { "kind": "valueIn"|"valueOut"|"bitMask"|"absDeltaGt"|"gapGtUs", ... }, "direction"?: "forward"|"backward", "limit"?: number, "cursorNs"?: i64 }` — Zone-Map pruned search over `.hlidx` 64-byte summary blocks with cursor pagination and scanned-fraction progress.
- `analysis.spectrum` `{ "seriesId": number, "t0": i64, "t1": i64, "n"?: number, "window"?: "hann"|"flattop"|"blackman-harris"|"rect", "average"?: bool, "format"?: "binary"|"json", "includeBins"?: bool }` — backend real Radix-2 FFT with uniform resampling, Welch averaging, harmonic extraction, and THD (WS defaults to 8-byte aligned `KIND_SPECTRUM` binary frame; `format: "json"` or HTTP `/api/rpc` returns JSON).
- `events.query` `{ "t0"?: i64, "t1"?: i64 }` — query halted/resumed/reset/reload/sampling/fault/disconnected events (`ns`); serves active `PlaybackSession` during offline playback.
- `timeline.presets.list` `{ "workspace"?: string }`, `timeline.presets.save` `{ "workspace"?: string, "preset": TimelinePreset, "overwriteName"?: string }`, `timeline.presets.delete` `{ "workspace"?: string, "name": string }`, `timeline.presets.rename` `{ "workspace"?: string, "from": string, "to": string }`, `timeline.presets.setActive` `{ "workspace"?: string, "name": string | null }`, `timeline.presets.appendSignals` `{ "workspace"?: string, "exprs": string[] }`, `timeline.presets.removeSignal` `{ "workspace"?: string, "expr": string }`.
- `record.status` `{ "workspace"?: string }` (includes `rolling`, `currentSource`, `playback`) / `record.start` `{ "workspace"?: string, "path"?: string, "preRollSecs"?: number }` / `record.stop` `{}` / `record.export` `{ "format": "csv", "seriesIds": number[], "t0"?: i64, "t1"?: i64, "zoh"?: bool, "relativeTime"?: bool, "fromRecording"?: bool, "hlrecPath"?: string, "seriesNames"?: string[], "path"?: string }` / `record.saveHlrec` `{ "path"?: string }`.
- `record.list` `{ "workspace"?: string }` — list project `rolling` buffer and `saved/*.hlrec` recordings (`{ dir, recordings }`).
- `record.open` `{ "workspace"?: string, "target": string }` / `record.close` `{}` — load `.hlrec` or `rolling` into `PlaybackSession` (or return to `live` source).
- `record.saveRolling` `{ "workspace"?: string, "lastSecs"?: number, "t0"?: i64, "t1"?: i64, "path"?: string }` — snapshot the rolling 5-minute disk buffer (or slice) into a standalone `.hlrec`.
- `record.delete` `{ "workspace"?: string, "id": string }` — delete `"rolling"` or a saved `.hlrec` by ID/filename.

### RTT
- `rtt.status` `{}`, `rtt.channels` `{}`, `rtt.signals` `{}`.
- `rtt.subscribe` `{ "ch": number }` / `rtt.unsubscribe` `{ "ch": number }` — WebSocket binary `KIND_RTT` streaming.
- `rtt.read` `{ "ch": number, "cursor"?: u64, "fromTail"?: bool }` — stateless poll returning `{ data, base64, cursor }`.
- `rtt.write` `{ "ch": number, "data": string }` — write UTF-8 text to down-channel `ch`.

### Target Run Control & Inspection
- `target.halt` `{}` — pause the core.
- `target.go` `{}` — resume execution.
- `target.reset` `{ "halt"?: bool }` — reset target (`halt: true` stays stopped at entry; default `false` runs).
- `target.tasks` `{ "halt"?: bool, "backtrace"?: bool }` — snapshot FreeRTOS tasks and optional per-task backtraces (`{ ok, kernelTaskCount, tasks }`).
- `target.breakAt` `{ "target": string, "timeoutMs"?: number, "locals"?: bool, "backtrace"?: bool, "resume"?: bool }` — set a temporary hardware breakpoint (function or `file:line`), wait up to `timeoutMs` (returns `E_TIMEOUT` on timeout), and capture registers/locals/backtrace.
- `flash.reload` `{ "elf"?: string, "halt"?: boolean }` — flash & reload firmware through active session. With halt=true the core stays halted after reset; it is not resumed first.

---

## WebSocket Binary Frames

All multi-byte fields are **little-endian**. `VERSION = 2`.

| `kind` (byte 0) | Name | Origin | Payload Layout (after `[u8 kind, u8 ver=2]`) |
|---|---|---|---|
| `1` | `KIND_SAMPLES` | `ws.rs` | `u16 blocks`, `u32 reserved (=0)` (8 B aligned frame header); per block: `u32 series_id`, `u32 count`, `i64 first_t_ns`, `u32 dt_or_0 (=0)`, `u32 reserved (=0)` (24 B aligned block header), `i64 t_ns[count]`, `f64 values[count]` |
| `2` | `KIND_RTT` | `ws.rs` | `u8 count (=1)`, `u8 reserved (=0)`, `u8 channel`, `u32 len`, `u8 bytes[len]` |
| `3` | `KIND_EVENT` | `ws.rs` | `u16 count (=1)`, `i64 t_ns`, `u16 event_kind (1=Halted,2=Resumed,3=Reset,4=Reload,5=SamplingChanged,6=Fault,7=Disconnected)`, `u16 json_len`, `u8 detail_json[json_len]` |
| `4` | `KIND_QUERY` | `rpc.rs` | `u16 n_series`, `u32 request_id`, `u32 width`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`; per series: `u32 id`, `u32 reserved`, `f64 min[width]`, `f64 max[width]` |
| `5` | `KIND_QUERY_RAW` | `rpc.rs` | `u16 n_series`, `u32 request_id`, `u32 n_pts`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`, `f64 times_sec[n_pts]`; per series: `u32 id`, `u32 has_data (0\|1)`, `f64 values[has_data ? n_pts : 0]` |
| `6` | `KIND_QUERY_UNCHANGED` | `rpc.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 revision`, `u32 reserved (=0)` |
| `7` | `KIND_SPECTRUM` | `analysis.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 series_id`, `u32 bins`, `u32 flags`, `u16 n_harm`, `u16 n_avg`, `f64 df_hz`, `f64 fs_hz`, `f64 f0_hz`, `f32 f0_amp`, `f32 thd` (56 B aligned); `f64 harm_hz[n_harm]`, `f32 harm_amp[n_harm]`, `u16 harm_order[n_harm]`, 0..7 B pad to 8 B, `f32 amp[bins]` |

Text messages on `/ws` outside request replies include:
- `{"type":"watch","values":[...]}` push notifications for Live Watch updates.
- `{"jsonrpc":"2.0","method":"record.stateChanged","params":{ active, path, startedNs, samples, dropped, lastRecordingPath }}` pushed whenever recording starts or stops.
- `{"jsonrpc":"2.0","method":"session.disconnected","params":{ reason, rolling }}` pushed when the probe detaches unexpectedly and the daemon seals the active rolling recording to disk.

---

## Stdlib Python Example (`POST /api/rpc`)

```python
import json
import urllib.request

def rpc(method: str, params: dict | None = None, port: int = 47110) -> dict:
    payload = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params or {},
    }).encode("utf-8")
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/api/rpc",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        body = json.loads(resp.read().decode("utf-8"))
    if "error" in body:
        raise RuntimeError(f"RPC {method} failed: {body['error']}")
    return body["result"]

if __name__ == "__main__":
    print(json.dumps(rpc("eval.read", {"target": "uwTick"}), indent=2))
```

---

## Third-Party IDE / Editor Integration Guide

All core logic lives inside the Haltd daemon, standard DAP adapter, and `--json` CLI rather than VS Code private APIs. Editors such as Neovim, CLion, Zed, or Emacs can integrate with minimal glue:

1. **Client-agnostic config**: store team settings in `.haltd/project.yaml` and personal probe overrides in `.haltd/local.yaml` (or bootstrap via `haltd project init`).
2. **Standard DAP**: point your editor's DAP client to spawn `haltd dap` (stdio bridge to local port `47111`, automatically ensuring the daemon is running). Pass `project` (or workspace directory) on `launch`/`attach` to inherit `.haltd/project.yaml`.
3. **Live data & offline inspection**:
   - Call `watch.*`, `eval.*`, `rtt.*`, `target.describe`, and `symbols.memoryMap` over `ws://127.0.0.1:47110/ws` or `POST /api/rpc`.
   - When no daemon is active, fall back directly to `haltd project --json`, `haltd devices --describe <DEV> --json`, `haltd symbols --map --json`, and `haltd probe list --json`.
4. **Embeddable WebUI**: open `http://127.0.0.1:47110/timeline?lang=en&theme=dark`, `/rtt`, `/watch`, and `/info` in any browser or embedded WebView to reuse the full oscilloscope (with FFT spectrum), multi-channel RTT, Live Watch, and Info / Memory Map views with zero frontend rewrite.
