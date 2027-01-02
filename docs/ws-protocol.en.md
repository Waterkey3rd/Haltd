# Haltd v2 Data Channel Protocol (`WS` + `HTTP /api/rpc`)

> [中文](ws-protocol.md) | **English**

The Haltd v2 daemon listens on `127.0.0.1:47210` (configurable via `--port`; DAP listens on `47211 = port + 1`) and exposes a low-latency WebSocket stream, an identity/readiness endpoint, and a stateless HTTP JSON-RPC endpoint for IDE views, CLI forwarding, and automation scripts.

All binary wire discriminators, CLI exit-code mappings, and shared JSON-RPC DTOs live in [`crates/protocol`](../crates/protocol/src/lib.rs) (`haltd-protocol`) as the single source of truth (SSOT), with TypeScript definitions centered in [`webui/src/protocol.ts`](../webui/src/protocol.ts) and re-exported by [`vscode-ext/src/shared/protocol.ts`](../vscode-ext/src/shared/protocol.ts).

## Endpoints & Origin Policy

| Endpoint | Transport | Purpose |
|---|---|---|
| `http://127.0.0.1:47210/api/identity` | HTTP `GET` | Daemon identity & readiness handshake (`product: "haltd"`, `channel: "v2"`, `protocolVersion: 2`, `buildId`, `pid`, `httpPort`, `dapPort`, `ready`, `activity`) |
| `ws://127.0.0.1:47210/ws` | WebSocket | JSON-RPC 2.0 requests + pushed binary sample/RTT/event frames + binary `timeline.query` / `analysis.spectrum` replies |
| `http://127.0.0.1:47210/api/rpc` | HTTP `POST` | Stateless JSON-RPC 2.0 dispatch (`400 Bad Request` on invalid JSON; rejects binary-only replies with `-32000`) |
| `http://127.0.0.1:47210/api/export.csv` | HTTP `GET` | Direct CSV export from hot TSDB window or a sealed HLREC v3 Run directory |
| `http://127.0.0.1:47210/timeline`, `/rtt`, `/watch`, `/info` | HTTP `GET` | Embedded Web UI pages (Timeline, RTT, Live Watch, Info / Pack Matrix / Memory Map) |
| `http://127.0.0.1:47210/plugins/<id>/ui/*` | HTTP `GET` | Sandboxed custom plugin UI escape hatch (strict `CSP: ... connect-src 'none'`, `X-Content-Type-Options: nosniff`, traversal-blocked) |

**Origin check (`crates/server/src/http.rs`)**:
- Native CLI/Python clients omitting `Origin` are allowed.
- Browser requests are allowed only when `Origin` starts with `http://127.0.0.1` or `http://localhost` (optional port); all other origins receive `403 Forbidden`.

---

## JSON-RPC 2.0 Envelope

Request:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "read.ram",
  "params": {
    "symbol": "g_state.speed",
    "sessionId": "session_1",
    "generation": 1,
    "firmwareDigest": "..."
  }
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

Standard error codes (`crates/server/src/rpc/mod.rs` / `http.rs`):
- `-32700`: Invalid JSON body
- `-32601`: Method not found
- `-32602`: Invalid parameters
- `-32000`: Server / arbitration / target / diagnostic error (including `E_UNSUPPORTED` audit rejections for retired unbrokered RPCs)

> **Security boundary**: data-channel callers can never self-assert `ClientRole::Dap` (`_clientRole: "dap"` is downgraded to `webui`). Retired unbrokered hardware RPCs (`eval.*`, `watch.*`, `target.*`, `flash.reload`, `rtt.write`) are blocked at the entry gate and logged in the `ControlBroker` audit trail.

---

## JSON-RPC Methods

