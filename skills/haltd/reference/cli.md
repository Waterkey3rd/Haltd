# Haltd v2 CLI Reference

> Authoritative bundled skill version lives in `SKILL.md` (`metadata.version`). Run `haltd skill check --json` to verify alignment with your installed `haltd` binary.

All subcommands accept global flags:
- `--json`: emit machine-readable JSON on `stdout` (progress/logs go to `stderr` only).
- `--port <PORT>` (`HALTD_PORT`, default `47210`): backend HTTP/WebSocket port for daemon forwarding.
- `--no-daemon`: never forward to a running `haltd serve` daemon; return exit code `6` (`PROBE_BUSY`) if a daemon holds the probe.
- `--visualizer <FILE>` (repeatable): load extra zero-Lua YAML/JSON declarative visualizer rule files (overrides `.haltd/visualizers.yaml` and built-in rules).
- `--log <FILTER>` (`HALTD_LOG`, default `warn`): tracing filter on `stderr`.

Common target connection flags (`[CONN]`) — optional when `.haltd/project.yaml` / `.haltd/local.yaml` exist (`CLI / HALTD_* env > .haltd/local.yaml > .haltd/project.yaml > fallback defaults`):
- `--device <NAME>` (`HALTD_DEVICE`; fallback `STM32H723VG` applies **only** to J-Link — `probe-rs` and `xrdap` require an explicit exact part name or unique package alias)
- `--interface <swd|jtag>` (fallback `swd`; `xrdap` requires `swd`)
- `--speed <KHZ>` (fallback `4000`)
- `--probe <KIND>` (`HALTD_PROBE`: `auto` | `jlink` | `probe-rs` | `xrdap`)
- `--serial <SELECTOR>` / `--selector <SELECTOR>`: J-Link numeric serial, `probe-rs` `VID:PID[:SN]` or serial, or XR-DAP typed selector (`usb:<SN>`, `serial:<port>`, `tcp:<host[:port]>`, `mdns:<SN>`)
- `--dll <PATH>` (`HALTD_DLL`, J-Link only)

## Exit Codes & Error JSON

| Exit Code | Constant | Error `code` | Meaning |
|---|---|---|---|
| `0` | `OK` | — | Success |
| `1` | `USAGE` | `INVALID_ARGUMENT` / `WRITE_NOT_CONFIRMED` | Invalid arguments, missing `--yes` on write, bad expression/config syntax |
| `2` | `NO_PROBE` | `PROBE_CONNECTION_FAILED` / `PROBE_PERMISSION_DENIED` | Probe not found, SWD/JTAG attach failed, or Linux USB/serial permission denied (run `haltd probe udev status`) |
| `3` | `TARGET_ERROR` | `TARGET_ERROR` / `FLASH_ERROR` / `MEMORY_ACCESS_ERROR` | Flash failure, target halted/running state error, memory access fault, unsupported backend feature, or mid-capture disconnect |
| `4` | `SYMBOL_ERROR` | `SYMBOL_NOT_FOUND` / `SYMBOL_AMBIGUOUS` / `SYMBOL_TYPE_ERROR` | Symbol or source location missing/ambiguous in ELF |
| `5` | `ASSERTION_FAILED` | `ASSERTION_FAILED` / `TIMEOUT` / `BREAKPOINT_TIMEOUT` | `wait-for`, `assert`, `break-at`, trigger, `skill check` mismatch, or `analyze.py` failed |
| `6` | `PROBE_BUSY` | `PROBE_BUSY` | Probe held by daemon/external debugger, exclusive command rejected while daemon owns probe, or explicit `--device`/`--probe`/`--selector`/`--dll` does not match the running daemon session |

When `--json` is set and an error occurs:
```json
{
  "ok": false,
  "exitCode": 2,
  "code": "PROBE_PERMISSION_DENIED",
  "message": "cannot open probe: permission denied: probe-rs 0483:3748:..."
}
```

## Daemon Coexistence & Brokered Forwarding (`--port 47210`)

