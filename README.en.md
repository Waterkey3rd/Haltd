<p align="center">
  <img src="assets/logo.svg" alt="haltd" width="460" />
</p>

<p align="center">
  <a href="README.md">中文</a> | <strong>English</strong>
</p>

# Haltd

An open-source multi-probe debug backend (**J-Link / probe-rs / XR-DAP**), VS Code extension, and CLI tool for STM32 (ARM Cortex-M), built around a resident daemon + DAP + WebSocket data-channel architecture.

## Trying v2 on main

With dependencies cached, run `HALTD_OFFLINE=1 bash scripts/build-release.sh --preview`. Install the platform VSIX from `release/preview/` in a separate VS Code profile, open the project and press F5. Do not activate both extensions in one profile. Stable remains the default release channel.

Preview admits J-Link, probe-rs (ST-Link / CMSIS-DAP v2) and XR-DAP (wired / paired radio / TCP). See `haltd tool pack-matrix` for verification status. Sampling and flashing depend on the connected probe, target and transport. Send native RTT input from the VS Code RTT terminal during an active debug session, not from the browser.

Use a matching CLI: `haltd --port 47210 read 0x20000000` reads admitted RAM or substitute a static scalar expression. Output identifies live and timestamped cached values. `haltd --port 47210 halt`, `go` and `reset` request one-time approval; pending does not mean executed. Only explicit Runs survive debugger disconnect. Stop them before rolling back.

## Overview

`Haltd` is developed as an **open-source alternative to Ozone**. Using a resident daemon + DAP + WebSocket architecture, it brings fast symbol caching, `-O2` stepping, HardFault decoding, FreeRTOS awareness, 1 kHz live waveform plotting, and structured RTT decoding directly into VS Code and CLI workflows:

- **Smooth `-O2` debugging**: handles optimized code stepping, inline virtual stack frames, and `<optimized out>` reporting cleanly.
- **Non-intrusive live observation**: view and modify Live Watch variables, plot 1 kHz HSS / polled waveforms in Timeline, and stream decoded RTT logs without halting the MCU—alongside regular breakpoints, HardFault diagnosis, and FreeRTOS task inspection.
- **Fast ELF loading & Build & Reload**: parallel DWARF indexing with on-disk `blake3` caching keeps large-ELF startup sub-second, and `F6` flashes only changed sectors before rebinding breakpoints and watches.
- **Consistent Linux & Windows workflow**: lightweight, open-source, and scriptable across both platforms.

Core daily debugging workflows are ready to serve as a primary debug environment, and `Haltd` also complements Ozone nicely (including reusing SVD files from an existing Ozone installation). Shared in the spirit of open-source exchange (not commercial software). Due to limited hardware on hand, not every MCU or probe variant could be tested—issue reports, real-hardware test results, and PRs adding device profiles (`devices/*.yaml`) are warmly welcome.

---

## Platform & Hardware Status

| Target / Component | Status | Notes |
|---|---|---|
| **Operating Systems** | Linux x64 / Windows x64 | Both supported and tested; Linux keeps `mmap` and zero-overhead paths, while Windows uses isolated `#[cfg(windows)]` logic |
| **J-Link Probes** | Ready (verified on V9) | Other J-Link models should work; supports 1 kHz HSS, native RTT, FlashBP, and Ozone co-attach |
| **`probe-rs` Probes** | Ready (ST-Link / CMSIS-DAP v2) | SWD debug, differential flashing, HostPoll, and zero idle RTT polling |
| **XR-DAP-S3 (Wired / 1:1 Radio)** | Ready | Daemon-exclusive, strong 1:1 radio performance, hardware sampling, USB depth-4 pipeline, and same-handle differential flashing for UID-mapped STM32 families |
| **XR-DAP Wi-Fi TCP (`tcp:` / `mdns:`)** | Preview / Experimental | Slow and heavily affected by network jitter; experimental only; `HALTD_XRDAP_TCP_DEPTH` defaults to `1` |
| **RMLINK-S3 / Wi-Fi Provisioning Writes** | Not yet supported | Multi-slot management/scanning/pairing/switching and Wi-Fi provisioning writes are not yet supported |
| **STM32F1 (F103C8)** | Verified | Full debugging, HSS, RTT, Fault, and FreeRTOS tested |
| **STM32G4 Series** | Verified | Built-in profile: [devices/stm32g4.yaml](devices/stm32g4.yaml) |
| **STM32H72x / H73x (H723)** | Verified | Built-in profile: [devices/stm32h7.yaml](devices/stm32h7.yaml) |
| **STM32H74x / H75x** | Built-in, needs full hardware verification | Profile written from RM0433 ([devices/stm32h74.yaml](devices/stm32h74.yaml)), not yet fully tested on hardware |
| **Other Cortex-M / STM32** | Basic connection supported | Can connect and debug; built-in `DBGMCU` / `freezeOnHalt` profiles are not included yet |

