# Haltd v2 Plugin & Extensibility Guide

> [中文](plugins.md) | **English**

Haltd v2 provides an **architecture-neutral** (plugins declare supported architectures, the current debug engine supports Cortex-M), **process-isolated**, and **live + offline isomorphic** plugin ecosystem. Without modifying the Haltd kernel or WebUI source, you can stream probe-free live data from simulators/CAN/UART, write read-only decoders that run identically live and offline, build controlled hardware tools, or drop in custom MCU packs and overlays.

---

See the [extension case studies](extension-cases.md) for the migration history and regressions behind FFT, disassembly, and Live Watch.

## 1. Five Plugin Roles & Capability Boundaries

Every plugin directory contains a unified `haltd-plugin.yaml` manifest (`schemaVersion: 1`). Roles are enforced at manifest load time (`crates/operator/src/plugin.rs`) and runtime (`PluginSupervisor`):

| Role (`role`) | Purpose & Examples | Allowed Permissions (`permissions`) | Can Halt Target (`haltsTarget`) | Persists to Raw `HLREC v3` |
|---|---|---|---|---|
| **`source`** | Probe-free external data producers (HIL simulators, CAN adapters, UART, external DAQ) | `read`, `push` | No | **Yes** (registered as `role: "source"`, queued for live recording) |
| **`operator`** | Read-only decoders & analyzers (CAN/FOC decoding, anomaly spans, live metrics) | `read`, `subscribe`, `pushDerived` | No | **Never** (writes only to hot derived ring & bounded UI overlays) |
| **`tool`** | Controlled stateful hardware tools (bounded parameter sweeps, calibration, loaders) | All (incl. `control`, `flash`, `lease`) | Optional `true` | Gated by `ControlBroker` / `BrokerPhase::ToolTransaction` |
| **`decoder`** | On-demand instruction decoding from a bounded snapshot | None | No | No |
| **`pack`** | Zero-code declarative data packs (MCU memory maps, overlays, SVDs, visualizer rules) | None (passive data; `entry`/`runtime` forbidden) | No | Executes no code (`.FLM` executables are rejected) |

---

The [optional Thumb decoder](../optional-plugins/thumb) requires Python 3 and `arm-none-eabi-objdump` on PATH. Run `haltd plugin test optional-plugins/thumb --json`. Enable the trusted directory in the workbench plugin manager before DAP initialization. For offline inspection use `haltd plugin disassemble optional-plugins/thumb --elf build/firmware.elf --address 0x08000000 --count 32` with a known instruction address. The provider executes as the current OS user. The paired workbench can also request one running Flash snapshot at an explicit address. See the [WS contract](ws-protocol.en.md).

## 2. 60-Second Quickstart (Zero-Hardware Scaffold & Self-Test)

Create, discover, and test a plugin completely offline without any physical probe:

```bash
# 1. Scaffold a plugin (role: source | operator | tool | pack; lang: python | rust)
haltd plugin init .haltd/plugins/my_can_op --role operator --lang python --id com.acme.can-op

# 2. Discover and validate user & workspace manifests plus blake3 trust digests
haltd plugin list --json

# 3. Zero-hardware self-test: schema/permissions, batchSize=1, 7, 4096 invariance, and streaming fixture output parity
haltd plugin test .haltd/plugins/my_can_op --json

# 4. Replay a real sealed HLREC v3 Run for offline regression testing
haltd plugin test .haltd/plugins/my_can_op --run .haltd/runs/<run_id> --json
```

