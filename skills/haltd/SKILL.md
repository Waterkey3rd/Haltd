---
name: haltd
description: >-
  Multi-probe embedded firmware workflow (J-Link, CMSIS-DAP v2, ST-Link, XR-DAP)
  via haltd CLI (no MCP): project discovery, offline ELF symbol and memory-map
  inspection, incremental flashing, breakpoint/HardFault/FreeRTOS diagnostics,
  high-speed variable capture, Linux USB udev setup, and closed-loop hardware
  verification. Use when building STM32/ARM firmware, checking symbols or memory
  maps offline, discovering probes, flashing, reading or writing target
  variables, capturing HSS/ProbeTimed/RTT traces, or running iterative
  hardware-in-the-loop tuning and tests.
metadata:
  version: "0.10.1"
  min_haltd_version: "0.10.1"
---

# Haltd Multi-Probe Embedded Workflow

Always prefer machine-readable `--json` output, inspect exit codes, and never
touch the probe during offline stages (`build`, `project`, `devices`,
`symbols`). No MCP server is required: use `haltd` CLI commands and the stdlib
Python scripts in `scripts/`.

## Step 0: Version Check & Auto-Update Request (Mandatory First Step)

Before running project or hardware commands in a session, verify that this skill
(`metadata.version: 0.10.1`) matches the installed `haltd` binary:

1. Run `haltd skill check --json` (if this skill was loaded from a custom
   directory, pass `--path <skill-dir>`).
   - If an older `haltd` does not recognize `skill check`, fall back to
     `haltd --version` and compare against `0.10.1`.