### 1. Session, Project, Devices & Symbols
- `session.status` `{}` — returns connection status, probe/target info, `broker: { sessionId, generation, firmwareDigest }`, `nowNs`, and whether an active DAP `controller` owns control.
- `session.stats` `{}` — returns sampler throughput and HSS counters (`includeCalls: true` is retired and rejected by the entry gate).
- `project.discover` `{ "dir"?: string, "workspace"?: string }` — discovers project/local settings and per-field `provenance` from `.haltd/project.yaml` + `.haltd/local.yaml` (plus CMake/Makefile/`.ioc` fallback).
- `project.patch` `{ "dir"?: string, "workspace"?: string, "project"?: object, "local"?: object }` — comment-preserving partial edit of `.haltd/project.yaml` and `.haltd/local.yaml`.
- `svd.resolve` / `svd.fetch` — resolves or fetches and caches official CMSIS-SVD files.
- `paths.info` `{}` — returns `{ cacheRoot, serveLog, recordingsDir }` (where `recordingsDir` points to `.haltd/runs` or cache `runs`).
- `probe.list` `{ "includeLan"?: bool, "timeoutMs"?: number }` — passively enumerates probes; `includeLan: true` opts into mDNS XR-DAP discovery (`timeoutMs` in `200..=5000`).
- `probe.select` `{ "dir"?: string, "workspace"?: string, "kind": "auto"|"jlink"|"probe-rs"|"xrdap", "selector"?: string, "dryRun"?: bool, "expectedHash"?: string }` — validates and writes personal probe selection to `.haltd/local.yaml`.
- `devices.list` `{ "filter"?: string, "dll"?: string, "source"?: "all"|"jlink"|"probe-rs" }` — offline combined target catalog search.
- `target.describe` `{ "device": string, "family"?: string, "workspace"?: string }` — strict single-device resolution (`memoryRegions`, `flashAlgorithms`, `externalFlashAlgorithms` with origin + `blake3` digest, and `overlay`).
- `target.confirmFlashAlgorithm` `{ "device": string, "blake3Hex": string, "workspace"?: string }` — explicitly confirms a reviewed external chip-pack flash algorithm `blake3` digest for the running daemon (unconfirmed external algorithms are stripped on attach and rejected on flash).
- `symbols.complete` / `symbols.resolve` / `symbols.inspect` / `symbols.list` / `symbols.sizes` / `symbols.memoryMap` — live or offline ELF inspection; `symbols.inspect` expands types using zero-Lua declarative visualizers.
- `visualizers.reload` `{ "files"?: string[] }` — reloads `.haltd/visualizers.yaml` and optional YAML/JSON rule files.

<a id="live-inspect"></a>

**Live `symbols.inspect`**
```json
{"method":"symbols.inspect","params":{"live":true,"_clientId":"panel-1",
 "sessionId":"<sessionId>","generation":7,"firmwareDigest":"<firmwareDigest>",
 "items":[{"expr":"motor","path":["encoder","speed"]},{"expr":"gain"}],
 "depth":0,"valuesOnly":true}}
```

Use the binding from `broker.status` and a stable client ID. Send 1–128 items with at most 32 path segments each. Depth 1 includes children (default 128 per item, maximum 256, total requested limit 1024). The ordered `items` reply contains `{node}` or `{error}` per item. At depth 0, `valuesOnly` allows `[value, rawHex]` for fixed non-pointer scalars. Other items retain full descriptors. Batch `feedback` reports combined origins, earliest capture and maximum age. A broker rejection returns `outcome` instead of items. Wait `minIntervalMs` after completion before issuing another live read. The session allows 16 dependent stages and 4096 bytes including merged gaps. Offline inspection still takes a single `expr`.

