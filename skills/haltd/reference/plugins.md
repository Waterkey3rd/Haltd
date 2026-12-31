# Haltd v2 Plugin & Live Source Development Guide (AI Agent Reference)

Use this reference when creating, debugging, testing, or attaching Haltd v2 plugins (`source`, `operator`, `tool`, `pack`, `decoder`), probe-free live data streams, or external MCU packs/overlays.

## 1. Choose the Right Plugin Role

| Goal | Role (`role`) | Allowed `permissions` | Execution & Safety Boundary |
|---|---|---|---|
| Stream external simulator, CAN box, UART, or HIL data into live Timeline / FFT / `HLREC v3` without a probe | `source` | `read`, `push` | Runs as supervised child or external client; `source` series enter bounded live recording queues |
| Decode raw RTT/CAN/UART bytes or compute derived waveforms, tables, anomaly spans, and diagnostic cards (live + offline identical) | `operator` | `read`, `subscribe`, `pushDerived` | Strictly read-only (`ReadOnlyOperator`); derived tracks **never** write into raw `HLREC v3` segments |
| Run bounded stateful hardware procedures (parameter sweeps, calibration) | `tool` | All (`control`, `flash`, `lease`, etc.); `haltsTarget` allowed | Gated by `ControlBroker` / `BrokerPhase::ToolTransaction`; crash latches `RecoveryRequired` |
| Decode a bounded instruction window | `decoder` | None | Pure `disassembly.v1` request and response. No probe or RPC token. |
| Add custom MCU memory maps or `DBGMCU` freeze overlays with zero code | `pack` | None (`entry`/`runtime` forbidden) | Passive YAML only; `.FLM` executables rejected |

## 2. Standard Closed-Loop Development Flow (`haltd plugin`)

Always develop and test offline first (no probe required):

```bash
# 1. Scaffold manifest + starter script (defaults: --role operator --lang python)
haltd plugin init .haltd/plugins/can_decoder --role operator --lang python --id com.acme.can-decoder --json

# 2. Discover & validate manifests + blake3 trust digests
haltd plugin list --json

# 3. Run built-in zero-hardware self-tests:
#    - manifest_schema_and_role_permissions
#    - offline_chunk_invariance_1_7_4096 (deterministic blake3 digest parity)
#    - live_streaming_fixture_parity (same fixture through both execution modes)
haltd plugin test .haltd/plugins/can_decoder --json

# 4. Optional: replay against a real sealed HLREC v3 Run
haltd plugin test .haltd/plugins/can_decoder --run .haltd/runs/<run_id> --json
```

**Critical pitfalls to avoid**:
- **Never name a Python entry file `operator.py`**: it shadows Python's stdlib `operator` module when `json` imports `collections`. Use `main.py` (default from `haltd plugin init`) or a descriptive name like `can_decoder.py`.
- **Flush parser state on discontinuity events**: in `ReadOnlyOperator.process_batch`, clear partial frame buffers on `GapEvent`, `ResetEvent`, `ClockReanchorEvent`, `BuildChangedEvent`, and `EndEvent`.
- **Keep manifests architecture-neutral**: default `archs: ["any"]`; never hardcode 32-bit address truncation or Cortex-M-only register fields so plugins stay compatible with future RISC-V targets.

## 3. Unified `haltd-plugin.yaml` Schema

```yaml
schemaVersion: 1
id: com.acme.can-decoder
name: ACME CAN Decoder
version: 0.1.0
role: operator               # source | operator | tool | pack
archs: ["any"]               # e.g. ["any"] or ["arm-cortex-m", "riscv32", "riscv64"]
description: Short summary.
entry: main.py               # .py -> PythonSubprocess; other -> CommandSubprocess
permissions: [read, subscribe, pushDerived]
haltsTarget: false           # true allowed ONLY for role: tool
inputs:
  - kind: byteStream         # Generic byte stream (bind dynamically via plugin.attachLive `channel`)
  - kind: rawRtt
    channel: 20              # Or static channel: 0..15 = HW RTT; >= 16 = external byte channel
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
# Optional custom UI panel, theme stylesheets, or trusted ES-module frontend extension:
# ui:
#   title: Custom View
#   entry: ui                # served read-only at /plugins/<id>/ui/ with CSP connect-src 'none' (optional if extension/styles only)
#   slot: drawer             # dialog (default) | drawer | panel
#   extension: ext.mjs       # trusted plugins only: ES Module loaded via import() into UiExtensionRegistry (10 extension points)
#   styles: [theme.css]      # trusted plugins only: CSS injected into host SPA workbench
#   allowedRpcs: [analysis.spectrum, timeline.query, timeline.list, source.list, source.derivedOverlays]
```

