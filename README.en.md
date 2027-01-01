<p align="center">
  <img src="assets/logo.svg" alt="haltd" width="460" />
</p>

<p align="center">
  <a href="README.md">中文</a> | <strong>English</strong>
</p>

# Haltd

An open-source multi-probe debug backend (**J-Link / probe-rs / XR-DAP**), VS Code extension, and CLI tool for STM32 (ARM Cortex-M), built around a unified v2 resident daemon + single-authority `ControlBroker` + DAP + WebSocket data-channel architecture.

## Architecture Highlights (v2)

- **Single unified v2 channel & ports**: the daemon listens on HTTP/WS `127.0.0.1:47210` and DAP `127.0.0.1:47211`, uses extension ID `WaterKeyqwq.haltd-embedded`, workspace directory `.haltd/`, and cache root `~/.cache/haltd/`. Build release bundles directly via `bash scripts/build-release.sh` (or `scripts\release-windows.ps1` on Windows).
- **Single-authority hardware arbitration**: run control (`control.request`), bounded parameter tuning (`param.request`/`param.write`), controlled tool transactions (`tool.*`), and plain-RAM reads (`read.ram`) all pass through `ControlBroker` stamped with `sessionId`, `generation`, and `firmwareDigest`. VS Code and standard DAP editors share a [paired workbench](docs/webui.en.md) with native RTT input, live tuning, CPU control and an SVD inspector.
- **Explicit immutable HLREC v3 Runs & zero Lua**: recordings persist as immutable HLREC v3 Runs under `.haltd/runs/` (`run_manifest.json` + `blake3`-sealed segments) and portable offline Bundles v1. C++ type visualizers are pure zero-Lua declarative rules (`.haltd/visualizers.yaml`) with no embedded script runtime.
- **Architecture-neutral plugin ecosystem & probe-free live streams**: unified `haltd-plugin.yaml` manifests (`source` / `operator` / `tool` / `pack`, 64-bit clean for future RISC-V targets) with probe-free live injection (`source.*` / `timeline.push` / 8B-aligned binary WS frames), live + offline isomorphic Python/Rust `ReadOnlyOperator` plugins mounted directly onto the main Timeline (`Waveform`/`Span`/`Table`/`DiagnosticCard` + sandboxed iframe panels), optional trusted frontend themes & ES-module UI extensions (`ui.styles` / `ui.extension` / `UiExtensionRegistry`), workspace `blake3` trust pinning, `haltd plugin init / list / test`, and zero-code external MCU pack/overlay loading.
- **Honest per-backend verification matrix**: J-Link, `probe-rs` (ST-Link / CMSIS-DAP v2), and XR-DAP (wired / 1:1 radio / TCP preview) are all enabled on v2; inspect real per-axis verification status (`identify`, `connect`, `uid`, `debug`, `flash`) at any time via `haltd tool pack-matrix`.

## Overview

`Haltd` is developed as an **open-source alternative to Ozone**. It combines fast large-ELF symbol caching, `-O2` stepping, HardFault decoding, FreeRTOS awareness, 1 kHz live waveform plotting, offline read-only analysis, and structured RTT decoding in VS Code and scriptable CLI workflows:

- **Smooth `-O2` debugging**: handles optimized code stepping, inline virtual stack frames, and `<optimized out>` reporting cleanly.
- **Non-intrusive live observation**: inspect Live Watch variables (with controller-approved bounded tuning), plot 1 kHz HSS / ProbeTimed / polled waveforms in Timeline, and stream decoded RTT logs without halting the MCU—alongside regular breakpoints, HardFault diagnosis, and FreeRTOS task inspection.
- **Fast ELF loading & Guarded Build & Reload**: parallel DWARF indexing with on-disk `blake3` caching keeps large-ELF startup sub-second, and `F6` performs UID-verified differential sector flashing with fail-closed recovery protection.
- **Consistent Linux & Windows workflow**: lightweight, open-source, and scriptable across both platforms.