### 2. Broker Arbitration, Parameter Tuning & Admitted Reads (`ControlBroker`)
- `broker.status` `{}` — returns channel metadata, `supportedBackends`, `sessionId`, `generation`, `owner`, `phase`/`phaseDetail`, `target`, `activeGrants`, `pendingParams`, `pendingActions`, `pendingApprovals`, `pendingToolApprovals`, `activeTool`, `syncNotifications`, `explicitRun`, and `openViews`.
- `broker.messages` `{ "sinceSeq"?: number, "limit"?: number, "includeReads"?: bool }` — returns bounded control/approval audit history (omitting high-frequency `read.*` by default).
- `action.request` / `action.status` — submits or polls approval-gated action tickets (`flash`, `break_at`, `read.fault`, `read.tasks`, `read.stackDump`; calling `read.fault`/`read.tasks`/`read.stackDump` directly queues into the same ticket flow, approved via paired WS `approval.decideAction`).
- `control.claim` / `control.handoff` / `control.release` — explicit control ownership lifecycle.
- `control.request` `{ "intent": "halt"|"go"|"reset", "halt"?: bool, "sessionId"?: string, "generation"?: number, "ttlNs"?: number, "reason"?: string }` — submits a one-time control request; when DAP owns control, returns `pending_approval` (`executed: false`) awaiting paired WS `approval.decideControl`.
- `control.decide` `{ "approvalId": number, "approve": bool, "reason"?: string }` — approval decision when a non-DAP actor owns control.
- `param.request` `{ "symbol": string, "value": number, "sessionId": string, "generation": number, "firmwareDigest": string }` — opens a parameter grant ticket (`{ ticket, kind: "pending_approval", executed: false }`) without writing target RAM.
- `param.grant` `{ "granteeId": string, "granteeRole"?: string, "symbol": string, "typeName"?: string, "addr": number|string, "sizeBytes": number, "minValue": number, "maxValue": number, "minIntervalNs"?: number, "ttlNs"?: number }` — grants bounded parameter write authority (or via paired WS `approval.grantParam` when DAP owns control).
- `param.write` `{ "grantId": number, "expectedVersion": number, "value": number, "sessionId"?: string, "generation"?: number, "reason"?: string }` — executes a bounds-, rate-, and version-checked scalar write to fixed plain RAM.
- `read.published` `{ "symbol": string }` — reads cached published values with `capturedAtNs`, `ageNs`, and `stale`.
- `read.ram` `{ "symbol"?: string, "addr"?: number|string, "len"?: number, "preferCache"?: bool, "sessionId"?: string, "generation"?: number, "firmwareDigest"?: string }` — reads target plain RAM, peripheral/SCS registers, or static scalar expressions within size/rate budgets (plain RAM uses the freshness cache; registers always read live without gap coalescing), clearly distinguishing `live_ram` from timestamped cache (`ram_cache` / `staleRead`).
- `read.truthy` `{ "expr": string, "sessionId": string, "generation": number, "firmwareDigest": string }` — evaluates C/C++ conditions over bounded stamped `read.ram`.

### 3. Capture Plans, Explicit HLREC v3 Runs & Isolated Views
- `plan.admit` `{ "signals": [{ "expr": string, "mode"?: string }], "rateHz"?: number, "device"?: string, "probeKind"?: string }` — admits a capture plan and computes per-signal modes, bandwidth budget, and warnings.
- `plan.apply` `{ "resolvedPlan"?: object, "rateHz"?: number, "clear"?: bool }` — applies an admitted plan to the live `Sampler` (or pauses with `rateHz: 0` / clears with `clear: true`).
- `run.start` `{ "workspace"?: string, "outputDir"?: string, "resolvedPlan"?: object, "sources"?: [...], "rateHz"?: number }` — starts an explicit HLREC v3 Run (only explicit Runs keep the probe alive after debugger disconnect).
- `run.append` / `run.appendRtt` / `run.reanchorClock` / `run.recordFault` — appends batches, RTT chunks, clock anchors, or fault entries to an active Run.
- `run.pin` `{ "runId"?: string, "t0Ns": i64, "t1Ns": i64, "label"?: string }` — pins a cursor window of interest.
- `run.stop` `{ "runId"?: string, "stopSampling"?: bool }` — stops and seals the active Run (`blake3` seals + atomic `run_manifest.json`).
- `run.status` `{}` / `run.list` `{ "workspace"?: string }` / `run.summary` `{ "dir": string }` — inspects active Run state, lists `.haltd/runs/`, or reads a Run summary strictly read-only.
- `view.open` `{ "dir": string }` / `view.snapshot` `{ "viewId": number, "maxPoints"?: number }` / `view.close` `{ "viewId": number }` — opens isolated read-only views of historical Runs without touching live sampling or hardware. Pass the returned `viewId` to `timeline.query`, `timeline.stats`, `timeline.search`, `analysis.spectrum`, and `events.query` to replay offline Runs directly on the main Timeline over the same binary LOD/Raw/Stats/FFT pipeline.

