# Haltd CLI Reference (0.9.0)

All subcommands accept global flags:
- `--json`: emit machine-readable JSON on `stdout` (progress/logs go to `stderr` only).
- `--port <PORT>` (`HALTD_PORT`, default `47110`): backend HTTP/WebSocket port for daemon forwarding.
- `--no-daemon`: do not forward to a running `haltd serve` daemon; return exit code `6` (`PROBE_BUSY`) if a daemon holds the probe.
- `--visualizer <FILE>` (repeatable): load extra Lua visualizer rule files (overrides `.haltd/visualizers.lua` and built-in rules; also triggers `visualizers.reload` when forwarding to a daemon).
- `--log <FILTER>` (`RUST_LOG`, default `warn`): tracing filter on `stderr`.

Common target connection flags (`[CONN]`) — optional when `.haltd/project.yaml` / `.haltd/local.yaml` exist (`CLI / HALTD_* env > .haltd/local.yaml > .haltd/project.yaml > fallback defaults`):
- `--device <NAME>` (`HALTD_DEVICE`, fallback `STM32H723VG`)
- `--interface <swd|jtag>` (fallback `swd`)
- `--speed <KHZ>` (fallback `4000`)
- `--probe <KIND>` (`HALTD_PROBE`: `auto` | `jlink` | `probe-rs` | `xrdap`)
- `--serial <SELECTOR>` / `--selector <SELECTOR>` (from CLI or `.haltd/local.yaml` `probe.selector` / legacy `target.serial`)
- `--dll <PATH>` (`HALTD_DLL`, or from `.haltd/local.yaml`)

## Exit Codes & Error JSON

| Exit Code | Constant | Error `code` | Meaning |
|---|---|---|---|
| `0` | `OK` | — | Success |
| `1` | `USAGE` | `INVALID_ARGUMENT` / `WRITE_NOT_CONFIRMED` | Invalid arguments, missing `--yes` on write, bad expression syntax |
| `2` | `NO_PROBE` | `PROBE_CONNECTION_FAILED` | Probe not found or SWD/JTAG attach failed |
| `3` | `TARGET_ERROR` | `TARGET_ERROR` | Flash failure, target halted/timeout on debug op, memory access fault |
| `4` | `SYMBOL_ERROR` | `SYMBOL_NOT_FOUND` / `SYMBOL_AMBIGUOUS` | Symbol or source location missing/ambiguous in ELF |
| `5` | `ASSERTION_FAILED` | `ASSERTION_FAILED` / `TIMEOUT` | `wait-for`, `assert`, `break-at`, or trigger condition timed out / failed |
| `6` | `PROBE_BUSY` | `PROBE_BUSY` | Probe is held by active daemon or external J-Link client |

When `--json` is set and an error occurs:
```json
{
  "ok": false,
  "exitCode": 4,
  "code": "SYMBOL_NOT_FOUND",
  "message": "no symbol named \"g_missing\""
}
```

## Daemon Coexistence (`--port 47110`)

When `haltd serve` (or VS Code Haltd debugging) is running, `haltd` probes `http://127.0.0.1:<port>/api/rpc` (`session.status`).
If a target is connected and `--no-daemon` is not set:
- `flash` -> `flash.reload`
- `read` -> `eval.read`
- `write` -> `eval.write`
- `wait-for` / `assert` -> `eval.truthy`
- `halt` / `go` / `reset` -> `target.halt` / `target.go` / `target.reset`
- `tasks` (without `--break-at` / `--dump-stack`) -> `target.tasks`
- `break-at` -> `target.breakAt`
- `info --fault` -> `session.fault`
- `capture` -> `timeline.applyBatch` (preserving active signals unless `--replace`) + direct `record.start` / `record.stop` + tolerant local export
- `rtt` -> `rtt.subscribe` + `rtt.read`

Use `haltd serve --ensure [--port 47110] [--dap-port 47111] [--json]` to spawn or verify a background daemon without holding a foreground terminal.

Endpoints exposed by `haltd serve`:
- DAP TCP: `127.0.0.1:47111`
- HTTP / WebUI / JSON-RPC: `http://127.0.0.1:47110` (`POST /api/rpc`)
- WebSocket stream + RPC: `ws://127.0.0.1:47110/ws` (see `docs/ws-protocol.md`)

## Subcommands & `--json` Schemas

### 1. Offline Commands (no probe required)