> To benchmark your own probe and MCU, see the built-in `jlbench` tool in [J-Link Notes](docs/jlink-notes.en.md), or contribute a `devices/*.yaml` profile via PR.

---

## Core Features

- **Source-Level Debugging (DAP)**: `-O2` line stepping and inline frame unwinding; conditional breakpoints, hit counts, logpoints, direct-DWT hardware watchpoints, and one-key `F6` Build & Reload.
- **HardFault Interception & Decoding**: halts on fault entry, decodes `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`, and unwinds past `<exception N>` straight to the offending source line.
- **FreeRTOS Awareness**: reads TCB and task list layouts directly from DWARF (CM3 / CM4F) with no hardcoded offsets; displays task states, priorities, stack high-water marks, and per-task call stacks.
- **Live Watch & Timeline**:
  - **Live Watch**: docked in the bottom Panel by default (with a titlebar **Pop out** button to open an editor tab beside your source code), featuring an Ozone-style multi-column tree-table (`Expression`, `Value` with inline `auto`/`dec`/`hex` format tag, `Type`, `Address`, `Rate`), value freshness & stop-change coloring, ELF autocomplete, dynamic pointer/array & arithmetic expressions, and DWT watchpoints. On breakpoint pause, shows a top **`Locals — #k func()`** group synced with the active Call Stack frame (`Pin to Live Watch`, format switching, `setVariable`, and dimmed `stale` mode while running); when offline, statically inspects ELF struct/array/bitfield layouts configured in `.haltd/project.yaml` (`value: "—"`).
  - **Timeline (HSS / Polling / RTT + 5-Min Rolling Retention & Offline Playback)**: up to 1 kHz HSS sampling (overflow falls back to polling) rendered in an Ozone-inspired multi-track oscilloscope UI; streams live probe samples to **`.haltd/recordings/rolling/`** (5-minute rolling window, automatically sealed and preserved on probe disconnect, with offline playback in Timeline WebUI and `Haltd: Open Timeline`), plus hover value boxes, sample/delta cursors, drag-and-drop track grouping, reusable workspace **Presets** (`.haltd/timeline-presets.json`, including offline queuing and auto-apply on debug start), dark/light themes, `.hlrec` streaming recording, and smart CSV/PNG export.
- **CLI Automation & AI Closed-Loop Skill (No MCP)**: comprehensive `--json` CLI (`project init`, `project`, `probe list|udev|xrdap`, `devices --describe`, `symbols --inspect|--sizes|--map`, `flash`, `read`, `write --yes`, `halt`, `go`, `reset`, `break-at --locals`, `wait-for`, `assert`, streaming `capture --allow-partial`, `record list|save|export|prune`, `export`, `rtt`, `rpc`, `info --fault`) inheriting `device`/`elf`/`interface`/`speed`/`serial`/`dll` from `.haltd/project.yaml` (+ `.haltd/local.yaml`) with transparent forwarding to any active daemon via `POST /api/rpc`, plus `haltd skill install|check|update` supporting mainstream agents, custom `--path`, and version-sync verification.
- **Haltd Info Panel (Configuration & Memory Map)**: dedicated Activity Bar sidebar (offline-capable) featuring instant probe/ELF selectors with USB/LAN refresh, a symbol-table-style `freezeOnHalt` peripheral picker, and ELF `PT_LOAD` (LMA/VMA) region usage bars with a drill-down Treemap.
- **Multi-Channel RTT Terminal & WebUI**: pick any active RTT up-channel in VS Code (with optional `haltd.rtt.localEcho`) or open the WebUI RTT viewer with 50k-line per-channel caching, virtual scrolling, ANSI color rendering, level/regex filters, `.log` export, and zero-config `struct:Type` / `key=value` Timeline plotting.
- **Official `.haltd/` SSOT & One-Click Project Setup**: `.haltd/` serves as the client-agnostic config and data directory across CLI, daemon, WebUI, and VS Code (`project.yaml` shared in Git; personal `serial`/`dll` in `local.yaml` plus `recordings/`, `runs/`, and `state.json` auto-ignored via `.haltd/.gitignore`). Running `Haltd: Configure Project` writes `.haltd/project.yaml` and minimal `.vscode/launch.json` entrypoints, with `device` autocomplete, hover specs, warnings, and `Haltd: Select Device` in both `.haltd/project.yaml` and `launch.json`.
- **Auto-Cached CMSIS-SVD Peripherals View**: automatically downloads and caches official CMSIS-SVD files from `Open-CMSIS-Pack` / `cmsis-svd-data` (and reuses local Ozone / ST installations), protects registers with read side-effects (`DR` / `RDR` / `RXDR`), and supports field-level read-modify-write editing.
- **C++ Type Visualizers**: built-in Lua rules for `units`, `Eigen::Matrix` / `Quaternion`, `std::array` / `std::tuple` / `std::optional` / `std::variant` / `std::span` / `std::string_view`, plus custom project rules.