### 4. Timeline Queries, Presets, RTT & Export
- `timeline.list` / `timeline.rate` / `timeline.update`
- `timeline.subscribe` / `timeline.unsubscribe` — WebSocket only: streams `KIND_SAMPLES` and `KIND_EVENT` binary frames.
- `timeline.query` — **WebSocket only** (accepts optional `viewId` for offline `RunView` replay): returns binary `KIND_QUERY`, `KIND_QUERY_RAW`, or `KIND_QUERY_UNCHANGED`.
- `timeline.stats` / `timeline.search` / `analysis.spectrum` / `events.query` — O(log N) stats, Zone-Map search, backend real FFT, and lifecycle events on the live hot ring or a `viewId`-scoped offline Run.
- `timeline.presets.{list,save,delete,rename,setActive,appendSignals,removeSignal}` — `.haltd/timeline-presets.json` preset management.
- `rtt.status` / `rtt.channels` / `rtt.signals` / `rtt.subscribe` / `rtt.unsubscribe` / `rtt.read` / `rtt.plot` / `rtt.unplot` — read-only RTT observation & plotting (paired clients also have `stream.send`).
- `export.csv` `{ "seriesIds": number[], "t0"?: i64, "t1"?: i64, "zoh"?: bool, "relativeTime"?: bool, "runDir"?: string, "seriesNames"?: string[], "path"?: string }` — exports CSV from the live hot ring or a sealed HLREC v3 Run.

### 5. Offline Bundles, Read-Only Operators, Controlled Tools & Pack Matrix
- `bundle.export` `{ "sourceRunDir": string, "outputDir"?: string, "previewOnly"?: bool, "elfAvailable"?: bool }` / `bundle.inspect` `{ "dir": string }` — exports or verifies a portable offline Bundle v1 (`executesCode: false`).
- `analyze.operator` `{ "artifactDir": string, "operator": string, "params"?: object, "cacheDir"?: string }` / `analyze.diff` `{ "baseDir": string, "targetDir": string, "source"?: string }` — runs read-only operators or run-to-run diffs without mutating raw Runs.
- `tool.manifest` / `tool.request` / `tool.decide` / `tool.step` / `tool.cancel` / `tool.finish` / `tool.processExit` — controlled Tool transaction lifecycle (when DAP owns control, approvals use paired WS `approval.decideTool`, termination uses `haltd/toolCancel` / `haltd/toolFinish`).
- `pack.matrix` `{}` / `pack.validate` `{ "manifestPath": string, "packRoot"?: string }` — returns the 6×5 backend verification matrix or validates a declarative Chip Pack manifest (rejects `.FLM` executables).

### 6. Probe-Free Live Sources & Unified Plugin Host (`source.*` / `timeline.push` / `plugin.*`)
- `source.register` `{ "kind"?: "scalar"|"bytes", "name": string, "role"?: "source"|"derived", "channel"?: u32, "sourceGroup"?: string, "nodeId"?: string, "group"?: string, "color"?: string, "unit"?: string, "timeQuality"?: object, "ownerId"?: string }` — dynamically registers a probe-free scalar series or external byte channel (channel `>= 16`; auto-allocates from `100` when omitted).
- `source.unregister` `{ "seriesId"?: u32, "channel"?: u32, "ownerId"?: string }` / `source.list` `{}` — unregisters or enumerates external series, external byte channels, and independent `seriesRevision` / `overlayRevision` counters.
- `timeline.push` `{ "seriesId"?: u32, "name"?: string, "role"?: "source"|"derived", "timeMode"?: "relative"|"hostNs", "samples"?: [[tNs, val|null|"missing"]] | [{tNs, value}], "tNs"?: i64[], "values"?: (f64|null)[], "sourceSeqStart"?: u64 }` — injects live scalar samples (`role: "source"` fans out to `Tsdb` + active `HLREC v3` Runs; `role: "derived"` never enters raw `HLREC v3`).
- `source.pushBytes` accepts external bytes, optional `byteOffset` and `hostCaptureNs` as integers or decimal strings, and `clockEpoch` in the u32 range. `source.readBytes` reads RTT or external channels. Send `channel`, optional `limit` and the last `nextOffset` as `sinceOffset` plus `streamGeneration`. Byte offsets, chunk timestamps and external generations are decimal strings in replies. Flush partial decodes on `reset: true`, the first RESET frame after re-registration, or any offset gap.
- With `run.start` and `attachLive: true`, only raw sources enter recording queues. Derived tracks stay in memory. JSON pushes (`timeline.push`, `source.pushBytes`) report `recording` as `inactive`, `queued` or `dropped`. This replaces `runPersisted`. Never resend accepted data on a recording drop. Check the sealed `run.stop` summary for `bytesPersisted`, `bytesDropped` and `byteGaps`. Map the Run channel to the producer through `stream.origin`, `physicalChannel` and `generation`.
- `source.subscribeBytes` / `source.unsubscribeBytes` — **WebSocket only**: subscribes to RTT or external byte channels pushed as `KIND_BYTES (8)` binary frames.

