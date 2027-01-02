---
name: haltd
description: >-
  Multi-probe embedded firmware workflow (J-Link, CMSIS-DAP v2, ST-Link, XR-DAP)
  via haltd v2 CLI (no MCP): project discovery, offline ELF symbol and memory-map
  inspection, incremental flashing, breakpoint/HardFault/FreeRTOS diagnostics,
  high-speed HLREC v3 capture & offline analysis, probe-free live external
  sources & unified plugins (haltd-plugin.yaml / live+offline operators), Linux
  USB udev setup, and closed-loop hardware verification. Use when building
  STM32/ARM firmware, checking symbols or memory maps offline, discovering
  probes, flashing, reading or writing target variables, capturing
  HSS/ProbeTimed/RTT traces, connecting standard DAP editors and WebUI, writing or testing Haltd plugins/decoders/sources,
  or running iterative hardware-in-the-loop tuning and tests.
metadata:
  version: "0.10.3"
  min_haltd_version: "0.10.3"
---

# Haltd v2 Multi-Probe Embedded Workflow

Always prefer machine-readable `--json` output, inspect exit codes, and never
touch the probe during offline stages (`build`, `project`, `devices`,
`symbols`, `analyze`, `tool`, `compat`, `export`). No MCP server is required:
use `haltd` CLI commands and the stdlib Python scripts in `scripts/`.

## Step 0: Version Check & Auto-Update Request (Mandatory First Step)

Before running project or hardware commands in a session, verify that this skill
(`metadata.version: 0.10.3`) matches the installed `haltd` binary:

1. Run `haltd skill check --json` (if this skill was loaded from a custom
   directory, pass `--path <skill-dir>`).
   - If an older `haltd` does not recognize `skill check`, fall back to
     `haltd --version` and compare against `0.10.3`.
2. Act on the check result:
   - **`status == "up_to_date"`** (and `haltdVersion == "0.10.3"`): proceed.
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

Run `haltd tool pack-matrix --json` for the live per-axis verification matrix
(`identify`, `connect`, `uid`, `debug`, `flash`).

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
- **Prefer a long-lived connection / persistent attach over repeated attach/disconnect**:
  - Keep a single daemon / DAP debug session attached across inspection,
    capture, and tuning steps instead of repeatedly running standalone CLI
    attach/disconnect invocations. Even a non-halting J-Link attach briefly
    halts the target MCU on connect, which can disrupt real-time control loops;
    staying attached through the running daemon avoids repeated attach halts.
- **Mandatory user confirmation before flashing**:
  - **ALWAYS ask the user and get explicit approval before running any flash
    operation** (`haltd flash`, `haltd/reload`, or editor Build & Reload). Never
    flash firmware autonomously without the user explicitly agreeing first.
- **Brokered v2 daemon forwarding (`--port 47210`)**:
  - When a v2 daemon owns the probe on port `47210` (DAP on `47211`), explicit
    `--device`, `--probe`, `--serial`/`--selector`, or `--dll` flags must match
    the active daemon session; mismatches fail with exit `6` (`PROBE_BUSY`).
  - `read` (supports both plain RAM and peripheral/SCS registers), `wait-for`,
    `assert`, `capture`, `info` (status only), and `rtt` forward through the
    brokered v2 RPC surface (`read.ram`, `read.truthy`, `plan.admit` +
    `run.start`/`run.stop`, `rtt.read`). Verify recorded data from the sealed summary.
  - `write` forwards through `param.request` / `param.write` (requires a
    controller parameter grant when a debugger owns control), and `halt`/`go`/
    `reset` submit a one-time `control.request` awaiting WebUI/CLI approval
    (`"executed": false` until approved).
  - Approval-gated DAP actions (`flash`, `break-at`, `info --fault`,
    `info --dump-stack`, `tasks`) submit an `action.request` ticket for WebUI
    approval (pass `--wait 60s` to block until approved), or run standalone when
    no daemon holds the probe.

## Standard DAP editors and WebUI