---

## Installation & Quick Start

### Option 1: Prebuilt Releases (Recommended)

Download the archive for your OS from Releases:
- **Linux x64**: `haltd-<version>-linux-x64.vsix` + `haltd` binary
- **Windows x64**: `haltd-<version>-win32-x64.vsix` + `haltd.exe` binary

You only need **VS Code (≥ 1.90)** (plus **SEGGER J-Link Software** only if using the J-Link backend; `probe-rs` and `XR-DAP` do not need the J-Link DLL). Each `.vsix` bundles the backend binary—no Rust, Node.js, or VC++ runtime required on the target machine.

See the **[User Guide](docs/usage.en.md)** for `.haltd/project.yaml`, `.haltd/local.yaml`, rolling recordings, thin `launch.json`, shortcuts, and CLI usage.

### Option 2: Build from Source

Requirements: Rust toolchain (`rust-version = 1.89`), Node.js / npm (for `webui/` and `vscode-ext/`), and optionally `arm-none-eabi-gcc` for running DWARF / FreeRTOS fixture tests (automatically skipped if absent).

**Linux x64**:

```bash
# 1. Build the embedded Web UI first (server embeds webui/dist at compile time)
cd webui && npm ci && npm run build && cd ..

# 2. Build and install haltd into ~/.cargo/bin
cargo install --path bins/haltd --locked

# 3. Build the VS Code extension (optional)
cd vscode-ext && npm ci && npm run build && cd ..
```

**Windows x64 (PowerShell)**:

```powershell
# Requires Rust (MSVC) and Node.js; outputs packages into release/
powershell -ExecutionPolicy Bypass -File scripts\release-windows.ps1
```

---

## Documentation

- **[5-Minute Quick Start](docs/quickstart.en.md)**: streamlined setup paths for J-Link, probe-rs (ST-Link / DAPLink), and XR-DAP.
- **[Haltd Info Panel Guide](docs/info-panel.en.md)**: instant probe/chip/ELF selectors, symbol-table `freezeOnHalt` picker, and `PT_LOAD` Memory Map treemap.
- **[WebUI Guide (Timeline & RTT)](docs/webui.en.md)**: oscilloscope shortcuts, multi-channel cached RTT viewer, and EN/ZH-CN switching.
- **[Troubleshooting](docs/troubleshooting.en.md)**: symptom-driven fixes for drivers, attach, breakpoints, SVD, and RTT.
- **[User Guide (Full Reference)](docs/usage.en.md)**: complete configuration reference, `.haltd/project.yaml` / `local.yaml`, Lua visualizers, CLI, and AI closed-loop skill.
- **[Architecture & Design](docs/DESIGN.en.md)**: overall architecture, core modules (symbol indexing, `-O2` stepping, HSS planning & clock sync, RTT decoding, TSDB), DAP / WebSocket protocols, and configuration specs.
- **[WebSocket / HTTP JSON-RPC Protocol](docs/ws-protocol.en.md)**: `ws://127.0.0.1:47110/ws`, `POST /api/rpc`, JSON-RPC method reference, binary frame formats, Python example, and third-party IDE integration guide.
- **[HLREC v2 / HLIDX v2 Recording Format](docs/hlrec-format.en.md)**: `.hlrec` v2 frame codecs (Raw SoA / Delta-of-Delta + Gorilla), `.hlidx` 64-byte summary pyramid, `manifest.json` segmented layout, and zero-copy Python reader ([`scripts/hlrec_reader.py`](scripts/hlrec_reader.py)).
- **[J-Link Notes & Measured Behaviors](docs/jlink-notes.en.md)**: measured J-Link quirks (SWD clock dividers, HSS budget throttling, `JLINKARM_SetWP` clearing `DEMCR`, RTT reset state, Windows `CP_ACP` paths) and `jlbench` benchmarking instructions.
- **[XR-DAP Notes & Measured Behaviors](docs/xrdap-notes.en.md)**: measured XR-DAP-S3 wired/wireless 1:1 behaviors and root causes (`ESP_RST_BROWNOUT` hardware brownout resets under marginal Type-A USB power + 20 dBm TX bursts vs. Thunderbolt/dual-USB A/B proof, STM32H7 `PA13 = Very High` jumper-wire ringing A/B/A proof, `Auto` role reconciliation, and `0xFF` congestion backoff).
- **[Changelog](CHANGELOG.md)**: version highlights, migration notes, and known limitations.
- **[License](LICENSE)**: Apache-2.0 License for Haltd; at runtime it dynamically loads the user-installed SEGGER J-Link library (`libjlinkarm.so` / `JLink_x64.dll`), whose use remains subject to SEGGER's own license terms.

---

## Development & Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Most unit tests run against the built-in `probe-mock` backend without requiring physical hardware.