Before binary upload, send `source.register` with `_pluginToken` on the same WebSocket and wait for success. Upload only to your own series or channels. Reconnect to switch plugin identities.

- `source.derivedOverlays` `{ "operatorId"?: string, "sinceSeq"?: u64 }` — returns bounded live operator `Span`/`Table`/`DiagnosticCard` overlays (`revision`, `seriesRevision`, `originNs`, relative `tRelNs`/`startRelNs`/`endRelNs`, `tentative`, `lateArrivals`, `subscriberSkipped`).
- `plugin.list` `{ "workspace"?: string, "dir"?: string }` / `plugin.status` `{ "workspace"?: string }` — discovers and summarizes `haltd-plugin.yaml` plugins (`trustDigest`, `trusted`, `runState`, `heartbeatCount`, `lastHeartbeatAgeMs`, `liveOperator`, `uiUrl`, `uiAllowedRpcs`, plus trusted `uiExtensionUrl` / `uiStyleUrls`).
- `plugin.heartbeat` `{ "_pluginToken": string, "timeoutMs"?: u64 }` — reports plugin liveness and refreshes activity (optionally arming a per-plugin heartbeat watchdog timeout).
- `plugin.enable` `{ "id": string, "workspace"?: string, "dir"?: string, "trust"?: bool, "daemonUrl"?: string, ... }` / `plugin.disable` `{ "id": string }` — starts/stops supervised `source`/`tool` processes or live `operator` plugins with `blake3` workspace trust pinning.
- `plugin.attachLive` `{ "builtin"?: string, "manifestPath"?: string, "operatorId"?: string, "config"?: object, "fromStart"?: bool, "timeoutMs"?: u64, "alignSignal"?: string, "decodedWaveform"?: string, "toleranceNs"?: i64, "watermarkNs"?: i64, "threshold"?: f64 }` / `plugin.detachLive` `{ "operatorId": string }` — attaches/detaches built-in Rust or trusted local operators onto live streams (with optional 2-stage watermark + backward AsOf alignment).

> **Plugin token & UI RPC gate**: requests supplying `"_pluginToken"` bind plugin identity, granted permissions (`read`, `subscribe`, `push`, `pushDerived`, `control`, `flash`, `lease`), and `ownerId` (ignoring any caller-spoofed owner); sandboxed iframe requests supplying `"_uiPluginId"` are independently verified server-side for enabled state, workspace trust digest, and the intersection of the host read-only allowlist and `ui.allowedRpcs`. See **[plugins.en.md](plugins.en.md)**.

---

## Paired workbench (WebSocket only)

Follow the [workbench guide](webui.en.md) to pass `webControl: true` and receive a one-use link through standard DAP `output`. The browser consumes the `operator` fragment and removes it immediately. An embedded host can instead generate 32 random bytes per launch/attach and pass their 64 hex digits as `webControl`. This credential allows several host views to pair. Keep it in memory, redact diagnostics and deliver it only to the intended workbench origin. Never save a key in a project.

On `/ws`, call `operator.pair` with `{ "key": "<temporary credential>" }`. Include the returned `sessionId`, `generation` and `firmwareDigest` unchanged in every operation on that socket. The table lists additional fields. Controller replacement and reload invalidate the previous binding. HTTP, plugin identities and sockets copying only the stamp are denied.