When `haltd serve` (or VS Code Haltd debugging) is running, `haltd` verifies `GET http://127.0.0.1:<port>/api/identity` (`channel: "v2"`, `protocolVersion: 2`) and `POST /api/rpc` (`session.status`).
If a target is connected and `--no-daemon` is not set:
- **Identity guard**: if the CLI caller passes explicit `--device`, `--probe`, `--serial`/`--selector`, or `--dll` that differs from the daemon's active session, CLI fails immediately with exit `6` (`PROBE_BUSY`) instead of redirecting to the wrong board.
- **XR-DAP is daemon-only**: standalone CLI commands cannot open XR-DAP directly; attach through `haltd serve` / DAP first and let CLI commands forward via brokered v2 RPC.
- **Brokered forwarded commands**:
  - `info` (without `--fault` / `--dump-stack`): `session.status`
  - `read`: `read.ram` (stamped with `sessionId`, `generation`, `firmwareDigest`; distinguishes live reads vs timestamped cache)
  - `write`: `param.request` (if no grant exists yet) or `param.write` (with active grant from primary DAP controller)
  - `wait-for` / `assert`: `read.truthy`
  - `halt` / `go` / `reset`: `control.request` (submits a one-time approval request to the active controller; `"executed": false` until approved)
  - `capture`: `plan.admit` + `run.start` / `run.stop` (writes an explicit HLREC v3 Run and exports CSV/JSONL if requested)
  - `rtt`: `rtt.read`
- **Exclusive standalone / DAP-only commands**: `flash`, `break-at`, `info --fault`, `info --dump-stack`, and `tasks` return exit `6` (`PROBE_BUSY`) while a daemon holds the probe. Run them via the active DAP session (e.g. Build & Reload `F6`) or stop debugging to run standalone.

Use `haltd serve --ensure [--port 47210] [--dap-port 47211] [--json]` to spawn or verify a background daemon without holding a foreground terminal.

On upgrade, `serve --ensure` and `dap` wait up to 32 seconds for an idle predecessor on the same channel and ports to exit. Managed daemons check for a local exit request every 500 ms. VS Code verifies the build from the selected CLI’s launch result. For `busyConflict`, let the active task finish. For a persistent `versionIncompatible`, check other WebUI clients, the selected executable, port settings and manually managed services. Winc uses PATH, while VS Code prefers the bundled CLI. Match the exact builds, reload stale editor windows and close old WebUI tabs. Passive WebSocket clients can keep a daemon alive even when all activity flags are false. Never kill a PID from an identity response.

Endpoints exposed by `haltd serve`:
- DAP TCP: `127.0.0.1:47211`
- HTTP / WebUI / JSON-RPC: `http://127.0.0.1:47210` (`/api/identity`, `/timeline`, `/rtt`, `/watch`, `/info`, `/plugins/<id>/ui/*`, `POST /api/rpc`, `GET /api/export.csv`)
- WebSocket stream + RPC: `ws://127.0.0.1:47210/ws` (see `docs/ws-protocol.md`)

### Paired workbench

- Check that the IDE forwards the launch/attach arguments, sends
  `configurationDone` and displays standard DAP `output`. The private browser
  link expires after 120 seconds or its first use. Reattach after disconnect
  or a page refresh. Use the new link after firmware reload.
- In the paired tab, use the target menu for halt/resume/reset, Live Watch
  for fixed aligned RAM float edits, and the RTT console for native downlink
  (1–4096 UTF-8 bytes including line ending). Verify the byte count and
  read back edits. Never retry an uncertain write automatically.
- Timeline → SVD lists peripherals from the configured device description.
  Expand fields on demand. Only force a side-effect read with explicit
  user confirmation. A read may consume FIFO data or clear flags.
- `operator.pair`, `debug.status`, `debug.step`, `disassembly.window`, `control.execute`, `param.tune`, `stream.send`, `svd.list` and
  `svd.read` are WebSocket workbench methods. Do not send them through
  `haltd rpc`, HTTP or the plugin bridge.
  `stream.send` takes `source: "rtt"`, `channel`, and exactly one of `bytes` or
  `bytesBase64` (1–4096 decoded bytes). Check `written` for short writes.

