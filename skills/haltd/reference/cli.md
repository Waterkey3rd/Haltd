# Haltd CLI Reference

> Authoritative bundled skill version lives in `SKILL.md` (`metadata.version`). Run `haltd skill check --json` to verify alignment with your installed `haltd` binary.

All subcommands accept global flags:
- `--json`: emit machine-readable JSON on `stdout` (progress/logs go to `stderr` only).
- `--port <PORT>` (`HALTD_PORT`, default `47110`): backend HTTP/WebSocket port for daemon forwarding.
- `--no-daemon`: never forward to a running `haltd serve` daemon; return exit code `6` (`PROBE_BUSY`) if a daemon holds the probe.
- `--visualizer <FILE>` (repeatable): load extra Lua visualizer rule files (overrides `.haltd/visualizers.lua` and built-in rules; also triggers `visualizers.reload` when forwarding to a daemon).
- `--log <FILTER>` (`HALTD_LOG`, default `warn`): tracing filter on `stderr`.

Common target connection flags (`[CONN]`) — optional when `.haltd/project.yaml` / `.haltd/local.yaml` exist (`CLI / HALTD_* env > .haltd/local.yaml > .haltd/project.yaml > fallback defaults`):
- `--device <NAME>` (`HALTD_DEVICE`; legacy fallback `STM32H723VG` applies **only** to J-Link — `probe-rs` and `xrdap` require an explicit exact part name or unique package alias)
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
| `6` | `PROBE_BUSY` | `PROBE_BUSY` | Probe held by daemon/external debugger, or explicit `--device`/`--probe`/`--selector`/`--dll` does not match the running daemon session |

When `--json` is set and an error occurs:
```json
{
  "ok": false,
  "exitCode": 2,
  "code": "PROBE_PERMISSION_DENIED",
  "message": "cannot open probe: permission denied: probe-rs 0483:3748:..."
}
```

## Daemon Coexistence & Forwarding Identity Check (`--port 47110`)

When `haltd serve` (or VS Code Haltd debugging) is running, `haltd` probes `http://127.0.0.1:<port>/api/rpc` (`session.status`).
If a target is connected and `--no-daemon` is not set:
- **Identity guard**: if the CLI caller passes explicit `--device`, `--probe`, `--serial`/`--selector`, or `--dll` that differs from the daemon's active session, CLI fails immediately with exit `6` (`PROBE_BUSY`) instead of redirecting to the wrong board.
- **XR-DAP is daemon-only**: standalone CLI commands cannot open XR-DAP directly; attach through `haltd serve` / DAP first and let CLI commands forward via RPC.
- Forwarded commands: `flash` (`flash.reload`), `read` (`eval.read`), `write` (`eval.write`), `wait-for`/`assert` (`eval.truthy`), `halt`/`go`/`reset` (`target.*`), `tasks` without `--break-at`/`--dump-stack` (`target.tasks`), `break-at` (`target.breakAt`), `info --fault` (`session.fault`), `capture` (`timeline.applyBatch` + `record.start`/`stop`), `rtt` (`rtt.read`).

Use `haltd serve --ensure [--port 47110] [--dap-port 47111] [--json]` to spawn or verify a background daemon without holding a foreground terminal.

Endpoints exposed by `haltd serve`:
- DAP TCP: `127.0.0.1:47111`
- HTTP / WebUI / JSON-RPC: `http://127.0.0.1:47110` (`/timeline`, `/rtt`, `/watch`, `/info`, `POST /api/rpc`)
- WebSocket stream + RPC: `ws://127.0.0.1:47110/ws` (see `docs/ws-protocol.md`)

## Subcommands & `--json` Schemas

### 1. Skill & Host Setup Commands (no target required)

#### `haltd skill install (--target <AGENT> [--global | --dir <PATH>] | --path <DIR>) [--force] [--json]`
Installs the embedded `skills/haltd/` bundle and `.haltd-skill-manifest.json`.
- Supported `--target` values: `claude` (`.claude/skills/haltd`), `agents` (`.agents/skills/haltd`), `codex` (`.codex/skills/haltd`), `cursor` (`.cursor/skills/haltd`), `gemini` (`.gemini/skills/haltd`), `copilot` (`.github/skills/haltd`, global `~/.copilot/skills/haltd`), `windsurf` (`.windsurf/skills/haltd`, global `~/.codeium/windsurf/skills/haltd`), `opencode` (`.opencode/skills/haltd`, global `~/.config/opencode/skills/haltd`).
- `--path <DIR>` installs directly into `<DIR>` (for custom agents such as `~/.gemini/antigravity/skills/haltd`).