Shared in the spirit of open-source exchange (not commercial software). Due to limited hardware on hand, not every MCU or probe variant could be tested—issue reports, real-hardware test results, and PRs adding device profiles (`devices/*.yaml`) are warmly welcome.

---

## Platform & Hardware Status

Run `haltd tool pack-matrix` for the live per-axis verification matrix:

| Target / Component | Status | Notes |
|---|---|---|
| **Operating Systems** | Linux x64 / Windows x64 | Linux x64 fully verified; Windows x64 cross-build and `#[cfg(windows)]` paths ready, v2 desktop HIL ongoing |
| **J-Link Probes** | Verified on v2 (V9) | All 5 axes verified on hardware; 1 kHz HSS, native RTT, FlashBP, 30-min soak, and unplug/power-cut quarantine/recovery passed |
| **`probe-rs` (ST-Link)** | Enabled on v2 (partial HIL) | ST-Link V2 + F103 passed identify/connect/UID/step/poll/reload smoke; full v2 gates ongoing |
| **`probe-rs` (CMSIS-DAP v2)** | Enabled on v2 (unverified) | Does not inherit J-Link claims; awaiting full 5-axis hardware verification |
| **XR-DAP-S3 (Wired / 1:1 Radio)** | Enabled on v2 (re-verification pending) | Daemon-exclusive, hardware-timed `ProbeTimed` sampling, and UID-mapped STM32 differential flashing |
| **XR-DAP Wi-Fi TCP (`tcp:` / `mdns:`)** | Preview / Experimental | Slow and jitter-sensitive; experimental only; `HALTD_XRDAP_TCP_DEPTH` defaults to `1` |
| **STM32F1 (F103C8)** | Verified | Full debug, HSS, RTT, Fault, FreeRTOS, reload, and soak verified |
| **STM32G4 / STM32H72x-H73x** | Built-in profiles | [devices/stm32g4.yaml](devices/stm32g4.yaml), [devices/stm32h7.yaml](devices/stm32h7.yaml) |
| **STM32H74x / H75x** | Built-in, needs hardware verification | [devices/stm32h74.yaml](devices/stm32h74.yaml) |
| **Other Cortex-M / STM32** | Basic connection supported | Connects and debugs without built-in `DBGMCU` / `freezeOnHalt` profiles |

> To benchmark your own probe and MCU, see `jlbench` in [J-Link Notes](docs/jlink-notes.en.md), or contribute a `devices/*.yaml` profile via PR.

---

## Core Features

- **Source-Level Debugging (DAP)**: `-O2` line stepping and inline frame unwinding; conditional breakpoints, hit counts, logpoints, foreign FPB/DWT comparator preservation, and one-key `F6` guarded Build & Reload.
- **HardFault Interception & Decoding**: halts on fault entry, decodes `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`, and unwinds past `<exception N>` straight to the offending source line.
- **FreeRTOS Awareness**: reads TCB and task list layouts directly from DWARF (CM3 / CM4F) with no hardcoded offsets; displays task states, priorities, stack high-water marks, and per-task call stacks.
- **Unified SPA Workbench, Live Watch & Offline Analysis**:
  - **Single-Page Workbench (Preact + 60fps Canvas2D) & Thin VS Code Host**: Timeline, RTT/Serial Console, Live Watch, and Project Info share one SPA bundle and a single WebSocket transport; VS Code editor tabs and sidebars host daemon-served views via **Host Bridge v1** (no duplicate webview bundles). Features a single-row 38px toolbar, `Ctrl+K` Command Palette, `◫` split pane (Timeline + Console/Watch), floating range-measurement capsule (stats / Zoom / native FFT / Pin / CSV), and zero-iframe native Preact FFT bottom dock.
  - **Live Watch**: docked in the bottom Panel (with **Pop out** to editor tab), Ozone-style multi-column tree-table, stamped `read.ram` polling and paired `param.tune` edits, top **`Locals — #k func()`** group on breakpoint pause, and offline static ELF layout inspection from `.haltd/project.yaml`.
  - **Timeline (HSS / ProbeTimed / Polling / RTT / External Sources + Explicit HLREC v3 Runs)**: up to 1 kHz sampling (2-minute hot RAM ring), multi-track oscilloscope UI, cursors, drag-and-drop grouping, `.haltd/timeline-presets.json`, dark/light themes, probe-free live external sources (simulators/CAN/UART), explicit immutable **HLREC v3 Runs** (`.haltd/runs/`, surviving debugger disconnect only when explicitly active), main-canvas historical Run replay via `viewId`-scoped LOD/Raw/Stats/FFT queries, bidirectional 4-view live/offline derived overlays (`Waveform`/`Span`/`Table`/`DiagnosticCard`), offline Bundle v1 export (`bundle.*`), controlled Tool transactions (`tool.*`), and CSV/PNG export.