> **Python naming tip**: never name your entry script `operator.py` (it shadows Python's stdlib `operator` module when `json` imports `collections`). `haltd plugin init` generates `main.py` by default.

---

## 3. Unified Manifest (`haltd-plugin.yaml`) & Trust Model

### 3.1 Full Manifest Example

```yaml
schemaVersion: 1
id: com.acme.can-decoder
name: ACME CAN-over-RTT Decoder
version: 0.1.0
role: operator
archs: ["any"]               # Architecture-neutral; or e.g. ["arm-cortex-m", "riscv32", "riscv64"]
description: Decode CAN frames into torque waveform, table, anomaly spans, and diagnostic card.
entry: main.py               # .py auto-resolves to PythonSubprocess; others to CommandSubprocess
permissions:
  - read
  - subscribe
  - pushDerived
haltsTarget: false
inputs:
  - kind: byteStream         # Generic byte stream (omit channel to dynamically bind RTT 0..15 or UART/CAN 16+ at attach time)
  - kind: rawRtt
    channel: 20              # Or statically bind one channel (0..15 = hardware RTT; >= 16 = external bytes)
  - kind: scalarTrack
    name: sim.iq
outputs:
  - kind: waveform
    id: can.torque_nm
  - kind: table
    id: can.frames
  - kind: span
    id: can.anomalies
  - kind: diagnosticCard
    id: can.summary
knowledgeVersion: v1
ui:                          # Optional custom UI panel, theme stylesheets, and ES-module frontend extension
  title: CAN Bus Inspector
  entry: ui                  # Relative directory (served at /plugins/<id>/ui/index.html) or HTML file (optional when only extension/styles are provided)
  slot: drawer               # dialog (default) | drawer (docked Timeline inspector tab) | panel
  extension: ext.mjs         # Optional (trusted plugins only): ES Module imported into host workbench (UiExtensionRegistry)
  styles:                    # Optional (trusted plugins only): CSS stylesheets injected into host workbench (themes/wallpapers)
    - theme.css
  allowedRpcs:
    - timeline.list
    - timeline.query
    - analysis.spectrum
    - source.list
    - source.derivedOverlays
```

Backward compatibility: legacy `*.manifest.json` operator manifests are upgraded automatically by `PluginManifest::load`.

### 3.2 Discovery Paths & Workspace Trust Pinning

`PluginSupervisor` scans for `<root>/<plugin>/haltd-plugin.yaml` (or `<root>/haltd-plugin.yaml`) across:
1. **User plugins** (`origin: "user"`, trusted by default): `~/.config/haltd/plugins/` (`%USERPROFILE%\.config\haltd\plugins\` on Windows)
2. **Workspace plugins** (`origin: "workspace"`, **untrusted by default**): `<workspace>/.haltd/plugins/`
3. **Explicit directories** (`origin: "explicit"`): supplied via `dir` in `plugin.list` / `plugin.enable` or `haltd plugin list --dir`

**Security invariants**:
- Workspace plugins committed to Git **never auto-execute** and never expose an executable `uiUrl`. Enabling one requires explicit `trust: true` on `plugin.enable`, pinning approval to the `blake3` digest (`trustDigest`) of the manifest, entry artifact, and recursive `ui` directory. Any subsequent file edit invalidates the digest and blocks both execution and UI serving until re-approved.
- Managed child processes (`source` / `tool`) run with scrubbed sensitive variables (`HALTD_DLL` and `HALTD_ALLOW_WRITE` removed) and receive:
  - `HALTD_DAEMON_URL` (e.g. `http://127.0.0.1:47210`)
  - `HALTD_PLUGIN_TOKEN` (per-plugin random bearer token; binds plugin identity and `ownerId` across both JSON-RPC and WebSocket binary uploads)
  - `HALTD_PLUGIN_ID`, `HALTD_PLUGIN_ROLE`, `PYTHONDONTWRITEBYTECODE=1`
- Heartbeat supervision, crash isolation & cleanup: plugins can report liveness via `plugin.heartbeat` (with optional `heartbeatTimeoutMs` config or per-heartbeat `timeoutMs` watchdog; any authenticated RPC also refreshes activity). Crashed child processes restart with exponential backoff (max 3 restarts) and automatically clean up all owned external series, byte channels, and UI overlays on every exit. `ControlBroker` tool transactions are bound to the owning process instance ID so only the owning tool's exit or disable tears down its transaction and latches `RecoveryRequired` when target mutation occurred.

---

## 4. Building a `source` Plugin (Probe-Free Live Data Injection)

`source` plugins inject live scalar waveforms and raw byte streams from simulators, CAN adapters, or UART bridges straight into Haltd's real-time oscilloscope, FFT, and `HLREC v3` recorder without touching `ProbeActor`.

### 4.1 JSON-RPC Path (Quick Scripting & Medium Rates)

1. Register a scalar series or raw byte channel (`sourceGroup` / `nodeId` is logical namespace metadata only—it never implies cross-board hardware clock synchronization):
   ```json
   {
     "method": "source.register",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "kind": "scalar",
       "name": "sim.iq",
       "role": "source",
       "sourceGroup": "motor-bench",
       "unit": "A",
       "timeQuality": "hostCaptureOnly"
     }
   }
   ```
   Register an external byte channel (channel `>= 16`; omitted `channel` auto-allocates starting at `100`):
   ```json
   {
     "method": "source.register",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "kind": "bytes",
       "channel": 20,
       "name": "can0.raw",
       "role": "source",
       "sourceGroup": "can0"
     }
   }
   ```
2. Push scalar samples (`timeline.push`, accepting `[tNs, value]` pairs, `{tNs, value}` objects, or parallel `tNs`/`values` arrays; use `null` or `"missing"` for missing points):
   ```json
   {
     "method": "timeline.push",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "seriesId": 1,
       "timeMode": "relative",
       "samples": [[10000000, 1.25], [20000000, null], [30000000, 2.5]]
     }
   }
   ```
3. Push raw bytes (`source.pushBytes`, accepting `bytes` array or `bytesBase64`):
   ```json
   {
     "method": "source.pushBytes",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "channel": 20,
       "bytesBase64": "qlUBAgAAAAIEZwAAAADr",
       "timeMode": "relative",
       "hostCaptureNs": 21000000,
       "readBoundary": true
     }
   }
   ```

### 4.2 High-Throughput 8B-Aligned Binary WebSocket Frames (Zero JSON/Base64 Overhead)

Each scalar series accepts up to 1,000,000 samples per second and each byte channel accepts up to 16 MiB per second; in addition, per-owner quotas and sustained rate budgets apply (at most 64 scalar series and 8 byte channels per `ownerId`, and at most 2,000,000 samples/s and 32 MiB/s per owner), each allowing a one-second burst. Excess batches are rejected without advancing sequence numbers or offsets.

Before binary upload, send `source.register` with `_pluginToken` on the same WebSocket and wait for success. Upload only to your own series or channels. Reconnect to switch plugin identities.

High-rate sources can send 8-byte-aligned binary frames (`KIND_SAMPLES = 1`, `KIND_BYTES = 8`) directly over `ws://127.0.0.1:47210/ws` (layout in [ws-protocol.en.md](ws-protocol.en.md)). Python plugins can use the stdlib zero-copy `memoryview` codec in [`sdk/python/haltd_operator/wire.py`](../sdk/python/haltd_operator/wire.py):

```python
from haltd_operator.wire import (
    BYTES_FLAG_READ_BOUNDARY,
    encode_bytes_frame,
    encode_samples_frame,
    decode_samples_frame,
)

pkt = encode_samples_frame(
    seq=1,
    blocks=[(series_id, [10_000_000, 11_000_000], [1.25, 1.50], 0, 0)],
)

raw_pkt = encode_bytes_frame(
    channel=20,
    byte_offset=0,
    t_ns=12_000_000,
    payload=b"\xAA\x55\x01\x02",
    flags=BYTES_FLAG_READ_BOUNDARY,
)

# Zero-copy unpack (memoryview slices wrap cleanly with np.asarray(block.values))
decoded = decode_samples_frame(pkt)
```

> With `run.start` and `attachLive: true`, only raw sources enter recording queues. Derived tracks stay in memory. JSON pushes (`timeline.push`, `source.pushBytes`) report `recording` as `inactive`, `queued` or `dropped`. This replaces `runPersisted`. Never resend accepted data on a recording drop. Check the sealed `run.stop` summary for `bytesPersisted`, `bytesDropped` and `byteGaps`. Map the Run channel to the producer through `stream.origin`, `physicalChannel` and `generation`.

---

## 5. Building an `operator` Plugin (Live === Replay Isomorphism)

A single Python `ReadOnlyOperator` subclass (see [`sdk/python/examples/can_decoder.py`](../sdk/python/examples/can_decoder.py)) runs identically on both paths:
- **Offline batch**: `haltd analyze run-operator` / `analyze.operator` RPC over sealed `HLREC v3` Runs or Bundles (backed by `blake3` `SidecarCache`).
- **Live streaming**: `plugin.enable` / `plugin.attachLive` RPC via non-blocking cursors over `Tsdb`, `Rtt`, and external byte channels, using `StreamingOperatorSession` (`batchDone` barrier) to push derived waveforms back to `Tsdb` and `Span`/`Table`/`DiagnosticCard` outputs into bounded memory overlays.

### 5.1 Minimal Python Operator

```python
#!/usr/bin/env python3
from typing import Sequence
from haltd_operator import (
    DerivedSink, GapEvent, InitContext, InputEvent,
    ReadOnlyOperator, SampleEvent, TIME_QUALITY_HOST_ONLY, run_operator,
)

class TorqueThresholdOp(ReadOnlyOperator):
    def __init__(self) -> None:
        self._limit = 10.0

    def on_init(self, ctx: InitContext) -> None:
        self._limit = float(ctx.config.get("limit", 10.0))

    def process_batch(self, events: Sequence[InputEvent], sink: DerivedSink) -> None:
        for ev in events:
            if isinstance(ev, SampleEvent) and ev.value is not None:
                sink.emit_point("derived.abs_val", "Abs Value", "A", ev.host_capture_ns, abs(ev.value), ev.clock_epoch)
                if abs(ev.value) > self._limit:
                    sink.emit_span(
                        span_id=f"over.{ev.source_seq}",
                        track="derived.alerts",
                        start_ns=ev.host_capture_ns,
                        end_ns=ev.host_capture_ns + 1_000_000,
                        label=f"Over {self._limit}",
                        severity="error",
                        time_quality=TIME_QUALITY_HOST_ONLY,
                        detail=f"value={ev.value:.2f}",
                    )
            elif isinstance(ev, GapEvent):
                # Always reset partial frame/stream state across gaps.
                pass

    def on_finish(self, sink: DerivedSink) -> None:
        sink.emit_diagnostic(
            card_id="summary",
            title="Threshold Monitor",
            severity="info",
            summary=f"Threshold={self._limit}",
            note="Read-only diagnostic summary",
        )

if __name__ == "__main__":
    run_operator(TorqueThresholdOp())
```

### 5.2 Dynamic Channel Binding, ELF Context Injection & Reference Plugins

Attach any discovered operator dynamically to any RTT (`0..15`) or external UART/CAN (`16+`) byte channel via `plugin.attachLive` (`pluginId` + `channel`). The host automatically injects `init.context` (`elfPath`, `firmwareDigest`, `workspace`) for symbol-assisted decoders such as `defmt`, and optionally supports 2-stage live alignment (`LiveWatermarkAligner` + `asof_backward`):

```json
{
  "method": "plugin.attachLive",
  "params": {
    "pluginId": "haltd.parser.printf",
    "channel": 100,
    "fromStart": true
  }
}
```

- **Pre-decoder RTT Raw Byte Tap & `type: raw`**: `.haltd/rtt.yaml` supports `type: raw` (zero text/struct overhead). All active RTT up-channels capture raw reads with probe-thread timestamps *before* built-in decoding, feeding live operators, `HLREC v3` Runs, and `KIND_BYTES` subscribers identically to external UART/CAN channels.
- **Incremental Log Streaming & Unified `/rtt` Console**: `source.derivedOverlays` accepts `sinceSeq` to stream only newly appended table rows. The `/rtt` page unifies hardware RTT channels and external byte streams (e.g. UART1) with a per-channel parser switcher and Plugins Manager modal.
- **Shipped Reference Plugins ([`plugins/`](../plugins/))**:
  - `plugins/uart-serial` (`haltd.source.uart-serial`, `role: source`): zero-dependency Linux `termios` serial bridge for non-debug UART/VCOM ports (e.g. J-Link `/dev/ttyACM0`).
  - `plugins/printf-parser` (`haltd.parser.printf`, `role: operator`): raw `printf`/ANSI log parser with level detection, error spans, and optional `key=value` waveform extraction.
  - `plugins/defmt-parser` (`haltd.parser.defmt`, `role: operator`): chunk-invariant `rzCOBS` framer consuming kernel-injected `elfPath` (`defmt-print` or `config.defmtTable`).
  - `plugins/custom-proto-parser` (`haltd.parser.custom-proto`, `role: operator`): framed binary protocol (`0xAA 0x55 | type | seq | len | payload | crc8`) emitting simultaneous logs (`/rtt`), waveforms/FFT (`/timeline`), and alert spans.

> **Honest live provenance**: live overlays compute `tentative` honestly (`true` only when `lateArrivals`, `subscriberSkipped`, source restart gaps, or unfinalized watermark events occur; `false` when the stream is intact); re-running offline over a sealed `HLREC v3` Run yields deterministic `Recompute` outputs. Any operator emitting illegal control messages (e.g. `writeMem`), timing out, or violating output amplification limits is terminated and isolated immediately without impacting `ProbeActor`, sampling, or active Runs.

### 5.3 Zero-Frontend Main Timeline Integration (4 Native Views)

All 4 generic view kinds render directly on the main WebUI Timeline (`/timeline`) with bidirectional cursor sync:
1. **`Waveform`**: mounts directly into main `CanvasPlot` tracks (zoom, cursors, FFT, drag grouping).
2. **`Span`**: paints severity-colored translucent intervals and badges directly on Timeline tracks.
3. **`Table`**: renders in the bottom **`Derived`** drawer, auto-highlighting the row nearest the global sample cursor and jumping the Timeline on row click.
4. **`DiagnosticCard`**: strictly read-only summary cards with provenance, cache/tentative badges, and metrics.

---

## 6. Authoring Zero-Code `pack` Plugins (External Chips & Overlays)

Add custom MCU families and debug overlays with zero Rust code changes by placing YAML files in any of:
- `HALTD_PACKS_DIR` environment variable
- User directories: `~/.config/haltd/devices/` or `~/.config/haltd/packs/<pack-name>/`
- Workspace directories: `<workspace>/.haltd/devices/` or `<workspace>/.haltd/packs/<pack-name>/`

`TargetRegistry::for_workspace` and `target.describe` automatically load external `targets/*.yaml` and `overlays/*.yaml` (external overlays override built-ins of the same family and match chips via longest `matchPrefixes`):

```text
.haltd/packs/gd32e23x/
  haltd-plugin.yaml          # role: pack, archs: ["arm-cortex-m"] (optional for plugin.list)
  targets/
    gd32e23x.yaml            # probe-rs ChipFamily YAML (memory map & flash metadata)
  overlays/
    gd32e23x.yaml            # TargetOverlay YAML
```

Example `overlays/gd32e23x.yaml` (identical schema to built-in [`devices/stm32f1.yaml`](../devices/stm32f1.yaml)):

```yaml
family: gd32e23x
arch: arm-cortex-m
matchPrefixes:
  - GD32E230
  - GD32E231
postConnect:
  - { name: DBG_CTL0, addr: 0x40015804, set: 0x00000007 }
freeze:
  fwdgt: { addr: 0x40015808, bit: 12 }
  tim0:  { addr: 0x40015808, bit: 10 }
```

Verify via `haltd devices --describe GD32E230C8 --json` (and validate declarative Chip Pack manifests with `haltd tool validate-pack <manifest.json> --json`, which checks `blake3` hashes and blocks `.FLM` executables). When an external `targets/*.yaml` defines `flash_algorithms`, attach/debug paths strip unconfirmed algorithms automatically so zero-code attach works safely; flashing requires reviewing `externalFlashAlgorithms` (`sourceOrigin` + `blake3`) from `target.describe` and explicitly confirming the digest via `target.confirmFlashAlgorithm`.

---

## 7. `tool` Plugins & Sandboxed Custom UI Escape Hatch

### 7.1 `tool` Plugins (Controlled Hardware Transactions)

`tool` plugins perform stateful hardware operations strictly through `ControlBroker` (`tool.request` → paired WebUI approval `approval.decideTool` → `tool.step` → `tool.finish` / `tool.cancel`). Unexpected child exits trigger `on_tool_process_exit` and latch `RecoveryRequired`.

### 7.2 Sandboxed Custom UI (`sandbox` iframe & Bridge v2)

In the unified SPA workbench, the built-in FFT Spectrum Analyzer (`haltd.builtin.fft`) runs as a **zero-iframe native Preact bottom dock** (still toggleable via `plugin.disable`, and extensible via custom plugins). Third-party plugins can declare `ui.entry` to mount a sandboxed iframe panel:

- Served read-only at `GET /plugins/<id>/ui/*` with strict headers:
  - `Content-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'none'; img-src 'self' data:; frame-ancestors 'self' http://127.0.0.1:* http://localhost:* vscode-file: vscode-webview: https://*.vscode-cdn.net https://*.vscode-webview.net`
  - `X-Content-Type-Options: nosniff`
  - Canonical path validation blocking `..` traversal.
- Mounted via `<iframe sandbox="allow-scripts">` (**never `allow-same-origin`**). Bidirectional `postMessage` protocol (Bridge v2):
  - **Ready & Host Context**: iframe sends `{ type: "haltd:ready" }`; host pushes `{ type: "haltd:context", locale, themeKind, canvasTheme, cssVars, series, selectedSeriesId, viewRange, cursors, reason }` on init, zoom/pan, cursor changes, theme changes, and live ticks.
  - **Declarative Contributions (Bridge v2)**: iframe may send `{ type: "haltd:contribute", ... }` to register Command Palette commands, SelectionCapsule actions, context menu items, 60fps canvas annotations (`hline`/`vline`/`region`/`span`), and signal legend decorations (validated through `sanitizePluginContribution`).
  - **Whitelisted RPC**: iframe sends `{ id, method, params }`; both the host bridge and the daemon (verifying `_uiPluginId` server-side) enforce the intersection of the host read-only allowlist and `ui.allowedRpcs`, plus enabled/trusted-digest checks. Untrusted workspace plugins and non-read-only RPCs are always rejected.
  - **Timeline Navigation**: iframe may send `{ type: "haltd:action", action: "jumpToTime", tSec }` or `{ type: "haltd:action", action: "focusSpan", startSec, endSec }`.

### 7.3 Trusted Frontend Extensions (`ui.styles` & `ui.extension`)

[Image Export](../optional-plugins/image-export/README.md) (bundled in release `bin/plugins/image-export` and also installable standalone) reads a rendered Timeline or FFT frame through `ctx.ui.capturePlot` and saves the previewed PNG or GIF through `ctx.ui.saveImage`. The preview, photo watermarks, and encoders are part of the plugin installation. The workbench plugin manager can turn its UI on or off.

**Built-in SVD example**. See [svd.tsx](../webui/src/timeline/extensions/svd.tsx) for registration and disposal. It ships with the workbench and uses the host connection. External panels can use the Inspector extension point. The plugin RPC bridge grants no pairing keys or hardware calls. The `operator` plugin role denotes a data processor.


**Trusted** plugins (`origin: "user"` or workspace plugins explicitly approved via `trust: true` and pinned by `trustDigest`) may additionally declare:

- **`ui.styles`** (list of relative CSS paths, e.g. `["theme.css"]`): injected as `<link rel="stylesheet">` into the host SPA to customize design tokens (`--bg`, `--panel`, `--accent`), wallpapers, or typography.
- **`ui.extension`** (relative ES Module path, e.g. `ext.mjs`): dynamically imported with `trustDigest` cache-busting and initialized via `export function activate(ctx)` (returning an optional cleanup function or exporting `deactivate()`). Receives host-provided `ctx.preact` (`h`/`Fragment`/`hooks`/`signal`), `ctx.theme` (`setCssVars`/`setCanvasThemePatch`/`reset`), `ctx.ui`, `ctx.rpc`, and `ctx.registerExtension(...)` covering 10 extension points (`inspectorTabs`, `surfaces`, `commands`, `capsuleActions`, `contextMenuItems`, `toolbarActions`, `statusItems`, `canvasOverlays`, `annotations`, `signalDecorations`, also inspectable via `window.__HALTD_UI__`). Disabling the plugin or modifying files (changing `trustDigest`) automatically unloads styles, theme patches, and registered contributions.

### 7.4 High-throughput built-in UI example · Live Watch

Start with [surface registration](../webui/src/timeline/extensions/liveWatch.tsx). The extension uses the workbench connection and disposes subscriptions, observers and timers on unmount. External extensions remain subject to their RPC allowlist.

1. [WatchStore](../webui/src/views/liveWatch/watchStore.ts) tracks visible rows with one intersection observer. [WatchClient](../webui/src/watchClient.ts) groups due rows by deadline, skips expanded static parents and pauses polling while hidden.
2. Share a stable client ID and a single queue for interactions, restoration and polling. Respect the completion-based `minIntervalMs` returned by [live inspection](ws-protocol.en.md#live-inspect). Keep tree state, refresh rates and change detection in the extension.
3. [Catalog](../crates/catalog/src/pretty/live.rs) resolves common paths before rendering prefetched values. Only fixed locations survive across batches. The [broker](../crates/session/src/broker/reads.rs) validates individual and merged spans and charges actual bytes. Each dependency stage uses one P3 call. A running target can change between reads.
4. Check binding, row identity and revision before applying results. Publish changed rows together. Discard obsolete replies after edits, collapse or removal.

The [client tests](../webui/src/watchClient.test.ts) cover pacing and batching. The [ARM ELF and MockProbe integration test](../crates/server/tests/p0_07_reload.rs) combines 30 elements behind a pointer, 40 static scalars and an invalid symbol. Two P3 calls fetch the pointer and then two data blocks. Changing the pointer redirects the next refresh. The probe library controls USB packet boundaries.

---

## 8. Release & Safety Checklist

- [ ] `haltd plugin test <plugin_dir> --json` passes with `"ok": true` (manifest/permissions, `batchSize=1, 7, 4096` digest invariance, streaming fixture output parity).
- [ ] Stateful decoders flush partial buffers on `GapEvent`, `ResetEvent`, `ClockReanchorEvent`, and `BuildChangedEvent`.
- [ ] `operator` plugins request only `read`, `subscribe`, `pushDerived` and never attempt hardware writes or raw `HLREC v3` mutation.
- [ ] Manifests remain architecture-neutral (`archs: ["any"]` or explicit arch list) with 64-bit-clean addresses and no Cortex-M lock-in.
- [ ] Document `trustDigest` verification before enabling workspace plugins.