#### `haltd skill check [--target <AGENT>] [--global | --dir <PATH>] [--path <DIR>] [--json]`
Verifies installed skill version (`SKILL.md` `metadata.version`) and file integrity against the running `haltd` binary version. Auto-discovers both project-local and global agent installs when neither `--target` nor `--path` is passed. Exits `0` when all checked installations are `up_to_date`, or `5` otherwise:
```json
{
  "ok": false,
  "status": "outdated",
  "haltdVersion": "0.10.1",
  "checked": [
    {
      "target": "claude",
      "global": false,
      "path": "/repo/.claude/skills/haltd",
      "status": "outdated",
      "skillVersion": "0.9.0",
      "missingFiles": [],
      "modifiedFiles": ["SKILL.md"],
      "recommendedAction": "haltd skill update --target claude"
    }
  ],
  "recommendedAction": "haltd skill update --target claude"
}
```
Status values: `up_to_date`, `outdated`, `newer_skill`, `modified`, `not_installed`.

#### `haltd skill update [--target <AGENT>] [--global | --dir <PATH>] [--path <DIR>] [--all] [--force] [--json]`
Updates outdated/modified skill installation(s) to match the current `haltd` binary and prunes stale files tracked by `.haltd-skill-manifest.json`. Refuses to downgrade `newer_skill` unless `--force` is passed.

#### `haltd probe list [--lan] [--timeout-ms <200..5000>] [--json]`
Passively enumerates local USB probes without attaching to any target. Pass `--lan` to opt into mDNS LAN scanning for XR-DAP probes (`--timeout-ms` alone does not enable LAN). Returns a JSON array:
```json
[
  {
    "kind": "xrdap",
    "transport": "usb",
    "product": "XR-DAP CMSIS-DAP",
    "selector": "usb:1A2B3C4D",
    "serial": "1A2B3C4D",
    "vid": 7504,
    "pid": 24985,
    "busy": null,
    "permissionDenied": false
  }
]
```
LAN entries additionally include `"address": "192.0.2.10:3241"` and `"ambiguous": true` when multiple addresses share a selector.

#### `haltd probe select [--dir <PATH>] (--auto | --kind <auto|jlink|probe-rs|xrdap> [--selector <SEL>]) [--dry-run] [--expected-hash <HASH>] [--json]`
Validates probe kind and selector syntax (including typed XR-DAP `usb:<SN>`, `serial:<port>`, `mdns:<SN>`, `tcp:<host[:port]>`) and saves machine-local probe settings into gitignored `.haltd/local.yaml` while preserving comments.
- `--dry-run`: computes normalized edits and returns `{ ok, changed, skipped, dryRun, filePath, previousHash, probe, warnings }` without writing to disk.
- `--expected-hash <HASH>`: optimistic lock against `previousHash` from a prior `--dry-run` (rejects stale concurrent writes).

#### `haltd probe xrdap wifi status --selector <usb:SN|serial:PORT> [--json]`
Read-only local Wi-Fi capability and link telemetry for an XR-DAP probe (USB or Espressif `303A:1001` USB Serial/JTAG port; no credential writes, SSID redacted, `"authentication": "unknown"`):
```json
{
  "serial": "1A2B3C4D",
  "firmware": "0.7.1",
  "vendorVersion": 2,
  "controlPort": true,
  "wifiSupported": true,
  "status": {
    "started": true,
    "connected": true,
    "ip": "192.168.1.42",
    "rssiDbm": -52,
    "authentication": "unknown",
    "resetReason": 1,
    "resetText": "power-on",
    "nvsRebuilt": false
  }
}
```