- For local Winc debugging, pass both `webControl: true` and `openWebUI: true` in launch/attach arguments. The daemon opens its local browser once after configuration. For a remote daemon or console-only fallback omit `openWebUI`. Never log the private link.
- Winc expression commands also need `workbenchActions: true` and the project’s `workspaceFolder`. Check that Node 24 is on the editor PATH and the shared parser in `sdk/editor` is present. The local command reads the unsaved document from stdin. Send only the selected or extracted expression and view using the dedicated ticket. Do not log tickets or send buffer text to Haltd. Reuse the current pairing for successive commands. After a disconnect reattach and pair again.
- To check Winc commands without hardware, run `node --test docs/examples/winc/haltd/add.test.mjs` from the Haltd repository root. This exercises the manifest and local script against a mock endpoint. For the shared parser, run `npm run test:coverage` in `vscode-ext` and check that `sdk/editor/exprExtractCore.mts` reports nonzero branch counts.
- Running Flash snapshots use paired WS only. See `reference/plugins.md` for decoder setup and request limits.
- For live recording, set `attachLive: true` on `run.start`. A successful push may report `recording: "dropped"`. Inspect gaps and storage counters after `run.stop`.

## Subcommands & `--json` Schemas

### 1. Skill & Host Setup Commands (no target required)

#### `haltd skill install (--target <AGENT> [--global | --dir <PATH>] | --path <DIR>) [--force] [--json]`
Installs the embedded `skills/haltd/` bundle and `.haltd-skill-manifest.json`.
- Supported `--target` values: `claude` (`.claude/skills/haltd`), `agents` (`.agents/skills/haltd`), `codex` (`.codex/skills/haltd`), `cursor` (`.cursor/skills/haltd`), `gemini` (`.gemini/skills/haltd`), `copilot` (`.github/skills/haltd`, global `~/.copilot/skills/haltd`), `windsurf` (`.windsurf/skills/haltd`, global `~/.codeium/windsurf/skills/haltd`), `opencode` (`.opencode/skills/haltd`, global `~/.config/opencode/skills/haltd`).
- `--path <DIR>` installs directly into `<DIR>` (for custom agents such as `~/.gemini/antigravity/skills/haltd`).

#### `haltd skill check [--target <AGENT>] [--global | --dir <PATH>] [--path <DIR>] [--json]`
Verifies installed skill version (`SKILL.md` `metadata.version`) and file integrity against the running `haltd` binary version. Auto-discovers both project-local and global agent installs when neither `--target` nor `--path` is passed. Exits `0` when all checked installations are `up_to_date`, or `5` otherwise.

#### `haltd skill update [--target <AGENT>] [--global | --dir <PATH>] [--path <DIR>] [--all] [--force] [--json]`
Updates outdated/modified skill installation(s) to match the current `haltd` binary and prunes stale files tracked by `.haltd-skill-manifest.json`. Refuses to downgrade `newer_skill` unless `--force` is passed.

#### `haltd probe list [--lan] [--timeout-ms <200..5000>] [--json]`
Passively enumerates local USB probes without attaching to any target. Pass `--lan` to opt into mDNS LAN scanning for XR-DAP probes (`--timeout-ms` alone does not enable LAN).

#### `haltd probe select [--dir <PATH>] (--auto | --kind <auto|jlink|probe-rs|xrdap> [--selector <SEL>]) [--dry-run] [--expected-hash <HASH>] [--json]`
Validates probe kind and selector syntax (including typed XR-DAP `usb:<SN>`, `serial:<port>`, `mdns:<SN>`, `tcp:<host[:port]>`) and saves machine-local probe settings into gitignored `.haltd/local.yaml` while preserving comments.

#### `haltd probe xrdap wifi status --selector <usb:SN|serial:PORT> [--json]`
Read-only local Wi-Fi capability and link telemetry for an XR-DAP probe (USB or Espressif `303A:1001` USB Serial/JTAG port; no credential writes, SSID redacted).