**Discovery roots & trust rules**:
- User plugins (`~/.config/haltd/plugins/`) are trusted by default.
- Workspace plugins (`<workspace>/.haltd/plugins/`) are **untrusted by default**; enabling requires explicit human approval (`plugin.enable` with `"trust": true`), pinned to `trustDigest` (`blake3` of manifest + entry file). Editing any file invalidates trust.
- Supervised `source` / `tool` processes receive `HALTD_DAEMON_URL`, `HALTD_PLUGIN_TOKEN`, `HALTD_PLUGIN_ID`, `HALTD_PLUGIN_ROLE` (with `HALTD_DLL` and `HALTD_ALLOW_WRITE` stripped) and must pass `"_pluginToken": os.environ["HALTD_PLUGIN_TOKEN"]` in every RPC `params` object.

## 4. Probe-Free Live Data Injection (`source.*` & Binary WS)

Use `haltd rpc` or direct HTTP `POST /api/rpc` / WS `ws://127.0.0.1:47210/ws` to inject live signals without hardware:

```bash
# Register an external scalar source (eligible for live Timeline, FFT, and HLREC v3 Runs)
haltd rpc source.register '{"kind":"scalar","name":"sim.iq","role":"source","sourceGroup":"sim","unit":"A"}' --json

# Push scalar samples (null / "missing" explicitly records missing points)
haltd rpc timeline.push '{"name":"sim.iq","role":"source","timeMode":"relative","samples":[[10000000,5.0],[20000000,18.5]]}' --json

# Register & push an external raw byte channel (channel >= 16; auto-allocates >= 100 if omitted)
haltd rpc source.register '{"kind":"bytes","channel":20,"name":"can0.raw","role":"source"}' --json
haltd rpc source.pushBytes '{"channel":20,"bytes":[170,85,1,2,0,0,2,94,1,250],"timeMode":"relative","hostCaptureNs":21000000}' --json

# Inspect active sources and live derived overlays
haltd rpc source.list '{}' --json
haltd rpc source.derivedOverlays '{}' --json
```

For high-throughput Python streams, send 8B-aligned binary frames (`KIND_SAMPLES = 1`, `KIND_BYTES = 8`) directly over `/ws` using stdlib zero-copy `memoryview` helpers in `sdk/python/haltd_operator/wire.py` (`encode_samples_frame`, `decode_samples_frame`, `encode_bytes_frame`, `decode_bytes_frame`).

## 5. Attaching Live Operators & 4 Native Timeline Views

Attach a built-in Rust or trusted local `haltd-plugin.yaml` operator to live streams (with optional 2-stage live alignment via `LiveWatermarkAligner` + backward `asof_backward`):

```bash
# Discover plugins on daemon
haltd rpc plugin.list '{"workspace":"."}' --json

# Enable a workspace plugin after inspecting its trustDigest
haltd rpc plugin.enable '{"id":"com.acme.can-decoder","workspace":".","trust":true,"fromStart":true}' --json

# Attach a discovered byte-stream parser dynamically to RTT (0..15) or external UART/CAN (16+)
# (`init.context.elfPath` is injected automatically from the active session for `defmt` decoders)
haltd rpc plugin.attachLive '{"pluginId":"haltd.parser.printf","channel":100,"fromStart":true}' --json

# Incrementally stream newly decoded log rows without retransferring full history
haltd rpc source.derivedOverlays '{"operatorId":"haltd.parser.printf@ch100","sinceSeq":0}' --json

# Or attach directly with live 2-stage reference alignment (decoded CAN torque aligned to sim.iq)
haltd rpc plugin.attachLive '{
  "manifestPath": ".haltd/plugins/can_decoder/haltd-plugin.yaml",
  "operatorId": "com.acme.can-live",
  "fromStart": true,
  "alignSignal": "sim.iq",
  "decodedWaveform": "can.torque_nm",
  "toleranceNs": 5000000,
  "watermarkNs": 20000000,
  "threshold": 10.0
}' --json

# Detach / disable cleanly (removes owned derived series and overlays)
haltd rpc plugin.detachLive '{"operatorId":"com.acme.can-live"}' --json
haltd rpc plugin.disable '{"id":"com.acme.can-decoder"}' --json
```