For Winc or another editor without custom DAP, use `haltd dap` with the
project's `workspaceFolder` and `webControl: true` in launch/attach arguments.
In Winc 0.4.0, declare both arguments in the debugger’s `commonArguments`.
Use a build preset command in `.winc/run.json` only for launch. Keep the
clangd database and `target.elf` on that same preset. Restart reruns the entry.
For a missing CMakeCache, compare the toolbar build directory with the preset
binaryDir before assuming a stale Windows cache. Run the named Configure and Build
presets. Check for an explicit clangd `--compile-commands-dir` overriding `.clangd`.
Keep user-wide editor settings intact for a project-only fix. Check machine-local
probe selection before attaching, especially after switching from ST-Link to J-Link.
Prefer attach for a no-flash check. Winc plugin 0.2.0 opens the paired browser
automatically. In local C/C++ files Ctrl+Alt+G sends an expression to Timeline
and Ctrl+Alt+W to Live Watch. VS Code keeps Ctrl+G and Ctrl+W.
See [host integration](reference/cli.md#paired-workbench) for troubleshooting.

Keep pairing links and keys out of transcripts and scripts. They authorize
interactive views. CLI writes and control requests still follow the brokered
workflow above. Never infer execution from a pending approval.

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
4. **Flash & reset** (**ask user for explicit confirmation first**; `haltd flash [--wait 60s] --json` or Build & Reload `F6` in DAP):
   Sector-level differential flash on all supported backends. Never flash without
   explicit user agreement.
5. **Snapshot / Fault / FreeRTOS check**:
   - Quick read: `haltd read <expr|0xADDR> --json` (brokered `read.ram` in daemon mode; reads both RAM and peripheral/SCS registers).
   - Breakpoint snapshot: `haltd break-at <func|file:line> --locals --backtrace [--wait 60s] --json`.
   - Fault & RTOS: `haltd info --fault [--wait 60s] --json`, `haltd info --dump-stack out.json [--wait 60s]`, and `haltd tasks [--backtrace] [--wait 60s] --json` submit approval tickets in daemon mode (full unwound fault PC/line, `tasks --backtrace`, and `--dump-stack` require target halted; non-halting SCS/TCB reads work while running).
6. **Capture trace** (`scripts/capture.py` or `haltd capture --mode auto`):
   Streams directly to disk (`.csv` with 100 ms watermark + ZOH, `.jsonl`, or an
   immutable **HLREC v3 Run** directory under `.haltd/runs/`; default `--out` is
   `.haltd/runs/capture-<ts>.csv`). Partial data stays flushed on disconnect
   (`"partial": true`, exit `3` unless `--allow-partial`). Inspect or convert
   sealed HLREC v3 Runs offline via `haltd export`, `haltd analyze`, and
   `haltd compat inspect`.
7. **Analyze metrics** (`scripts/analyze.py` or `haltd analyze`):
   `scripts/analyze.py` computes `rise_time_s`, `overshoot_pct`,
   `settling_time_s`, `steady_state_error`, `rms_noise`, `min`, `max`, `mean`
   and evaluates `verify.yaml` assertions (`0` = pass, `5` = assertion failed).
   `haltd analyze` runs offline read-only operators (FFT, statistics, protocol
   decode, run-to-run diff) directly over sealed HLREC v3 Runs / Bundles.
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
| Incremental flash | `haltd flash [<elf>] [--no-run] [--wait 60s] --json` |
| Non-halting read / gated write | `haltd read <expr\|0xADDR> --json` / `haltd write <expr\|0xADDR> <val> --yes [--wait 30s] --json` |
| Run control & breakpoint | `haltd halt\|go\|reset [--halt] [--wait 30s] --json` / `haltd break-at <loc> --locals --backtrace [--wait 60s] --json` |
| Condition wait / assert | `haltd wait-for "<cond>" --timeout 2s --json` / `haltd assert "<cond>" --json` |
| Streaming capture | `haltd capture --expr a --addr 0x2000e040:f32[3] --mode auto --rate 1000 --duration 2s [--allow-partial] --json` |
| Offline HLREC v3 export & analysis | `haltd export <RUN_DIR> --csv out.csv --zoh --json` / `haltd analyze fft\|run-operator\|diff ... --json` |
| Cortex-M disassembly and instruction stepping | See `reference/plugins.md` for the optional Thumb decoder. Use paired WS for explicit running Flash snapshots. DAP instruction steps work independently. |
| Plugin scaffold, list & self-test | `haltd plugin init <DIR> --role <source\|operator\|tool\|pack> --json` / `haltd plugin list --json` / `haltd plugin test <DIR> --json` |
| Offline compat & Pack matrix | `haltd compat inspect <RUN_OR_BUNDLE> --json` / `haltd tool pack-matrix --json` |
| Stats, search & FFT (daemon) | `haltd rpc timeline.stats\|timeline.search\|analysis.spectrum '<params_json>' --json` |
| RTT (J-Link) / Fault / Tasks | `haltd rtt --channel 0 --duration 2s --json` / `haltd info --fault [--wait 60s] --json` / `haltd tasks [--backtrace] [--wait 60s] --json` |
| Daemon vs standalone note | Prefer staying attached to a long-lived daemon/DAP session rather than repeatedly attaching (J-Link attach briefly halts the MCU). When DAP owns control (`controller: true`), `halt`/`go`/`reset`/`write`/`flash`/`break-at`/`info --fault`/`info --dump-stack`/`tasks` all submit approval tickets to the WebUI Approvals panel (pass `--wait <dur>` to block). When `controller: false` (explicit Run holding probe), mutating actions return exit `6`; `--visualizer` applies in standalone mode only. |
| Daemon RPC passthrough | `haltd rpc <method> '<params_json>' --json` |

## Sampling Strategy & C++ Container Rules

- **Prefer `haltd capture --mode auto` over polling `haltd read`**:
  HTTP RPC polling reaches only ~5–30 Hz with cross-call skew, whereas
  `capture --mode auto` automatically selects the probe's fastest supported
  engine (J-Link HSS, XR-DAP hardware `ProbeTimed`, or `HostPoll`). Reserve
  `haltd read` for one-shot snapshots.
- **Zero-Lua built-in + `.haltd/visualizers.yaml` declarative rules**: cover
  `std::array` (aliases & single-base wrappers `[i]`), `std::optional`,
  `std::tuple`, `Eigen::Matrix` / `Quaternion`, `units::unit_t`, and `etl::*`
  across `symbols --inspect`, `read`, `write`, `wait-for`, `assert`, `capture`,
  and VS Code. Pass `--visualizer <FILE.yaml|json>` (or call
  `visualizers.reload`) for custom declarative rules — there is no Lua runtime.
- **Zero-config `--addr` fallback**: if a dynamic container cannot be resolved
  offline, grab `rawAddress` from `symbols --inspect` and stream via
  `haltd capture --addr 0xADDR:f32[N]` or `--expr "*(float*)0xADDR"`.
- **SWD asynchronous tearing**: SWD sampling reads SRAM asynchronously while the
  CPU executes, so isolated single-frame mid-tick outliers can occur; screen for
  single-tick glitches in analysis, or pack an atomic telemetry struct over
  `haltd rtt` (J-Link) when strict same-tick atomicity is required.
- **`.haltd/` SSOT layout**: commit `project.yaml`, `rtt.yaml`,
  `visualizers.yaml`, `timeline-presets.json`; `.haltd/.gitignore` automatically
  excludes `local.yaml` (personal `probe.kind`/`selector`/`dll`), `state.json`,
  and `runs/` (sealed HLREC v3 Runs & captures).

## Exit Codes

- `0`: success (or `--allow-partial` capture after disconnect; or all `assert` / `wait-for` / `skill check` / `analyze.py` checks passed)
- `1`: CLI usage, invalid argument, or write-gate error
- `2`: probe not found, connection failed, or Linux USB `PROBE_PERMISSION_DENIED`
- `3`: target / flash / memory access error, unsupported backend capability, or mid-capture disconnect (partial data kept on disk)
- `4`: symbol not found or ambiguous
- `5`: timeout, assertion failed, or `haltd skill check` mismatch (`wait-for`, `assert`, `break-at`, `skill check`, `analyze.py`)
- `6`: probe busy or active daemon session mismatch (`--no-daemon`, exclusive command while daemon owns probe, or mismatched explicit `--device`/`--probe`/`--selector`)

## Safety & Reference Routing

- **Mandatory before `haltd flash`, `haltd write`, `halt`, `break-at`, or motor/power tests**:
  always get explicit user confirmation before flashing, read
  `reference/safety.md`, and check `haltd devices --describe <dev> --json`
  for `overlay.freeze` (`DBGMCU` timer freeze bits) before halting live PWM.
- **Full flags, JSON schemas & daemon RPCs**: read `reference/cli.md`.
- **Plugin, live external source & operator development** (`haltd-plugin.yaml`, `haltd plugin init|list|test`, `source.*`/`timeline.push`, live+offline `ReadOnlyOperator`, 4-view Timeline & external overlays/packs): read `reference/plugins.md`.
- **End-to-end recipes** (multi-probe setup, Linux udev, memory map audit, PID
  tuning, declarative visualizers, HLREC v3 analysis, plugin/live source loop): read `reference/workflows.md`.