| Method | Parameters | Result |
|---|---|---|
| `debug.status` | optional `knownStopId` | Returns `stopId` as a string, `pc` as hex (both null while running), and `decoder`. A matching stop returns only `unchanged: true` |
| `debug.step` | `stopId`, `kind` = `into`, `over` or `out` | One instruction-level request. Check status for completion. Never replay a timed-out request |
| `disassembly.window` | `source` = `elf` or `target`, `memoryReference`, `instructionCount` (1–256), optional byte `offset` and `instructionOffset` | Needs an enabled decoder. Target reads require the current halted `stopId`. Returns `source`, `stopId` and DAP-style `instructions` |
| `disassembly.window` | `source: "snapshot"`, even Flash `memoryReference`, `instructionCount` 1–64, omit `stopId` and `instructionOffset` | Running only, manual read up to 256 B with a live-read probe and enabled decoder. Returns `instructions`, decimal strings `snapshotId`, `capturedNs`, `durationNs` and `atomic: false` |
| `stream.send` | `source: "rtt"`, `channel`, `bytes` or `bytesBase64` | Paired RTT downlink only. Supply one byte array or standard Base64 payload of 1–4096 decoded bytes. Check `written` for short writes. Never retry automatically |
| `param.tune` | `symbol`, `value` | Resolves a fixed RAM scalar from the current ELF. The broker removes the exact-value grant after each edit. Check for `param_confirmed` and read back separately |
| `control.execute` | `intent` of `halt`, `go` or `reset`, optional `halt` for reset | Returns `control_executed` on success. Cannot approve another client's tickets |
| `svd.list` | None | Peripheral directory without register I/O |
| `svd.read` | `peripheral`, optional register name in `force` | Returns registers and fields. Skip side-effect reads by default. Supply a specific name only after user confirmation |

Never replay operations automatically on busy, disconnect, timeout or partial write. Live edits can race firmware updates. A 64-bit write on a 32-bit MCU may be non-atomic. CLI and unpaired clients retain the existing approval flow.

## Authenticated DAP Custom Requests

Handled exclusively on the DAP channel (`127.0.0.1:47211` / `haltd dap`), never spoofable from data-channel clients:
- `haltd/brokerStatus` (event: `haltd/controlSynced`; approvals use paired WS `approval.decideControl` / `approval.grantParam` / `approval.decideTool` / `approval.decideAction` or CLI-owner `control.decide` / `param.grant` / `tool.decide`; `flash`/`break_at`/`read.fault`/`read.tasks`/`read.stackDump` use `action.request` / `action.status` tickets; message history uses `broker.messages`)
- `haltd/runStart`, `haltd/runPin`, `haltd/runStop`
- `haltd/toolCancel`, `haltd/toolFinish`
- Debug helpers: `haltd/reload`, `haltd/faultInfo`, `haltd/rtosTasks`, `haltd/cycleCounter`, `haltd/peripherals`, `haltd/peripheralRead`, `haltd/peripheralWrite`, `haltd/reloadSvd`, `haltd/watchpoint`

---

## WebSocket Binary Frames

All multi-byte fields are **little-endian**. `VERSION = 2`.