#### `haltd probe udev <print|status|install|uninstall> [OPTIONS] [--json]`
Manages Linux USB udev permission rules (`/etc/udev/rules.d/69-haltd.rules`) for **XR-DAP** (`1d50:6199`, `303a:1001` USB/tty), **ST-Link** (`0483` all 10 `probe-rs` PIDs), and **CMSIS-DAP v2** (`*CMSIS-DAP*` / `*CMSIS_DAP*` product match + standard VID:PID list). J-Link (`1366:*`) is omitted by default (SEGGER software installs its own rules) and can be appended with `--with-jlink`:
- `haltd probe udev print [--group <GRP>] [--mode <0660|0666>] [--with-jlink] [--extra-vid-pid <VID:PID>...]` — prints rendered rules to stdout (works on any OS for review or `| sudo tee`).
- `haltd probe udev status [--json]` — Linux read-only check of `/etc/udev/rules.d/69-haltd.rules`, rule version, SSH/headless seat hint, and live `permissionDenied` probes (suggesting `--extra-vid-pid` for unlisted custom VID:PIDs).
- `sudo haltd probe udev install [--group <GRP>] [--mode <0660|0666>] [--with-jlink] [--extra-vid-pid <VID:PID>...] [--no-reload] [--json]` — writes `/etc/udev/rules.d/69-haltd.rules` and triggers `udevadm control --reload-rules && udevadm trigger`.
- `sudo haltd probe udev uninstall [--no-reload] [--json]` — removes `/etc/udev/rules.d/69-haltd.rules` and reloads udev.

### 2. Offline Project, Device & Symbol Commands (no probe required)

#### `haltd project [--dir <PATH>] [--json]`
Inspects `.haltd/project.yaml`, `.haltd/local.yaml`, `.haltd/timeline-presets.json`, `CMakePresets.json`, `CMakeLists.txt`, `Makefile`, and `*.ioc`.
```json
{
  "ok": true,
  "root": "/path/to/repo",
  "device": "STM32F103C8",
  "family": "stm32f1",
  "interface": "SWD",
  "speedKhz": 4000,
  "speedAuto": false,
  "probeKind": "xrdap",
  "probeSelector": "usb:1A2B3C4D",
  "serial": "1A2B3C4D",
  "dll": null,
  "elf": "/path/to/build/firmware.elf",
  "elfExists": true,
  "elfMtimeMs": 1730000000000,
  "svd": null,
  "buildCommand": "cmake --build build",
  "projectYaml": "/path/to/repo/.haltd/project.yaml",
  "localYaml": "/path/to/repo/.haltd/local.yaml",
  "configSource": "project.yaml",
  "flash": "changed",
  "runToMain": true,
  "maskInterruptsOnStep": true,
  "vectorCatch": true,
  "freezeOnHalt": ["iwdg", "tim1"],
  "activePreset": "Default",
  "presetSignals": 3,
  "discoveredElfs": [],
  "provenance": { "device": "project.yaml", "elf": "project.yaml", "probe": "local.yaml" }
}
```

#### `haltd project init [--dir <PATH>] [--device <NAME>] [--elf <PATH>] [--interface <SWD|JTAG>] [--speed <KHZ>] [--probe <KIND>] [--serial|--selector <SEL>] [--dll <PATH>] [--build <CMD>] [--force] [--json]`
Initializes `<dir>/.haltd/project.yaml` (team-shared) and `.haltd/.gitignore`. Personal `--probe`, `--serial`/`--selector`, and `--dll` options are written to gitignored `.haltd/local.yaml` under `probe:`.

#### `haltd project set [--dir <PATH>] [--patch-json <JSON>] [--device <NAME>] [--elf <PATH>] [--speed <KHZ|auto>] [--flash <changed|always|never>] [--probe <KIND>] [--serial|--selector <SEL>] [--dll <PATH>] [--json]`
Patches `.haltd/project.yaml` (team fields) and/or `.haltd/local.yaml` (machine-local probe overrides) in place while preserving existing YAML comments and formatting. Pass `--patch-json '{"project":{...},"local":{...}}'` for multi-field batch edits (including `runToMain`, `maskInterruptsOnStep`, `vectorCatch`, `freezeOnHalt`, `buildCommand`, `svd`).

#### `haltd svd resolve <DEVICE> [--configured <PATH>] [--manufacturer <MFR>] [--mirror <PREFIX>] [--json]`
Resolves an existing CMSIS-SVD file across configured path, local `<cache_root>/svd/files/`, and installed ST/Ozone directories, plus candidate official download URLs (`Open-CMSIS-Pack` / `cmsis-svd-data`).

#### `haltd svd fetch <DEVICE> [--manufacturer <MFR>] [--mirror <PREFIX>] [--force] [--json]`
Downloads, validates XML, and caches an official CMSIS-SVD file for `<DEVICE>` under `<cache_root>/svd/files/`.