#### `haltd project [--dir <PATH>] [--json]`
Inspects `.haltd/project.yaml`, `.haltd/local.yaml`, `.haltd/timeline-presets.json`, `CMakePresets.json`, `CMakeLists.txt`, `Makefile`, and `*.ioc` (completely decoupled from `.vscode/`).
```json
{
  "ok": true,
  "root": "/path/to/repo",
  "device": "STM32F103C8",
  "family": "stm32f1",
  "interface": "SWD",
  "speedKhz": 4000,
  "probeKind": null,
  "probeSelector": null,
  "serial": null,
  "dll": null,
  "elf": "/path/to/build/firmware.elf",
  "elfExists": true,
  "elfMtimeMs": 1730000000000,
  "svd": null,
  "buildCommand": "cmake --build build",
  "projectYaml": "/path/to/repo/.haltd/project.yaml",
  "localYaml": null,
  "configSource": "project.yaml",
  "flash": "changed",
  "runToMain": true,
  "maskInterruptsOnStep": true,
  "vectorCatch": true,
  "freezeOnHalt": [],
  "activePreset": "Default",
  "presetSignals": 3,
  "discoveredElfs": [],
  "provenance": { "device": "project.yaml", "elf": "project.yaml" }
}
```

#### `haltd project init [--dir <PATH>] [--device <NAME>] [--elf <PATH>] [--interface <SWD|JTAG>] [--speed <KHZ>] [--probe <KIND>] [--serial <SELECTOR>] [--dll <PATH>] [--build <CMD>] [--force] [--json]`
Initializes `<dir>/.haltd/project.yaml` (team-shared config) and `.haltd/.gitignore` (`recordings/`, `runs/`, `state.json`, `local.yaml`). When `--probe`, `--serial`/`--selector`, or `--dll` is passed, writes those personal overrides under `probe:` in `.haltd/local.yaml` instead of `project.yaml`.

