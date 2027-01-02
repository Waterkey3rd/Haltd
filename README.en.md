<p align="center">
  <img src="assets/logo.svg" alt="haltd" width="460" />
</p>

<p align="center">
  <a href="README.md">中文</a> | <strong>English</strong>
</p>

# Haltd

Haltd is an open-source, general-purpose embedded debugging kernel designed for low overhead, a small footprint, high performance, and deep firmware inspection. The current debug engine supports ARM Cortex-M, with STM32 as its main deployment target. Debug, observe, capture independently, and replay offline from VS Code, standard DAP editors, the Web workbench, or the CLI.

- **Deep firmware debugging.** Step through optimized `-O2` code, inspect breakpoints and call stacks, diagnose HardFaults, inspect FreeRTOS tasks, and use guarded incremental Build & Reload.
- **Low-overhead observation.** Cached symbol indexes and lazy parsing help with large ELFs. Live Watch batches reads for visible variables. Timeline combines hardware-timed sampling, RTT, and on-demand spectrum analysis. The achievable rate depends on the probe, signal layout, and link budget.
- **Independent capture and offline analysis.** An explicit Run can keep recording after the debugger detaches and seal the data as HLREC v3. Replay, export, and read-only operators work without a probe. Timeline also accepts external live sources.
- **An extensible kernel.** One daemon arbitrates hardware access. Probe backends, device configuration, sources, decoders, and workbench extensions have distinct interfaces. See the [architecture](docs/DESIGN.en.md), [extension case studies](docs/extension-cases.md), and [performance checks](docs/performance.md).

## Hardware and Getting Started

Haltd has J-Link, `probe-rs` (ST-Link / CMSIS-DAP v2), and XR-DAP (wired, 1:1 wireless, and Wi-Fi TCP preview) backends. Native RTT, HSS, and FlashBP depend on the probe. Try your board with the [quick start](docs/quickstart.en.md) and consult the [hardware and platform evidence](docs/verification.md) when needed.

Haltd is individually maintained. Issues are welcome with the Haltd version, OS, probe, MCU, and error output. If a chip needs a new or corrected adapter, contributions are welcome from users with the hardware. Include the operations you verified on the board.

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

- **[5-Minute Quick Start](docs/quickstart.en.md)**: setup paths for J-Link, `probe-rs` (ST-Link / DAPLink), and XR-DAP.
- **[Haltd Info Panel Guide](docs/info-panel.en.md)**: probe/chip/ELF selectors, `freezeOnHalt` picker, Pack matrix, and `PT_LOAD` Memory Map treemap.
- **[WebUI Guide (Timeline & RTT)](docs/webui.en.md)**: oscilloscope shortcuts, explicit Runs / offline analysis / Bundle / Approvals panels, Live Watch symbol & register inspection, image export, and multi-channel RTT viewer.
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

Most unit tests use the built-in `probe-mock` backend. See [performance and regression checks](docs/performance.md) for scenarios and automatic archives.