#### `haltd devices [--source <all|jlink|probe-rs>] [--filter <SUBSTR>] [--describe <DEVICE>] [--dll <PATH>] [--json]`
- Catalog search (`--filter`): searches combined J-Link and `probe-rs` target registries (`matchKind`, `sources`, `familyName`, `matchedPackage`, `flashSize`, `ramSize`). Not an attach selector.
- Strict target description (`--describe <DEVICE>`): resolves one exact MCU or unique package alias and returns `memoryRegions`, `flashAlgorithms`, and `overlay` (`postConnect` writes and `freeze` peripherals with `DBGMCU` register addresses and bit masks).

#### `haltd symbols [<ELF>] [OPTIONS] [--json]`
Uses `<ELF>` or inherits `target.elf` from `.haltd/project.yaml`.
- Stats + lookups: `haltd symbols [<ELF>] [--no-cache] [--lookup <NAME>...] --json`
- Static layout tree: `haltd symbols [<ELF>] --inspect <EXPR> [--depth 3] [--max-children 128] --json`
  ```json
  {
    "ok": true,
    "elf": "build/fw.elf",
    "node": {
      "name": "g_ctrl",
      "expr": "g_ctrl",
      "type": "CtrlState",
      "address": "0x20000100",
      "rawAddress": 536871168,
      "size": 24,
      "bitRange": null,
      "scalarKind": null,
      "expandable": true,
      "plottable": true,
      "derefRequiresTarget": false,
      "children": []
    },
    "leaves": [
      { "expr": "g_ctrl.kp", "type": "float", "address": "0x20000100", "rawAddress": 536871168, "size": 4, "bitRange": null, "scalarKind": "float" }
    ]
  }
  ```
- Scoped candidate disambiguation: `haltd symbols [<ELF>] --resolve <CAND1> [<CAND2> ...] --json`
- Global listing: `haltd symbols [<ELF>] --list [--filter <SUBSTR>] [--limit 100] --json`
- Quick section sizes: `haltd symbols [<ELF>] --sizes [--top 20] --json`
- Full memory map: `haltd symbols [<ELF>] --map [--device <NAME>] [--max-symbols 2000] --json` — maps `PT_LOAD` segments against hardware regions (counting `.data` in both Flash LMA and RAM VMA) and returns `flashBytes`, `ramBytes`, `regions`, `sections`, and file/line-attributed `symbols`.

#### `haltd export <FILE.hlrec> --csv <OUT.csv> [--zoh] [--series <NAME>...] [--absolute-time] [--json]`
Converts `.hlrec` recordings directly to CSV offline (`{"ok": true, "hlrec": "...", "csv": "...", "rows": 2000}`).

#### `haltd record <list|save|export|prune> [OPTIONS] [--json]`
Manages per-project rolling and saved recordings under `<dir>/.haltd/recordings/` offline:
- `haltd record list [--dir <PATH>] [--json]`
- `haltd record save [--dir <PATH>] [--last 60s] [--out <FILE.hlrec>] [--json]`
- `haltd record export <rolling|latest|FILE> --csv <OUT.csv> [--dir <PATH>] [--zoh] [--series <NAME>...] [--absolute-time] [--json]`
- `haltd record prune [--dir <PATH>] [--keep-days 7] [--include-rolling] [--json]`

### 3. Online Target Commands

#### `haltd info [--no-target] [--fault] [--elf <ELF>] [--dump-stack <FILE>] [CONN] [--json]`
With `--fault`, decodes Cortex-M `CFSR`/`HFSR`/`MMFAR`/`BFAR`/`AFSR` and resolves fault PC/function/file:line when `--elf` (or `.haltd/project.yaml` `target.elf`) is available.

#### `haltd flash [<ELF_OR_BIN>] [--no-run] [CONN] [--json]`
Differential sector-level programming across J-Link, `probe-rs`, and XR-DAP (daemon session); resets and runs unless `--no-run` is passed. Returns `{"ok": true, "viaDaemon": true, "file": "...", "elapsedMs": 420, "state": "running"}`.

#### `haltd read <EXPR_OR_0xADDR> [--elf <ELF>] [--count 1] [--width 1|2|4] [CONN] [--json]`
Non-halting read returning `target`, `value`, `type`, `address`, `rawHex`, `size`, `scalarKind`.

#### `haltd write <EXPR_OR_0xADDR> <VALUE> [--elf <ELF>] [--width 1|2|4] [--yes] [CONN] [--json]`
Requires `--yes` or `HALTD_ALLOW_WRITE=1`. Encodes scalars, floats, ints, bools, bitfields, and enum names.

