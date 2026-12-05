# Haltd CLI Reference (0.8.6)

All subcommands accept global flags:
- `--json`: emit machine-readable JSON on `stdout` (progress/logs go to `stderr` only).
- `--port <PORT>` (`HALTD_PORT`, default `47110`): backend HTTP/WebSocket port for daemon forwarding.
- `--no-daemon`: do not forward to a running `haltd serve` daemon; return exit code `6` (`PROBE_BUSY`) if a daemon holds the probe.
- `--log <FILTER>` (`RUST_LOG`, default `warn`): tracing filter on `stderr`.

Common target connection flags (`[CONN]`):
- `--device <NAME>` (`HALTD_DEVICE`, default `STM32H723VG`)
- `--interface <swd|jtag>` (default `swd`)
- `--speed <KHZ>` (default `4000`)
- `--serial <NUM>` (optional J-Link serial number)
- `--dll <PATH>` (`HALTD_DLL`, optional path to `libjlinkarm.so` / `JLink_x64.dll`)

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
- `halt` / `go` / `reset` -> `target.halt` / `target.go` / `target.reset`
- `info --fault` -> `session.fault`
- `capture` -> `timeline.applyBatch` + `record.start` / `record.stop` + `record.export`
- `rtt` -> `rtt.subscribe` + `rtt.read`

Endpoints exposed by `haltd serve`:
- DAP TCP: `127.0.0.1:47111`
- HTTP / WebUI / JSON-RPC: `http://127.0.0.1:47110` (`POST /api/rpc`)
- WebSocket stream + RPC: `ws://127.0.0.1:47110/ws` (see `docs/ws-protocol.md`)

## Subcommands & `--json` Schemas

### 1. Offline Commands (no probe required)

#### `haltd project [--dir <PATH>] [--json]`
Inspects `.vscode/launch.json`, `.vscode/tasks.json`, `.haltd/project.yaml`, `.haltd/timeline-presets.json`, `CMakePresets.json`, `CMakeLists.txt`, `Makefile`, and `*.ioc`.
```json
{
  "ok": true,
  "root": "/path/to/repo",
  "device": "STM32F103C8",
  "family": "stm32f1",
  "interface": "SWD",
  "speedKhz": 4000,
  "elf": "/path/to/build/firmware.elf",
  "elfExists": true,
  "svd": null,
  "preLaunchTask": "CMake Build",
  "buildCommand": "cmake --build build",
  "activePreset": "Default",
  "presetSignals": 3
}
```

#### `haltd symbols <ELF> [OPTIONS] [--json]`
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

#### `haltd export <FILE.hlrec> --csv <OUT.csv> [--zoh] [--series <NAME>...] [--absolute-time] [--json]`
Converts `.hlrec` recordings directly to CSV without a probe. Returns `{"ok": true, "hlrec": "...", "csv": "...", "rows": 2000}`.

#### `haltd skill install --target <claude|agents> [--project | --global] [--dir <PATH>] [--force] [--json]`
Installs embedded `skills/haltd/` files into `.claude/skills/haltd/` or `.agents/skills/haltd/`.

### 2. Online Commands

#### `haltd info [--no-target] [--fault] [--elf <ELF>] [--dump-stack <FILE>] [CONN] [--json]`
With `--fault`, reads Cortex-M `CFSR`/`HFSR`/`MMFAR`/`BFAR`/`AFSR` and resolves fault PC/function/file:line if `--elf` is supplied.

#### `haltd flash <ELF_OR_BIN> [--no-run] [CONN] [--json]`
Programs changed flash sectors and resets target (`running` unless `--no-run`). Returns `{"ok": true, "file": "...", "elapsedMs": 420, "state": "running"}`.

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

#### `haltd break-at <FUNC_OR_FILE:LINE> --elf <ELF> [--timeout 5s] [--locals] [--backtrace] [--resume] [CONN] [--json]`
Sets a temporary hardware breakpoint (clears it on exit), resumes until hit or timeout (exit code `5`), and captures registers, unwound backtrace, and frame locals.

#### `haltd wait-for "<EXPR_COND>" --elf <ELF> [--timeout 5s] [--interval 20ms] [CONN] [--json]`
#### `haltd assert "<EXPR_COND>" --elf <ELF> [CONN] [--json]`
Evaluates C expressions (e.g. `"g_ready == 1 && g_err == 0"`). Returns exit code `0` on truthy (`!= 0`), `5` on false or timeout.

#### `haltd capture --elf <ELF> --expr <E>... [--mode auto|hss|poll] [--rate 1000] --duration 2s [--trigger "<COND>"] [--trigger-timeout 5s] [--out out.csv] [--also-hlrec raw.hlrec] [--zoh] [CONN] [--json]`
Captures one or more expressions over HSS or polling. Default output is CSV (`t_s` + columns); extension `.hlrec` or `.jsonl` switches format; `--also-hlrec` saves raw `.hlrec` alongside CSV. Returns:
```json
{
  "ok": true,
  "out": "out.csv",
  "format": "csv",
  "alsoHlrec": null,
  "durationMs": 2000,
  "requestedRateHz": 1000,
  "actualRateHz": 1000.0,
  "samples": 5994,
  "dropped": 0,
  "series": [
    { "name": "g_ctrl.target", "mode": "hss", "rateHz": 1000.0 }
  ]
}
```

#### `haltd rtt [--elf <ELF>] [--channel 0] [--duration 2s] [--out rtt.log] [CONN] [--json]`
Captures RTT channel text/bytes for `--duration`.

#### `haltd rpc <METHOD> [PARAMS_JSON] [--json]`
Sends a raw JSON-RPC call to the running daemon (`http://127.0.0.1:<port>/api/rpc`).