- **Unified Plugin Ecosystem & Hot-Loadable MCU Packs**: unified `haltd-plugin.yaml` (`source`/`operator`/`tool`/`pack`), `haltd plugin init|list|test` zero-hardware scaffold & self-test CLI, zero-copy Python stdlib `memoryview` wire SDK (`sdk/python/`), and external `.haltd/devices` / `.haltd/packs` chip/overlay loading (see [Plugin & Extensibility Guide](docs/plugins.en.md)).
- **CLI Automation & AI Closed-Loop Skill (No MCP)**: comprehensive `--json` CLI (`project`, `probe`, `devices`, `symbols`, `flash`, `read`, `write --yes`, `halt`/`go`/`reset`, `break-at`, `wait-for`, `assert`, `capture`, `export`, `analyze`, `plugin`, `tool`, `compat`, `rtt`, `rpc`, `info`) inheriting `.haltd/project.yaml` + `.haltd/local.yaml`, plus `haltd skill install|check|update` (including plugin development guides).
- **Haltd Info Panel (Configuration, Pack Matrix & Memory Map)**: offline Activity Bar sidebar with probe/ELF selectors, symbol-table `freezeOnHalt` peripheral picker, 6×5 Pack verification matrix & offline Pack validator, and ELF `PT_LOAD` / DWARF Memory Map treemap.
- **Multi-Channel RTT Terminal & WebUI**: pick any active RTT up-channel in VS Code (with optional local echo and the same `stream.send` downlink as the paired WebUI) or inspect 50k-line cached channels, ANSI colors, regex filters, `.log` export, and `struct:Type` / `key=value` Timeline plotting in WebUI.
- **Official `.haltd/` SSOT & CMSIS-SVD**: `.haltd/project.yaml` shared in Git; personal `local.yaml`, `runs/`, and `state.json` auto-ignored via `.haltd/.gitignore`. Auto-caches official CMSIS-SVD files from `Open-CMSIS-Pack` / `cmsis-svd-data` (and local Ozone / ST installs) while guarding read-sensitive registers.
- **Zero-Lua Declarative C++ Visualizers**: built-in rules for `units`, `Eigen::Matrix` / `Quaternion`, `std::array` / `std::tuple` / `std::optional` / `std::variant` / `std::span` / `std::string_view`, plus pure declarative `.haltd/visualizers.yaml` project rules.

---

## Installation & Quick Start

### Option 1: Prebuilt Releases (Recommended)

Download the archive for your OS from Releases (or build locally with `bash scripts/build-release.sh`):
- **Linux x64**: `haltd-<version>-linux-x64.vsix` + `haltd` binary
- **Windows x64**: `haltd-<version>-win32-x64.vsix` + `haltd.exe` binary

You only need **VS Code (≥ 1.90)** (plus **SEGGER J-Link Software** only if using the J-Link backend; `probe-rs` and `XR-DAP` do not need the J-Link DLL). Each `.vsix` bundles the backend binary—no Rust, Node.js, or VC++ runtime required on the target machine.