#### `haltd halt|go|reset [--halt] [CONN] [--json]`
Execution control without permanently detaching.

#### `haltd break-at <FUNC_OR_FILE:LINE> [--elf <ELF>] [--timeout 5s] [--locals] [--backtrace] [--resume] [CONN] [--json]`
Sets a temporary hardware breakpoint, waits until hit or timeout (exit `5`), and captures registers, unwound backtrace, and frame locals.

#### `haltd wait-for "<EXPR_COND>" [--elf <ELF>] [--timeout 5s] [--interval 20ms] [CONN] [--json]`
#### `haltd assert "<EXPR_COND>" [--elf <ELF>] [CONN] [--json]`
Evaluates C expressions; exit `0` on truthy (`!= 0`), exit `5` on false or timeout.

#### `haltd capture [--elf <ELF>] [--expr <E>...] [--addr <0xADDR:TYPE[N]>...] [--mode auto|hss|poll] [--rate 1000] --duration 2s [--trigger "<COND>"] [--trigger-timeout 5s] [--out out.csv] [--also-hlrec raw.hlrec] [--zoh] [--allow-partial] [--replace] [CONN] [--json]`
Streams samples directly to disk (`.csv` default `.haltd/runs/capture-<ts>.csv`, `.jsonl`, or `.hlrec`).
- `--mode auto` (recommended cross-probe default) picks J-Link HSS, XR-DAP hardware-timed `ProbeTimed`, or `HostPoll`.
- `--addr <0xADDR:TYPE[N]>` supports `f32`/`float`, `f64`/`double`, `u8`/`i8`/`u16`/`i16`/`u32`/`i32`/`u64`/`i64`/`bool` (array count `1..=64`).
- `--allow-partial`: return exit `0` instead of `3` when partial samples are preserved on disconnect (`"stopReason": "probe_disconnected"`, `"partial": true`).

#### `haltd rtt [--elf <ELF>] [--channel 0] [--duration 2s] [--out rtt.log] [CONN] [--json]`
Captures native RTT channel output (currently J-Link only; non-J-Link probes return exit `3` unsupported).

#### `haltd tasks [--elf <ELF>] [--halt] [--backtrace] [--break-at <FUNCTION>] [--dump-stack <FILE>] [CONN] [--json]`
Lists FreeRTOS tasks (TCB, priority, state, stack watermarks) and optional per-task backtraces.

#### `haltd serve [--dap-port 47111] [--idle-exit-secs 30] [--ensure] [--json]`
Starts or (`--ensure`) verifies reachability of the shared background daemon.

#### `haltd rpc <METHOD> [PARAMS_JSON] [--json]`
Sends raw JSON-RPC to `http://127.0.0.1:<port>/api/rpc`. Key high-value methods:
- `session.status`, `session.stats` (`{"includeCalls": true}`), `session.fault`
- `project.discover` (`{"dir": "."}`), `project.patch` (`{"dir": ".", "project": {...}, "local": {...}}`), `paths.info`
- `probe.list` (`{"includeLan": false, "timeoutMs": 1500}`), `probe.select` (`{"dir": ".", "kind": "xrdap", "selector": "usb:...", "dryRun": false}`)
- `svd.resolve` (`{"device": "STM32H743IIT6"}`), `svd.fetch` (`{"device": "STM32H743IIT6", "force": false}`)
- `devices.list` (`{"filter": "STM32H7", "source": "all"}`), `target.describe` (`{"device": "STM32H743IIT6"}`)
- `symbols.inspect`, `symbols.resolve`, `symbols.list`, `symbols.sizes`, `symbols.memoryMap` (`{"elf": "...", "device": "...", "maxSymbols": 2000}`)
- `eval.read`, `eval.readBatch` (1..=256 items in one probe job), `eval.write`, `eval.truthy`
- `visualizers.reload` (`{"files": [".haltd/visualizers.lua"]}`)
- `timeline.stats` (`{"seriesIds": [1], "t0": 0, "t1": 1000000000}`), `timeline.search` (`{"seriesId": 1, "t0": 0, "t1": 1000000000, "predicate": {"kind": "valueOut", "min": -10, "max": 10}}`), `analysis.spectrum` (`{"seriesId": 1, "t0": 0, "t1": 1000000000, "window": "hann", "format": "json"}`)
- `record.status`, `record.list`, `record.open`, `record.close`, `record.saveRolling`, `record.export`, `flash.reload`, `target.breakAt`, `target.tasks`