2. Act on the check result:
   - **`status == "up_to_date"`** (and `haltdVersion == "0.10.1"`): proceed.
   - **`status == "outdated"` or `"modified"`** (`haltd` is newer than the
     installed skill, or skill files drifted): **stop and ask the user to update
     the installed skill**. Report `skillVersion` vs `haltdVersion`, the
     installed path, and the exact `recommendedAction` (for example
     `haltd skill update --target <agent>` or `haltd skill update --path <dir>`).
     Once the user approves, run the update and re-read the updated `SKILL.md`
     before continuing.
   - **`status == "newer_skill"`** (or legacy `haltd` lacks `skill check`,
     meaning `haltd` is older than this skill): **stop and ask the user to
     upgrade the `haltd` binary** (VS Code VSIX, GitHub Release, or
     `cargo install`) before invoking flags not supported by the older binary.
   - **`haltd` not found**: ask the user to add `haltd` (or the VS Code
     extension's bundled binary) to `PATH` or pass `--haltd <PATH>`.

## Probe Backends & Capability Matrix

| Backend | Selection (`--probe` / `--selector`) | Target Resolution | Sampling (`capture --mode`) | Key Constraints |
|---|---|---|---|---|
| **J-Link** | `jlink` / numeric serial (e.g. `69402581`) | Passthrough to DLL | `auto` → **HSS** (up to 1 kHz) | Requires SEGGER DLL (`HALTD_DLL` / default path); supports native RTT (`haltd rtt`) & FlashBP |
| **CMSIS-DAP v2 / ST-Link** | `probe-rs` / `VID:PID[:SN]` | **Strict** exact part or unique package alias | `auto` → **HostPoll** | No DLL needed; differential flash; attach/release clears HW breakpoints; no native RTT |
| **XR-DAP-S3 (Wired / 1:1 Radio)** | `xrdap` / `usb:<SN>` | **Strict** exact part or unique package alias | `auto` → **ProbeTimed** HW sampler | **Daemon-only** (must forward via running daemon/DAP session); differential flash on UID-mapped STM32 (`F1/F2/F4/F7/G4/L4/H7`); no native RTT / Pin reset |
| **XR-DAP Wi-Fi TCP (Preview)** | `xrdap` / `mdns:<SN>` or `tcp:<host[:port]>` | **Strict** | `auto` → **ProbeTimed** (`HALTD_XRDAP_TCP_DEPTH=1..=4`, default `1`) | **Daemon-only**; slower & jitter-sensitive; TCP flash requires `mdns:<SN>` or `tcp:` + `probe.expectedSerial` |

- **Linux USB permissions**: if `haltd probe list --json` shows
  `"permissionDenied": true` (or online commands fail with exit `2` /
  `PROBE_PERMISSION_DENIED`), run `haltd probe udev status --json` and ask the
  user to install rules via `sudo haltd probe udev install` (covers XR-DAP,
  CMSIS-DAP v2, and ST-Link; J-Link rules are installed by SEGGER software or
  via `--with-jlink`).
- **Strict forwarding guard**: when a daemon is running on `--port 47110`,
  explicit `--device`, `--probe`, `--serial`/`--selector`, or `--dll` flags must
  match the active daemon session; mismatches fail with exit `6` (`PROBE_BUSY`)
  instead of touching the wrong board.

## Closed-Loop Workflow

1. **Discover project, probe & MCU** (offline + passive scan):
   - `haltd project --json` resolves `device`, `elf`, `interface`, `speedKhz`,
     `probeKind`, `probeSelector`, `dll`, `svd`, `buildCommand`, `freezeOnHalt`,
     `discoveredElfs`, and `provenance` from `.haltd/project.yaml`,
     `.haltd/local.yaml`, CMake/Makefile, and `*.ioc`.
   - `haltd probe list --json` (add `--lan` only when discovering LAN XR-DAP);
     persist the chosen probe to `.haltd/local.yaml` via
     `haltd probe select --kind <KIND> --selector <SEL> --json` (or `--auto`).
   - For `probe-rs` / `xrdap`, verify the exact part name and `DBGMCU` freeze
     bits via `haltd devices --filter <pat> --json` and
     `haltd devices --describe <dev> --json`.
   - Bootstrap missing config with
     `haltd project init --device <DEV> --elf <ELF> [--probe <KIND> --selector <SEL>] --json`,
     and update individual fields without stripping comments via
     `haltd project set --device <DEV> --flash changed --json` (or `--patch-json`).
   - Resolve or download CMSIS-SVD files offline/online via
     `haltd svd resolve <DEV> --json` and `haltd svd fetch <DEV> --json`.
2. **Build offline**:
   Run the native build (`cmake --build --preset Debug` or `make -j`) and fix
   compiler diagnostics before touching hardware.
3. **Inspect symbols & memory map offline**:
   - `haltd symbols --inspect <expr> --depth 3 --json` verifies exact
     addresses, types, sizes, and `plottable` leaves.
   - `haltd symbols --map [--device <dev>] --json` audits PT_LOAD Flash/RAM
     regions (`.data` counted in both LMA & VMA) and DWARF symbol attribution;
     use `--list` or `--sizes` for quick filtering.
4. **Flash & reset** (`haltd flash --json`):
   Sector-level differential flash on all supported backends. Transparently
   forwards via `POST /api/rpc` when a daemon owns the probe (required for
   XR-DAP) unless `--no-daemon` is passed.
5. **Snapshot / Fault / FreeRTOS check**:
   - Quick read: `haltd read <expr> --json` (or `haltd rpc eval.readBatch` for
     multi-address single-roundtrip snapshots).
   - Breakpoint snapshot: `haltd break-at <func|file:line> --locals --backtrace --json`.
   - Fault & RTOS: `haltd info --fault --json` / `haltd tasks --backtrace --json`.
6. **Capture trace** (`scripts/capture.py` or `haltd capture --mode auto`):
   Streams directly to disk (`.csv` with 100 ms watermark + ZOH, `.jsonl`, or
   `.hlrec`; default `--out` is `.haltd/runs/capture-<ts>.csv`). Partial data
   stays flushed on disconnect (`"partial": true`, exit `3` unless
   `--allow-partial`). Recover the daemon's 5-minute buffer offline via
   `haltd record save` / `haltd record export rolling`.
7. **Analyze metrics** (`scripts/analyze.py`):
   Computes `rise_time_s`, `overshoot_pct`, `settling_time_s`,
   `steady_state_error`, `rms_noise`, `min`, `max`, `mean` and evaluates
   `verify.yaml` assertions (`0` = pass, `5` = assertion failed).
8. **Iterate or stop**:
   - **Parameter tuning** (within `verify.yaml` `safety.writable_bounds` and
     `reference/safety.md`): `haltd write <expr> <val> --yes --json`, then
     re-run steps 6–7.
   - **Firmware change**: edit code and repeat from step 2.
   - **Stop immediately** when assertions pass, a HardFault occurs, iteration
     cap (default 5) is reached, or actuator/power-stage motion needs human
     confirmation.

## CLI Quick Reference

| Task | Command |
|---|---|
| Skill version check / update | `haltd skill check --json` / `haltd skill update --json` |
| Install skill (agent / custom) | `haltd skill install --target <claude\|agents\|codex\|cursor\|gemini\|copilot\|windsurf\|opencode>` or `--path <DIR>` |
| List probes (+ optional LAN) | `haltd probe list [--lan] [--timeout-ms 1500] --json` |
| Select / bind local probe | `haltd probe select (--auto \| --kind <k> --selector <s>) [--dry-run] --json` |
| XR-DAP local Wi-Fi status | `haltd probe xrdap wifi status --selector usb:<SN>\|serial:<port> --json` |
| Linux USB udev status / install | `haltd probe udev status --json` / `sudo haltd probe udev install` |
| Search / describe target MCU | `haltd devices --filter <pat> --source <all\|jlink\|probe-rs> --json` / `--describe <dev>` |
| Project init / inspect / edit | `haltd project init --device <dev> --elf <elf> --json` / `haltd project --json` / `haltd project set [--device <d>] [--flash <m>] [--patch-json <j>] --json` |
| Resolve / fetch CMSIS-SVD | `haltd svd resolve <dev> --json` / `haltd svd fetch <dev> [--mirror <url>] --json` |
| Offline symbols & memory map | `haltd symbols --inspect <expr> --depth 3 --json` / `--map [--device <dev>] --json` / `--sizes --json` |
| Incremental flash | `haltd flash [<elf>] [--no-run] --json` |
| Non-halting read / gated write | `haltd read <expr\|0xADDR> --json` / `haltd write <expr\|0xADDR> <val> --yes --json` |
| Run control & breakpoint | `haltd halt\|go\|reset [--halt] --json` / `haltd break-at <loc> --locals --backtrace --json` |
| Condition wait / assert | `haltd wait-for "<cond>" --timeout 2s --json` / `haltd assert "<cond>" --json` |
| Streaming capture | `haltd capture --expr a --addr 0x2000e040:f32[3] --mode auto --rate 1000 --duration 2s [--allow-partial] --json` |
| Rolling recordings & export | `haltd record list\|save\|export\|prune --json` / `haltd export rec.hlrec --csv out.csv --zoh --json` |
| Stats, search & FFT (daemon) | `haltd rpc timeline.stats\|timeline.search\|analysis.spectrum '<params_json>' --json` |
| RTT (J-Link) / Fault / Tasks | `haltd rtt --channel 0 --duration 2s --json` / `haltd info --fault --json` / `haltd tasks --backtrace --json` |
| Daemon RPC passthrough | `haltd rpc <method> '<params_json>' --json` |

## Sampling Strategy & C++ Container Rules

- **Prefer `haltd capture --mode auto` over polling `haltd read` / `eval.read`**:
  HTTP RPC polling reaches only ~5–30 Hz with cross-call skew, whereas
  `capture --mode auto` automatically selects the probe's fastest supported
  engine (J-Link HSS, XR-DAP hardware `ProbeTimed`, or `HostPoll`). Reserve
  `haltd read` and `eval.readBatch` for one-shot snapshots.
- **Built-in + `.haltd/visualizers.lua` rules**: cover `std::array` (aliases &
  single-base wrappers `[i]`), `std::optional`, `std::tuple`, `Eigen::Matrix` /
  `Quaternion`, `units::unit_t`, and `etl::*` across `symbols --inspect`,
  `read`, `write`, `wait-for`, `assert`, `capture`, and VS Code. Pass
  `--visualizer <FILE>` (or call `visualizers.reload`) for custom containers.
- **Zero-config `--addr` fallback**: if a dynamic container cannot be resolved
  offline, grab `rawAddress` from `symbols --inspect` and stream via
  `haltd capture --addr 0xADDR:f32[N]` or `--expr "*(float*)0xADDR"`.
- **SWD asynchronous tearing**: SWD sampling reads SRAM asynchronously while the
  CPU executes, so isolated single-frame mid-tick outliers can occur; screen for
  single-tick glitches in analysis, or pack an atomic telemetry struct over
  `haltd rtt` (J-Link) when strict same-tick atomicity is required.
- **`.haltd/` SSOT layout**: commit `project.yaml`, `rtt.yaml`,
  `visualizers.lua`, `timeline-presets.json`; `.haltd/.gitignore` automatically
  excludes `local.yaml` (personal `probe.kind`/`selector`/`dll`), `state.json`,
  `recordings/` (`rolling/` + `saved/`), and `runs/`.

## Exit Codes

- `0`: success (or `--allow-partial` capture after disconnect; or all `assert` / `wait-for` / `skill check` / `analyze.py` checks passed)
- `1`: CLI usage, invalid argument, or write-gate error
- `2`: probe not found, connection failed, or Linux USB `PROBE_PERMISSION_DENIED`
- `3`: target / flash / memory access error, unsupported backend capability, or mid-capture disconnect (partial data kept on disk)
- `4`: symbol not found or ambiguous
- `5`: timeout, assertion failed, or `haltd skill check` mismatch (`wait-for`, `assert`, `break-at`, `skill check`, `analyze.py`)
- `6`: probe busy or active daemon session mismatch (`--no-daemon` or mismatched explicit `--device`/`--probe`/`--selector`)

## Safety & Reference Routing

- **Mandatory before `haltd write`, `halt`, `break-at`, or motor/power tests**:
  read `reference/safety.md` and check `haltd devices --describe <dev> --json`
  for `overlay.freeze` (`DBGMCU` timer freeze bits) before halting live PWM.
- **Full flags, JSON schemas & daemon RPCs**: read `reference/cli.md`.
- **End-to-end recipes** (multi-probe setup, Linux udev, memory map audit, PID
  tuning, custom visualizers): read `reference/workflows.md`.