Outputs automatically render across WebUI with zero frontend code:
- `Waveform` → main `CanvasPlot` tracks (`actualMode: "derived"`), directly analyzable by the native Preact FFT bottom dock (`haltd.builtin.fft`, toggleable via `plugin.disable`).
- `Span` → severity-colored highlight bands & badges on Timeline tracks.
- `Table` & read-only `DiagnosticCard` → bottom `Derived` drawer on `/timeline` AND virtualized log console on `/rtt` (unified RTT `0..15` + external UART/CAN `16+` stream workbench with per-channel parser hot-swap).
- Trusted plugins can also extend the SPA workbench directly via `ui.styles` (CSS themes/wallpapers) and `ui.extension` (ES module `activate(ctx)` registering `inspectorTabs`, `surfaces`, `commands`, `capsuleActions`, `contextMenuItems`, `toolbarActions`, `statusItems`, `canvasOverlays`, `annotations`, and `signalDecorations`, gated by `trustDigest`).
- Reference plugins live under `plugins/`: `uart-serial` (`source`, Linux stdlib `termios` for `/dev/ttyACM*`), `printf-parser`, `defmt-parser` (`rzCOBS` + `elfPath`), and `custom-proto-parser` (framed binary → simultaneous logs + waveforms + spans).
- For `.haltd/rtt.yaml` channels dedicated to binary plugins (`defmt` / custom protocol), set `type: raw` so raw bytes flow through the timestamped tap ring with zero text/struct decoder overhead.

The built-in `haltd.svd` Inspector tab is a reference for UI registration and
disposal. Hardware reads stay in the paired host. Plugin role `operator` means
a data processor and grants no `operator.pair` authority. Never forward a host
key or a hardware command through the plugin bridge.

## 6. Zero-Code External MCU Overlays & Packs

Drop custom YAML files under `HALTD_PACKS_DIR`, `~/.config/haltd/{devices,packs}/`, or `<workspace>/.haltd/{devices,packs}/`:
- `targets/*.yaml`: `probe-rs` `ChipFamily` memory map & flash metadata.
- `overlays/*.yaml`: `TargetOverlay` with `family`, `arch`, `matchPrefixes` (longest-prefix match; external overrides built-in), `postConnect`, and `freeze` bits.
- Verify offline via `haltd devices --describe <DEVICE> --json` and `haltd tool validate-pack <MANIFEST.json> --json`.

## Cortex-M instructions and raw byte streams

Check `haltd plugin --help` for `disassemble` first. Older 0.10.2 binaries predate this change. Build CLI, WebUI and extension from one revision.

- Use a trusted decoder directory explicitly. From a source checkout run `haltd plugin test optional-plugins/thumb --json` with Python 3 and `arm-none-eabi-objdump` on PATH. The decoder runs as the current OS user. For offline use `haltd plugin disassemble optional-plugins/thumb --elf build/firmware.elf --address 0x08000000 --count 32 --json`. Substitute a verified even instruction address from the executable section.
- Enable `haltd.decoder.thumb` in the plugin manager. Confirm the digest before trusting workspace code. Reconnect DAP after enabling to negotiate `supportsDisassembleRequest`. Native `disassemble` reads halted target code. For the paired workbench use `disassembly.window` with `source` set to `target` or `elf`, a hex `memoryReference`, and `instructionCount` from 1 to 256. Target reads require the current string `stopId` from `debug.status`.
- While running, use paired WS `disassembly.window` with the same binding, `source: "snapshot"`, an explicit even Flash address and 1–64 instructions. Omit `stopId` and `instructionOffset`. Read once on request. Report `capturedNs` and `durationNs` with `atomic: false`. Never halt to get a snapshot.
- Standard DAP `stepIn`, `next`, `stepOut` take `granularity: "instruction"` even without a decoder. Paired WS `debug.step` takes the same binding as `stream.send`, plus `stopId` and `kind` (`into`, `over`, `out`). Recheck status after each operation. Never retry automatically or substitute a source step.
- With `run.start` and `attachLive: true`, only raw sources enter recording queues. Derived tracks stay in memory. JSON pushes (`timeline.push`, `source.pushBytes`) report `recording` as `inactive`, `queued` or `dropped`. This replaces `runPersisted`. Never resend accepted data on a recording drop. Check the sealed `run.stop` summary for `bytesPersisted`, `bytesDropped` and `byteGaps`. Map the Run channel to the producer through `stream.origin`, `physicalChannel` and `generation`.
- Pass the decimal-string `nextOffset` and external `streamGeneration` from `source.readBytes` back as `sinceOffset` and `streamGeneration`. Reset parsers on offset gaps, JSON `reset`, or binary `BYTES_FLAG_RESET` (bit 2). A read boundary alone does not delimit protocol messages.
