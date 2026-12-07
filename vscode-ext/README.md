# Haltd

<p align="center">
  <img src="resources/logo.png" alt="haltd" width="380" />
</p>

An STM32 (ARM Cortex-M) J-Link debug backend, VS Code extension, and CLI tool built around a resident daemon + DAP + WebSocket/HTTP architecture—bringing fast large-ELF symbol caching, smooth `-O2` stepping, HardFault decoding, FreeRTOS awareness, 1 kHz live waveform plotting, offline ELF inspection, AI Skill-driven HIL workflows, and structured RTT decoding directly into VS Code and CLI automation.

> **Requirements**: Install the **SEGGER J-Link Software** driver on your machine (`libjlinkarm.so` on Linux / `JLink_x64.dll` on Windows). The `haltd` backend binary is bundled inside the platform-specific extension package (`linux-x64` / `win32-x64`).

## Key Features

- **Source-Level Debugging (`-O2` Friendly)**: DWARF 5 `blake3`-cached symbol loading, inline virtual stack frames, `<optimized out>` reporting, conditional/hit-count breakpoints, logpoints, direct-DWT hardware watchpoints, and one-key **`F6` Build & Reload** (incremental sector flashing + automatic breakpoint/watch rebinding).
- **HardFault Interception & Decoding**: halts on fault entry via `DEMCR` vector catch, decodes `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`, and unwinds past `<exception N>` directly to the offending source line.
- **FreeRTOS Task Awareness**: reads TCB and task list layouts directly from DWARF (CM3 / CM4F / CM7) with no hardcoded offsets; displays task states, priorities, stack high-water marks, and per-task call stacks.
- **Live Watch (0–20 Hz, Panel + Pop out + Stack Locals + Offline Symbols)**: docked in the bottom Panel with a titlebar **Pop out** editor tab button; multi-column Ozone-style tree-table with `Expression`, `Value` (plus inline clickable `auto`/`dec`/`hex` format tag), configurable `Type`, `Address`, and `Rate` columns, freshness/stop-change highlights, ELF autocomplete, and dynamic expressions. On breakpoint pause, automatically displays a top **`Locals — #k func()`** group synced with the active Call Stack frame (`Pin to Live Watch`, format switching, `setVariable` editing, and dimmed `stale` preservation while running); when disconnected, statically inspects ELF struct/array/bitfield layouts from `.haltd/project.yaml`.
- **Timeline Oscilloscope (HSS / Polling / RTT + 5-Min Rolling Retention & Offline Playback)**: up to 1 kHz HSS sampling (overflow falls back to polling) rendered in an Ozone-inspired multi-track oscilloscope panel unifying HSS and RTT signals, with `S` / `A` / `B` cursors, drag-and-drop track grouping, workspace `.haltd/timeline-presets.json` presets (queued offline from C/C++ editors and auto-applied on debug start), VS Code-synced themes, automatic 5-minute streaming-to-disk rolling retention (`.haltd/recordings/rolling/` sealed automatically on probe disconnect), offline playback via `Haltd: Open Timeline` / WebUI source selector, `.hlrec` live recording, and smart CSV/PNG export.
- **CLI Automation & AI Skill Workflow (`skills/haltd/`)**: zero-arg project-aware `--json` CLI inheriting `.haltd/project.yaml` & `.haltd/local.yaml` (`project init`, `project`, `symbols --inspect|--sizes`, `flash`, `read`, `write --yes`, `halt`, `go`, `reset`, `break-at --locals`, `wait-for`, `assert`, streaming `capture --allow-partial`, `record list|save|export|prune`, `export`, `rtt`, `rpc`, `info --fault`) with transparent forwarding to any active IDE/daemon session (`POST /api/rpc`) and one-command agent skill installation (`haltd skill install --target claude|agents`).
- **RTT Terminal & Auto-Decoding**: interactive channel 0 terminal plus zero-config auto-decoding from ELF struct types and `key=value` text, or custom `.haltd/rtt.yaml` (`text`, `text-regex`, `struct`, `lua`, `systemview`).
- **Official `.haltd/` SSOT, Legacy Auto-Sync & CMSIS-SVD**: run `Haltd: Configure Project` to write `.haltd/project.yaml` (plus `.haltd/.gitignore` and thin `.vscode/launch.json` entrypoints); existing 0.8.x `.vscode/launch.json` projects are automatically synced into `.haltd/project.yaml` (and gitignored `.haltd/local.yaml` for personal `serial`/`dll`); automatically fetches and caches official CMSIS-SVD files from `Open-CMSIS-Pack` / `cmsis-svd-data` for the Peripherals view (protecting read-sensitive `DR`/`RDR`/`RXDR` registers).
- **J-Link Device Selection Assist**: `device` autocomplete, core/Flash/RAM + built-in profile hover info, unknown-device warnings in both `.haltd/project.yaml` and `.vscode/launch.json`, and the `Haltd: Select Device` command.
- **C++ Type Visualizers**: built-in Lua rules for `units`, `Eigen`, `std::array` / `tuple` / `optional` / `variant` / `span` / `string_view`, and `etl`, plus custom `.haltd/visualizers.lua`.

## Quick Start

1. Compile your firmware with DWARF debug info (`-g`, works with `-O2`).
2. Run **`Haltd: Configure Project`** from the Command Palette (`Ctrl+Shift+P`), select your MCU and `.elf` (if multiple exist), and Haltd will write `.haltd/project.yaml` (official client-agnostic config) alongside thin `Haltd: Build & Debug` / `Haltd: Attach` entries in `.vscode/launch.json` (legacy `.vscode/launch.json` configs sync automatically on activation/launch).
3. Connect your J-Link probe and press **`F5`** to start debugging (press **`F6`** to Build & Reload, **`Ctrl+W`** / **`Ctrl+G`** on any source variable to send it straight to Live Watch / Timeline).

## Documentation & Source

- [GitHub Repository](https://github.com/Waterkey3rd/Haltd)
- [User Guide (zh-CN)](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
- [Architecture & Design (zh-CN)](https://github.com/Waterkey3rd/Haltd/blob/main/docs/DESIGN.md)
- [WebSocket / HTTP RPC Protocol](https://github.com/Waterkey3rd/Haltd/blob/main/docs/ws-protocol.md)
- [J-Link Notes & Measured Behaviors (zh-CN)](https://github.com/Waterkey3rd/Haltd/blob/main/docs/jlink-notes.md)

## License

MIT License for Haltd. At runtime, Haltd dynamically loads the user-installed SEGGER J-Link library, whose use remains subject to SEGGER's own license terms.