#### `haltd probe udev <print|status|install|uninstall> [OPTIONS] [--json]`
Manages Linux USB udev permission rules (`/etc/udev/rules.d/69-haltd.rules`) for **XR-DAP**, **ST-Link**, and **CMSIS-DAP v2** (append `--with-jlink` to include `1366:*`).

### 2. Offline Project, Device, Symbol, Analysis & Pack Commands (no probe required)

#### `haltd project [--dir <PATH>] [--json]`
Inspects `.haltd/project.yaml`, `.haltd/local.yaml`, `.haltd/timeline-presets.json`, `CMakePresets.json`, `CMakeLists.txt`, `Makefile`, and `*.ioc`.

#### `haltd project init [--dir <PATH>] [--device <NAME>] [--elf <PATH>] [--interface <SWD|JTAG>] [--speed <KHZ>] [--probe <KIND>] [--serial|--selector <SEL>] [--dll <PATH>] [--build <CMD>] [--force] [--json]`
Initializes `<dir>/.haltd/project.yaml` (team-shared) and `.haltd/.gitignore`. Personal `--probe`, `--serial`/`--selector`, and `--dll` options are written to gitignored `.haltd/local.yaml` under `probe:`.

#### `haltd project set [--dir <PATH>] [--patch-json <JSON>] [--device <NAME>] [--elf <PATH>] [--speed <KHZ|auto>] [--flash <changed|always|never>] [--probe <KIND>] [--serial|--selector <SEL>] [--dll <PATH>] [--json]`
Patches `.haltd/project.yaml` and/or `.haltd/local.yaml` in place while preserving existing YAML comments and formatting.

#### `haltd svd resolve <DEVICE> [--configured <PATH>] [--manufacturer <MFR>] [--mirror <PREFIX>] [--json]`
#### `haltd svd fetch <DEVICE> [--manufacturer <MFR>] [--mirror <PREFIX>] [--force] [--json]`
Resolves or downloads and caches an official CMSIS-SVD file under `~/.cache/haltd/svd/files/`.

#### `haltd devices [--source <all|jlink|probe-rs>] [--filter <SUBSTR>] [--describe <DEVICE>] [--dll <PATH>] [--json]`
Searches the target catalog (`--filter`) or resolves one exact MCU / unique package alias (`--describe`), returning `memoryRegions`, `flashAlgorithms`, and `overlay` (`postConnect` writes and `freeze` peripherals).

#### `haltd symbols [<ELF>] [OPTIONS] [--json]`
Uses `<ELF>` or inherits `target.elf` from `.haltd/project.yaml`:
- `--lookup <NAME>...` / `--inspect <EXPR> [--depth 3] [--max-children 128]`
- `--resolve <CAND1> [<CAND2> ...]` / `--list [--filter <SUBSTR>] [--limit 100]`
- `--sizes [--top 20]` / `--map [--device <NAME>] [--max-symbols 2000]`

#### `haltd export <RUN_DIR_OR_HLREC3> --csv <OUT.csv> [--zoh] [--series <NAME>...] [--absolute-time] [--json]`
Converts a sealed HLREC v3 Run directory (or `.hlrec3` segment) to CSV strictly offline without mutating the source Run.

#### `haltd analyze <fft|run-operator|diff> [OPTIONS] [--json]`
Strictly offline read-only analysis over sealed HLREC v3 Runs or offline Bundles (zero probe access, zero mutation of raw Runs):
- `haltd analyze fft <RUN_DIR> [--series <NAME>] [--window hann|rect|blackman] [--json]`
- `haltd analyze run-operator <RUN_OR_BUNDLE> --operator <builtin:...|python:...> [--params <JSON>] [--cache-dir <DIR>] [--json]`
- `haltd analyze diff <BASE_RUN> <TARGET_RUN> [--source <NAME>] [--json]`