#### `haltd symbols [<ELF>] [OPTIONS] [--json]`
Uses `<ELF>` or falls back to `target.elf` in `.haltd/project.yaml`.
- Stats + lookups: `haltd symbols <ELF> [--no-cache] [--lookup <NAME>...] --json`
- Static layout tree: `haltd symbols <ELF> --inspect <EXPR> [--depth 3] [--max-children 64] --json`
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
      "children": [ ... ]
    },
    "leaves": [
      { "expr": "g_ctrl.kp", "type": "float", "address": "0x20000100", "rawAddress": 536871168, "size": 4, "bitRange": null, "scalarKind": "float" }
    ]
  }
  ```
- Scoped candidate disambiguation: `haltd symbols <ELF> --resolve <CAND1> [<CAND2> ...] --json`
- Global symbol listing: `haltd symbols <ELF> --list [--filter <SUBSTR>] [--limit 100] --json`
- Section & symbol size summary: `haltd symbols <ELF> --sizes [--top 20] --json`
- Full PT_LOAD region & DWARF symbol memory map: `haltd symbols [<ELF>] --map [--device <NAME>] [--max-symbols 2000] --json` (counts `.data` in both Flash LMA and RAM VMA, returning `regions`, `sections`, and file/line-attributed `symbols`)
- Unified visualizer rules: built-in rules (`std::array` incl. aliases/single-base wrappers `[i]`, `std::optional` `.has_value`/`.value`, `std::tuple` `[i]`, `Eigen::Matrix`/`Quaternion`, `units::unit_t`, `etl::*`) plus project rules from `.haltd/visualizers.lua` / `.haltd/project.yaml` / `--visualizer <FILE>` apply consistently across `symbols --inspect`, `read`, `write`, `wait-for`, `assert`, and `capture`.

#### `haltd devices [--filter <SUBSTR>] [--describe <DEVICE>] [--source <all|jlink|probe-rs>] [--json]`
Searches combined target catalogs or, with `--describe <DEVICE>`, strictly resolves one MCU and returns its hardware `memoryRegions`, `flashAlgorithms`, and `overlay` (`postConnect` writes and `freeze` peripherals with `DBGMCU` register addresses and bits).

#### `haltd export <FILE.hlrec> --csv <OUT.csv> [--zoh] [--series <NAME>...] [--absolute-time] [--json]`
Converts `.hlrec` recordings directly to CSV without a probe. Returns `{"ok": true, "hlrec": "...", "csv": "...", "rows": 2000}`.

#### `haltd record <list|save|export|prune> [OPTIONS] [--json]`
Manages per-project streaming-to-disk rolling and saved recordings under `<dir>/.haltd/recordings/` without needing a probe:
- `haltd record list [--dir <PATH>] [--json]` -> lists `rolling/` and `saved/*.hlrec` (`{"ok": true, "dir": "...", "recordings": [{"id", "label", "kind", "path", "status", "recovered", "spanSecs", "samples", "bytes", "segments", "modifiedUnixMs"}]}`).
- `haltd record save [--dir <PATH>] [--last 60s] [--out <FILE.hlrec>] [--json]` -> freezes `rolling/` (or its trailing `--last` duration window) to `saved/rolling-<unix>.hlrec` (`{"ok": true, "path": "...", "samples": ..., "bytes": ..., "recovered": false}`).
- `haltd record export <rolling|latest|FILE> --csv <OUT.csv> [--dir <PATH>] [--zoh] [--series <NAME>...] [--absolute-time] [--json]` -> exports the rolling buffer directly (zero temporary files), the newest saved recording (`latest`), or an explicit saved/path `.hlrec` to CSV (`{"ok": true, "target": "...", "csv": "...", "rows": ...}`).
- `haltd record prune [--dir <PATH>] [--keep-days 7] [--include-rolling] [--json]` -> removes `saved/*.hlrec` older than `--keep-days` (`0` deletes all saved files) and optionally `rolling/` (`{"ok": true, "deleted": ..., "freedBytes": ..., "paths": [...]}`).

#### `haltd skill install --target <claude|agents> [--global] [--dir <PATH>] [--force] [--json]`
Installs embedded `skills/haltd/` files into `.claude/skills/haltd/` or `.agents/skills/haltd/` (project-local by default unless `--global` is given).

### 2. Online Commands

#### `haltd info [--no-target] [--fault] [--elf <ELF>] [--dump-stack <FILE>] [CONN] [--json]`
With `--fault`, reads Cortex-M `CFSR`/`HFSR`/`MMFAR`/`BFAR`/`AFSR` and resolves fault PC/function/file:line if `--elf` is supplied.

#### `haltd flash [<ELF_OR_BIN>] [--no-run] [CONN] [--json]`
Programs changed flash sectors (inheriting `target.elf` from `.haltd/project.yaml` when `<ELF_OR_BIN>` is omitted) and resets target (`running` unless `--no-run`). Returns `{"ok": true, "file": "...", "elapsedMs": 420, "state": "running"}`.

#### `haltd read <EXPR_OR_0xADDR> [--elf <ELF>] [--count 1] [--width 1|2|4] [CONN] [--json]`
Non-halting read. Returns:
```json
{
  "ok": true,
  "target": "g_ctrl.kp",
  "value": "1.25",
  "type": "float",
  "address": "0x20000100",
  "rawHex": "0x3fa00000",
  "size": 4,
  "scalarKind": "float"
}
```

#### `haltd write <EXPR_OR_0xADDR> <VALUE> [--elf <ELF>] [--width 1|2|4] [--yes] [CONN] [--json]`
Requires `--yes` or `HALTD_ALLOW_WRITE=1`. Encodes scalars, floats, signed/unsigned ints, bools, bitfields, and enum names.

#### `haltd halt|go|reset [--halt] [CONN] [--json]`
Controls execution without detaching permanently.

#### `haltd break-at <FUNC_OR_FILE:LINE> [--elf <ELF>] [--timeout 5s] [--locals] [--backtrace] [--resume] [CONN] [--json]`
Sets a temporary hardware breakpoint (clears it on exit), resumes until hit or timeout (exit code `5`), and captures registers, unwound backtrace, and frame locals. `--elf` is optional when forwarding through an active daemon.

#### `haltd wait-for "<EXPR_COND>" [--elf <ELF>] [--timeout 5s] [--interval 20ms] [CONN] [--json]`
#### `haltd assert "<EXPR_COND>" [--elf <ELF>] [CONN] [--json]`
Evaluates C expressions (e.g. `"g_ready == 1 && g_err == 0"`). Returns exit code `0` on truthy (`!= 0`), `5` on false or timeout.

#### `haltd capture [--elf <ELF>] [--expr <E>...] [--addr <0xADDR:TYPE[N]>...] [--mode auto|hss|poll] [--rate 1000] --duration 2s [--trigger "<COND>"] [--trigger-timeout 5s] [--out out.csv] [--also-hlrec raw.hlrec] [--zoh] [--allow-partial] [--replace] [CONN] [--json]`
Captures one or more expressions and/or explicit SRAM address specs over HSS or polling, streaming directly to disk (`.csv` with 100 ms watermark ordering + ZOH, `.jsonl`, or `.hlrec`) so interrupted/disconnected captures preserve partial samples on disk.
- `--addr <0xADDR:TYPE[N]>` (repeatable) expands to typed pointer-cast expressions (e.g. `0x2000e040:f32` -> `*(float*)0x2000e040`, `0x2000e040:f32[6]` -> `((float*)0x2000e040)[0..5]`). Supported types: `f32`/`float`, `f64`/`double`, `u8`/`uint8_t`, `i8`/`int8_t`, `u16`/`uint16_t`, `i16`/`int16_t`, `u32`/`uint32_t`, `i32`/`int32_t`, `u64`/`uint64_t`, `i64`/`int64_t`, `bool` (array count `1..=64`).
- Pointer casts like `--expr "*(float*)0x2000e040"` or `--expr "((float*)0x2000e040)[2]"` are also supported directly (even if the primitive type has no DWARF entry in the ELF).
- `--elf` is inferred automatically from `.haltd/project.yaml` (`target.elf`) when omitted in a workspace, or required standalone for `--expr` outside a project; `--addr`-only capture may omit `--elf` when forwarding through a connected daemon.
- `--allow-partial`: exit with code `0` instead of `3` when partial data is preserved after a mid-capture probe disconnect (`"stopReason": "probe_disconnected"`, `"partial": true`).
- `--replace`: in daemon mode, replace existing WebUI Timeline series instead of preserving and cleaning up temporary capture series afterward.
Default output path (when `--out` is omitted) is `.haltd/runs/capture-<ts>.csv` (`t_s` + columns); extension `.hlrec` or `.jsonl` switches format; `--also-hlrec` saves raw `.hlrec` alongside CSV. Returns:
```json
{
  "ok": true,
  "partial": false,
  "stopReason": "completed",
  "out": "out.csv",
  "format": "csv",
  "alsoHlrec": null,
  "durationMs": 2000,
  "requestedRateHz": 1000,
  "actualRateHz": 1000.0,
  "samples": 5994,
  "dropped": 0,
  "rows": 1998,
  "series": [
    { "name": "g_ctrl.target", "mode": "hss", "rateHz": 1000.0 }
  ]
}
```

#### `haltd rtt [--elf <ELF>] [--channel 0] [--duration 2s] [--out rtt.log] [CONN] [--json]`
Captures RTT channel text/bytes for `--duration`.

#### `haltd rpc <METHOD> [PARAMS_JSON] [--json]`
Sends a raw JSON-RPC call to the running daemon (`http://127.0.0.1:<port>/api/rpc`).

For one-shot multi-region snapshot reads without multiple HTTP roundtrips, use `eval.readBatch` (1..=256 items; hex-address items run back-to-back in a single probe actor job):
```bash
haltd rpc eval.readBatch '{"items":[{"target":"0x2000e040","count":3,"width":4},{"target":"0x2000e790","count":1,"width":4}]}' --json
```
Returns `{"items":[{"ok":true,"target":"0x2000e040","address":"0x2000e040","width":4,"count":3,"values":[...],"hexValues":[...],"value":"...","rawHex":"..."}, ...]}`. Each item carries its own `"ok": true|false` and `"error"` on per-item failure.

To reload `.haltd/` and optional extra Lua visualizer files on a running daemon without restarting or dropping active series:
```bash
haltd rpc visualizers.reload '{"files":[".haltd/visualizers.lua"]}' --json
```
Returns `{"reloaded": 1}`.

### 3. Daemon Lifecycle & FreeRTOS Tasks

#### `haltd serve [--dap-port 47111] [--idle-exit-secs 30] [--ensure] [--json]`
Starts (or with `--ensure`, ensures reachability of) the shared background daemon.

#### `haltd tasks [--elf <ELF>] [--halt] [--backtrace] [--break-at <FUNCTION>] [--dump-stack <FILE>] [CONN] [--json]`
Lists FreeRTOS tasks (TCB, priority, state, stack base/free bytes) and optional per-task backtraces. When forwarding through an active daemon (without `--break-at` or `--dump-stack`), `--elf` is optional.