See the **[User Guide](docs/usage.en.md)** for full `.haltd/project.yaml`, `.haltd/local.yaml`, thin `launch.json`, shortcuts, and CLI usage.

### Option 2: Build from Source

Requirements: Rust toolchain (`rust-version = 1.89`), Node.js / npm (for `webui/` and `vscode-ext/`), and optionally `arm-none-eabi-gcc` for fixture tests.

**Linux x64**:

```bash
# 1. Build the embedded Web UI first (server embeds webui/dist at compile time)
cd webui && npm ci && npm run build && cd ..

# 2. Build and install haltd into ~/.cargo/bin
cargo install --path bins/haltd --locked

# 3. Package release artifacts (or build vscode-ext directly)
bash scripts/build-release.sh --linux-only
```

**Windows x64 (PowerShell)**:

```powershell
# Requires Rust (MSVC) and Node.js; outputs packages into release/
powershell -ExecutionPolicy Bypass -File scripts\release-windows.ps1
```

---

## Documentation

- **[Winc 0.4.0 integration](docs/webui.en.md#winc-and-other-standard-dap-editors)** opens the paired browser and sends expressions to Timeline (Ctrl+Alt+G) or Live Watch (Ctrl+Alt+W). See the [CMake and clangd setup guide in Chinese](docs/winc.md).
- **[5-Minute Quick Start](docs/quickstart.en.md)**: setup paths for J-Link, `probe-rs` (ST-Link / DAPLink), and XR-DAP.
- **[Haltd Info Panel Guide](docs/info-panel.en.md)**: probe/chip/ELF selectors, `freezeOnHalt` picker, Pack matrix, and `PT_LOAD` Memory Map treemap.
- **[WebUI Guide (Timeline & RTT)](docs/webui.en.md)**: oscilloscope shortcuts, explicit Runs / offline analysis / Bundle / Controlled Tool panels, and multi-channel RTT viewer.
- **[Troubleshooting](docs/troubleshooting.en.md)**: symptom-driven fixes for drivers, attach, breakpoints, SVD, and RTT.
- **[User Guide (Full Reference)](docs/usage.en.md)**: complete configuration reference, `.haltd/project.yaml` / `local.yaml`, declarative visualizers, CLI, and AI closed-loop skill.
- **[Plugin & Extensibility Guide](docs/plugins.en.md)**: unified `haltd-plugin.yaml`, probe-free live sources (`source.*` / 8B binary WS), live + offline isomorphic operators, main Timeline 4-view & sandboxed iframe UI, external MCU pack/overlay loading, and `haltd plugin init|list|test`.
- **[Architecture & Design](docs/DESIGN.en.md)**: v2 architecture, core modules (`ControlBroker`, symbol indexing, `-O2` stepping, HSS planning, HLREC v3, zero-Lua Catalog, plugin host), and protocol specs.
- **[WebSocket / HTTP JSON-RPC Protocol](docs/ws-protocol.en.md)**: `ws://127.0.0.1:47210/ws`, `POST /api/rpc`, canonical v2 JSON-RPC reference, binary frames, and third-party IDE integration.
- **[HLREC v3 & Offline Bundle v1 Format](docs/hlrec-format.en.md)**: immutable HLREC v3 segments, `run_manifest.json`, portable Bundle v1, and `haltd compat` / `export` / `analyze` CLI tools.
- **[J-Link Notes & Measured Behaviors](docs/jlink-notes.en.md)**: measured J-Link behaviors and `jlbench` usage.
- **[XR-DAP Notes & Measured Behaviors](docs/xrdap-notes.en.md)**: measured XR-DAP-S3 wired/wireless 1:1 behaviors and root causes.
- **[Changelog](CHANGELOG.md)** & **[License](LICENSE)** (Apache-2.0; runtime loading of user-installed SEGGER J-Link libraries remains subject to SEGGER's license terms).

---

## Development & Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Most unit tests run against the built-in `probe-mock` backend without requiring physical hardware.