#### `haltd plugin <init|list|test> [OPTIONS] [--json]`
Offline architecture-neutral plugin scaffold, discovery, and zero-hardware self-test loop (see `reference/plugins.md`):
- `haltd plugin init <DIR> [--role source|operator|tool|pack] [--lang python|rust] [--id <ID>] [--name <NAME>] [--force] [--json]`
- `haltd plugin list [--dir <PATH>] [--workspace <PATH>] [--json]`
- `haltd plugin test <PATH> [--run <HLREC3_RUN_DIR>] [--config <JSON>] [--timeout-ms 5000] [--json]`

#### `haltd tool <describe|pack-matrix|validate-pack> [OPTIONS] [--json]`
Offline official Tool manifest verification and Pack support matrix / `.FLM`-fenced validation:
- `haltd tool describe [<TOOL_ID>] [--verify] [--json]`
- `haltd tool pack-matrix [--json]`
- `haltd tool validate-pack <MANIFEST.json> [--root <PACK_DIR>] [--json]`

#### `haltd compat <inspect|generate-corpus|verify-matrix|frozen-surface> [OPTIONS] [--json]`
Strictly offline read-only HLREC v3 / Bundle v1 compatibility inspection and frozen surface descriptor:
- `haltd compat inspect <RUN_OR_BUNDLE_OR_SEGMENT> [--json]`
- `haltd compat generate-corpus <OUT_DIR> [--json]` / `haltd compat verify-matrix <CORPUS_DIR> [--markdown] [--json]`
- `haltd compat frozen-surface [--json]`

### 3. Online Target Commands

#### `haltd info [--no-target] [--fault] [--elf <ELF>] [--dump-stack <FILE>] [CONN] [--json]`
With `--fault`, decodes Cortex-M `CFSR`/`HFSR`/`MMFAR`/`BFAR`/`AFSR` and resolves fault PC/function/file:line when `--elf` is available (standalone mode).

#### `haltd flash [<ELF_OR_BIN>] [--no-run] [CONN] [--json]`
Differential sector-level programming (standalone; while a daemon holds the probe, use Build & Reload `F6` in DAP).

#### `haltd read <EXPR_OR_0xADDR> [--elf <ELF>] [--count 1] [--width 1|2|4] [CONN] [--json]`
Non-halting read returning `target`, `value`, `type`, `address`, `rawHex`, `size`, `scalarKind` (forwarded via brokered `read.ram` in daemon mode).

#### `haltd write <EXPR_OR_0xADDR> <VALUE> [--elf <ELF>] [--width 1|2|4] [--yes] [CONN] [--json]`
Requires `--yes` or `HALTD_ALLOW_WRITE=1`. In daemon mode forwards via `param.request` / `param.write` (requires an explicit parameter grant from the active DAP controller).

#### `haltd halt|go|reset [--halt] [CONN] [--json]`
Standalone execution control; in daemon mode submits a one-time `control.request` awaiting primary-controller approval (`"executed": false`).

#### `haltd break-at <FUNC_OR_FILE:LINE> [--elf <ELF>] [--timeout 5s] [--locals] [--backtrace] [--resume] [CONN] [--json]`
Standalone hardware breakpoint snapshot returning registers, unwound backtrace, and frame locals.

#### `haltd wait-for "<EXPR_COND>" [--elf <ELF>] [--timeout 5s] [--interval 20ms] [CONN] [--json]`
#### `haltd assert "<EXPR_COND>" [--elf <ELF>] [CONN] [--json]`
Evaluates C expressions (via brokered `read.truthy` in daemon mode); exit `0` on truthy (`!= 0`), exit `5` on false or timeout.