| `kind` (byte 0) | Name | Origin | Payload Layout (after `[u8 kind, u8 ver=2]`) |
|---|---|---|---|
| `1` | `KIND_SAMPLES` | `frames.rs` / `ws.rs` | `u16 blocks`, `u32 seq` (8 B aligned); per block: `u32 series_id`, `u32 count`, `i64 first_t_ns`, `u32 dropped`, `u32 flags` (`bit0=ABSOLUTE_TIME`, `bit1=DERIVED`; 24 B aligned), `i64 t_ns[count]`, `f64 values[count]`; **bidirectional** (server push & client→server WS binary ingest) |
| `2` | `KIND_RTT` | `ws.rs` | `u8 count (=1)`, `u8 reserved (=0)`, `u8 channel`, `u32 len`, `u8 bytes[len]` |
| `3` | `KIND_EVENT` | `ws.rs` | `u16 count (=1)`, `i64 t_ns`, `u16 event_kind (1=Halted,2=Resumed,3=Reset,4=Reload,5=SamplingChanged,6=Fault,7=Disconnected)`, `u16 json_len`, `u8 detail_json[json_len]` |
| `4` | `KIND_QUERY` | `wire.rs` | `u16 n_series`, `u32 request_id`, `u32 width`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`; per series: `u32 id`, `u32 reserved`, `f64 min[width]`, `f64 max[width]` |
| `5` | `KIND_QUERY_RAW` | `wire.rs` | `u16 n_series`, `u32 request_id`, `u32 n_pts`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`, `f64 times_sec[n_pts]`; per series: `u32 id`, `u32 has_data (0\|1)`, `f64 values[has_data ? n_pts : 0]` |
| `6` | `KIND_QUERY_UNCHANGED` | `wire.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 revision`, `u32 reserved (=0)` |
| `7` | `KIND_SPECTRUM` | `analysis.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 series_id`, `u32 bins`, `u32 flags`, `u16 n_harm`, `u16 n_avg`, `f64 df_hz`, `f64 fs_hz`, `f64 f0_hz`, `f32 f0_amp`, `f32 thd` (56 B aligned); `f64 harm_hz[n_harm]`, `f32 harm_amp[n_harm]`, `u16 harm_order[n_harm]`, 0..7 B pad to 8 B, `f32 amp[bins]` |
| `8` | `KIND_BYTES` | `frames.rs` / `ws.rs` | `u16 flags` (`bit0=ABSOLUTE_TIME`, `bit1=READ_BOUNDARY`, `bit2=RESET`), `u32 channel`, `u64 byte_offset`, `i64 t_ns`, `u32 clock_epoch`, `u32 len` (32 B aligned), `u8 payload[len]`; **bidirectional** (client→server WS binary ingest & `source.subscribeBytes` push; Python zero-copy codec in `sdk/python/haltd_operator/wire.py`) |

Text notifications on `/ws`:
- `{"jsonrpc":"2.0","method":"session.disconnected","params":{ "reason": string }}` pushed when the probe detaches unexpectedly and hardware authority is retired.

---

## Stdlib Python Example (`POST /api/rpc`)

```python
import json
import urllib.request

def rpc(method: str, params: dict | None = None, port: int = 47210) -> dict:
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
    status = rpc("session.status")
    binding = status["broker"]
    print(json.dumps(rpc("read.ram", {**binding, "symbol": "uwTick"}), indent=2))
```

---

## Third-Party IDE / Editor Integration Guide

All core logic lives inside the Haltd daemon, standard DAP adapter, and `--json` CLI rather than VS Code private APIs:

1. **Client-agnostic config**: store team settings in `.haltd/project.yaml` and personal probe overrides in `.haltd/local.yaml` (or bootstrap via `haltd project init`).
2. **Standard DAP**: spawn `haltd dap` (stdio bridge to local port `47211`, automatically ensuring the v2 daemon is running). Pass the workspace directory on `launch`/`attach` to inherit `.haltd/project.yaml`.
3. **Live data & offline inspection**: call `broker.status`, `read.ram`, `plan.*`, `run.*`, `rtt.*`, `target.describe`, and `symbols.memoryMap` over `ws://127.0.0.1:47210/ws` or `POST /api/rpc`, or run offline `haltd project --json`, `haltd symbols --map --json`, `haltd analyze`, and `haltd compat`.
4. **Embeddable WebUI**: open `http://127.0.0.1:47210/timeline?lang=en&theme=dark`, `/rtt`, `/watch`, and `/info` in any browser or embedded WebView.

### `workbench.add`

Enable this optional local editor action by passing `workspaceFolder`, `webControl: true` and `workbenchActions: true` on DAP launch or attach. Once the browser pairs, the daemon writes `workbench-<httpPort>.json` under the user cache returned by `paths.info`. Check `workspace` against the editor root. Keep the short-lived `ticket` out of logs and command arguments. It cannot authorize `operator.pair` or debug operations.

Send `workbench.add` to the loopback HTTP RPC with `ticket`, `view` (`watch` or `timeline`) and the extracted `expr` (1–4096 UTF-8 bytes). The paired socket receives the same method with `binding`, `view` and `expr`. A `queued: true` reply confirms delivery to the socket queue. Check the workbench for expression errors. Disconnect, reattach and reload invalidate the ticket.