#### `haltd capture [--elf <ELF>] [--expr <E>...] [--addr <0xADDR:TYPE[N]>...] [--mode auto|hss|poll] [--rate 1000] --duration 2s [--trigger "<COND>"] [--trigger-timeout 5s] [--out out.csv] [--also-hlrec run_dir] [--zoh] [--allow-partial] [--replace] [CONN] [--json]`
Streams samples directly to disk (`.csv` default `.haltd/runs/capture-<ts>.csv`, `.jsonl`, or an HLREC v3 Run directory).
- `--mode auto` picks J-Link HSS, XR-DAP hardware-timed `ProbeTimed`, or `HostPoll`.
- `--also-hlrec <DIR>` preserves the sealed HLREC v3 Run directory alongside the CSV/JSONL export (returned in `"alsoHlrec"`).
- `--allow-partial`: return exit `0` instead of `3` when partial samples are preserved on disconnect (`"stopReason": "probe_disconnected"`, `"partial": true`).

#### `haltd rtt [--elf <ELF>] [--channel 0] [--duration 2s] [--out rtt.log] [CONN] [--json]`
Captures native RTT channel output (J-Link only; non-J-Link probes return exit `3` unsupported).

#### `haltd tasks [--elf <ELF>] [--halt] [--backtrace] [--break-at <FUNCTION>] [--dump-stack <FILE>] [CONN] [--json]`
Standalone FreeRTOS task list (TCB, priority, state, stack watermarks) and optional per-task backtraces.

#### `haltd serve [--dap-port 47211] [--idle-exit-secs 30] [--ensure] [--json]`
Starts or (`--ensure`) verifies reachability of the shared v2 background daemon (`47210/47211`).

#### `haltd rpc <METHOD> [PARAMS_JSON] [--json]`
Sends raw JSON-RPC to `http://127.0.0.1:<port>/api/rpc`. Canonical v2 methods:
- Session / project / symbols / devices: `session.status`, `session.stats`, `paths.info`, `project.discover`, `project.patch`, `probe.list`, `probe.select`, `svd.resolve`, `svd.fetch`, `devices.list`, `target.describe`, `target.confirmFlashAlgorithm`, `symbols.complete`, `symbols.inspect`, `symbols.resolve`, `symbols.list`, `symbols.sizes`, `symbols.memoryMap`, `visualizers.reload`
- Broker & control arbitration: `broker.status`, `control.claim`, `control.handoff`, `control.release`, `control.request`, `control.decide`
- Bounded parameter tuning & reads: `param.request`, `param.grant`, `param.write`, `read.published`, `read.truthy`, `read.ram`
- Capture plans, explicit HLREC v3 Runs & isolated Views: `plan.admit`, `plan.apply`, `run.start`, `run.append`, `run.appendRtt`, `run.reanchorClock`, `run.recordFault`, `run.pin`, `run.stop`, `run.status`, `run.list`, `run.summary`, `view.open`, `view.snapshot`, `view.close` (pass `viewId` to `timeline.query`/`timeline.stats`/`timeline.search`/`analysis.spectrum`/`events.query` for main-canvas offline Run replay)
- Timeline queries, presets, RTT & CSV export: `timeline.list`, `timeline.rate`, `timeline.query`, `timeline.stats`, `timeline.search`, `timeline.update`, `timeline.subscribe`, `timeline.unsubscribe`, `timeline.presets.*`, `analysis.spectrum`, `events.query`, `rtt.status`, `rtt.channels`, `rtt.signals`, `rtt.read`, `rtt.subscribe`, `rtt.unsubscribe`, `rtt.plot`, `rtt.unplot`, `export.csv`
- Offline bundles, operators, controlled tools & Pack matrix: `bundle.export`, `bundle.inspect`, `analyze.operator`, `analyze.diff`, `tool.manifest`, `tool.request`, `tool.decide`, `tool.step`, `tool.cancel`, `tool.finish`, `tool.processExit`, `pack.matrix`, `pack.validate`
- Probe-free live sources & unified plugins: `source.register`, `source.unregister`, `source.list`, `timeline.push`, `source.pushBytes`, `source.readBytes`, `source.subscribeBytes`, `source.unsubscribeBytes`, `source.derivedOverlays`, `plugin.list`, `plugin.heartbeat`, `plugin.enable`, `plugin.disable`, `plugin.attachLive`, `plugin.detachLive`, `plugin.status`
