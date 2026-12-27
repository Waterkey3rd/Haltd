# Haltd User Guide & Customization Reference

> [中文](usage.md) | **English**
>
> **New to Haltd?** Start with the **[5-Minute Quick Start](quickstart.en.md)** (J-Link / probe-rs / XR-DAP), or jump straight to the **[Info Panel Guide](info-panel.en.md)**, **[WebUI Guide](webui.en.md)**, or **[Troubleshooting](troubleshooting.en.md)**; this page serves as the full reference manual.

`Haltd` is an open-source J-Link debug backend, VS Code extension, and CLI tool for STM32 (ARM Cortex-M), built around a resident daemon + DAP + WebSocket data-channel architecture. Beyond breakpoints, `-O2` stepping, HardFault decoding, and FreeRTOS task awareness, it provides **one-click project configuration**, **selection-free chained/namespace expression extraction**, **auto-cached official CMSIS-SVD files**, an **Ozone-style Live Watch**, **1 kHz Timeline waveforms**, and **structured RTT decoding**.

## Table of Contents

- [1. Prerequisites & Installation](#1-prerequisites--installation)
- [2. Quick Start & One-Click Setup](#2-quick-start--one-click-setup)
- [3. Source-Level Debugging & Smart Extraction](#3-source-level-debugging--smart-extraction)
  - [Selection-Free Chained Extraction & Enclosing Namespace Completion](#selection-free-chained-extraction--enclosing-namespace-completion)
  - [Breakpoints, Data Watchpoints & Fault Capture](#breakpoints-data-watchpoints--fault-capture)
- [4. Live Observation Without Halting (Live Watch & Timeline)](#4-live-observation-without-halting-live-watch--timeline)
  - [Live Watch](#live-watch)
  - [Timeline Oscilloscope](#timeline-oscilloscope)
- [5. FreeRTOS, Dual-Debugger Sync & Automatic SVD Peripherals](#5-freertos-dual-debugger-sync--automatic-svd-peripherals)
- [6. Full Customization Reference](#6-full-customization-reference)
  - [6.1 VS Code Extension Settings (`settings.json`)](#61-vs-code-extension-settings-settingsjson)
  - [6.2 Keybindings & Rebinding (`keybindings.json`)](#62-keybindings--rebinding-keybindingsjson)
  - [6.3 Launch & Attach Configurations (`.vscode/launch.json`)](#63-launch--attach-configurations-vscodelaunchjson)
  - [6.4 Official Project Config & Local Directory Spec (`.haltd/project.yaml` / `.haltd/local.yaml`)](#64-official-project-config--local-directory-spec-haltdprojectyaml--haltdlocalyaml)
  - [6.5 Custom C++ Type Visualizers (`.haltd/visualizers.lua`)](#65-custom-c-type-visualizers-haltdvisualizerslua)
  - [6.6 Custom RTT Structured Decoding (`.haltd/rtt.yaml` & Lua Decoders)](#66-custom-rtt-structured-decoding-haltdrttyaml--lua-decoders)
  - [6.7 Workspace Presets & Persistent State (`.haltd/timeline-presets.json` / `state.json`)](#67-workspace-presets--persistent-state-haltdtimeline-presetsjson--statejson)
  - [6.8 MCU Family Profiles (`devices/*.yaml`) & Env Vars / Cache Layout](#68-mcu-family-profiles-devicesyaml--env-vars--cache-layout)
- [7. End-to-End Case Study: 7-DOF Robotic Arm Gravity Compensation](#7-end-to-end-case-study-7-dof-robotic-arm-gravity-compensation)
- [8. CLI, AI Closed-Loop Skill Workflow & Troubleshooting](#8-cli-ai-closed-loop-skill-workflow--troubleshooting)

---

## 1. Prerequisites & Installation

### Requirements

- **OS**: Linux x64 or Windows 10 / 11 x64
- **SEGGER J-Link Software**: provides the shared J-Link library dynamically loaded at runtime:
  - Linux: defaults to `/opt/SEGGER/JLink/libjlinkarm.so` or system library paths
  - Windows: defaults to `JLink_x64.dll` via registry `Software\SEGGER\J-Link` or system search paths
- **VS Code**: 1.90 or later

When using prebuilt release packages, no Rust, Node.js, or VC++ runtime installation is required on the host machine.

### Installing the VS Code Extension

Each release `.vsix` bundles the native `haltd` (or `haltd.exe`) executable for its platform:

```bash
# Linux x64
code --install-extension haltd-<version>-linux-x64.vsix

# Windows x64
code --install-extension haltd-<version>-win32-x64.vsix
```

You can also open the Extensions view menu (`...`) and pick **Install from VSIX...**. If you use VS Code Profiles, append `--profile <name>`.

> To use `haltd` standalone in a terminal, place the `haltd` / `haltd.exe` binary from the archive onto your `PATH` (the extension checks its bundled `bin/`, `~/.cargo/bin/`, and `PATH`).

---

## 2. Quick Start & One-Click Setup

1. Compile your firmware with DWARF debug info (`-g`; compatible with `-O2`).
2. Open your workspace in VS Code, press `Ctrl+Shift+P`, and run **`Haltd: Configure Project`** (or click **create a launch.json file** in Run and Debug and choose **Haltd (J-Link / probe-rs / XR-DAP)**). To pick or switch probes (local Auto, USB, opt-in LAN scan, or manual endpoint), run **`Haltd: Select Debug Probe`**:
   - **Step 1 (Pick MCU)**: Haltd scans `*.ioc`, `CMakeLists.txt`, `Makefile`, and `*_FLASH.ld` for chip hints and pins matches at the top; confirm your target MCU (e.g., `STM32H723VG`, `STM32G474RE`, `STM32F103C8`).
   - **Step 2 (Find ELF)**: Scans for 32-bit ARM ELFs (ignoring host binaries). Auto-selects if only one matches, lets you pick if multiple exist (e.g., `Debug` vs `Release`), or infers the expected output path from `CMakePresets.json` / `CMakeLists.txt` / `Makefile` if unbuilt.
   - **Step 3 (Write `.haltd/project.yaml` & thin `.vscode/launch.json`)**: Writes MCU, ELF path, interface/speed, and build command into team-shared **`.haltd/project.yaml`** (and maintains `.haltd/.gitignore`), links the default build task in `.vscode/tasks.json`, and merges thin entrypoints into `.vscode/launch.json` without duplicating `device`/`elf` or breaking existing comments:
     - **`Haltd: Build & Debug`**: `request: "launch"` (inherits `runToMain: true` and `flash: changed` from `.haltd/project.yaml`), supports `F6` Build & Reload.
     - **`Haltd: Attach`**: `request: "attach"`, connects cleanly to an already-running target without resetting or flashing.
   - **Step 4 (Pre-cache SVD)**: Asynchronously fetches and caches the matching CMSIS-SVD file in the background.
3. Connect your debug probe and target board, then press **`F5`** to start debugging.

---

## 3. Source-Level Debugging & Smart Extraction

| Basic Operation | Default Shortcut | Notes |
|---|---|---|
| Start / Continue | `F5` | Launch selected config or resume target |
| Step Over / Into / Out | `F10` / `F11` / `Shift+F11` | `-O2` inline virtual frame unwinding & `<optimized out>` reporting |
| **Build & Reload** | `F6` | Runs `preLaunchTask`, flashes only changed sectors, and rebinds breakpoints/watches |
| Restart | `Ctrl+Shift+F5` | Resets and re-enters launch flow |
| **Add to Live Watch** | **`Ctrl+W`** (macOS `Cmd+W`) | Active in C/C++ editors during Haltd debug sessions (selection-free smart extraction) |
| **Add to Timeline (HSS)** | **`Ctrl+G`** (macOS `Cmd+G`) | Works in both C/C++ editors and the Live Watch table for 1 kHz sampling |

### Selection-Free Chained Extraction & Enclosing Namespace Completion

Place your cursor on any identifier in C/C++ source and press **`Ctrl+W`** (Live Watch) or **`Ctrl+G`** (Timeline) without manually highlighting:

1. **Explicit selection wins**: If text is selected, that exact selection is used verbatim (handy for arithmetic like `g_adc * 3.3f / 4096.0f` or dereferences like `*g_ptr`).
2. **Leftward chain expansion**: Without a selection, extraction walks left across **`.`、`->`、`::`、`[i]`** (including nested subscripts, template arguments `Type<T>::member`, and multiline chains), **expanding only left, never eating right**:
   - Cursor on `pid` in `g_ctrl.pid[2].gain` → `g_ctrl.pid`;
   - Cursor on `gain` → `g_ctrl.pid[2].gain`;
   - **Subscript snap-out**: Pressing the shortcut inside brackets (whether `g_arr[2]`, `g_arr[idx]`, or nested `a[b[i]]`) snaps outward to the outermost `]` to select `g_arr[idx]` / `a[b[i]]`;
   - **Strict boundaries**: Unary operators (`*p->next` with cursor on `next` → `p->next`) and function-call chains (`get().field`) are never mangled.
3. **Enclosing namespace/class qualification**: Queries `vscode.executeDocumentSymbolProvider` for enclosing `namespace`, `class`/`struct` (including out-of-line methods `ns::Cls::fn`), and function scopes, generating innermost-to-global candidates:
   - During debug sessions, `symbols.resolve` disambiguates side-effect-free: **innermost namespace symbols win first**, while plain C globals like `uwTick` or `hadc1` fall back cleanly to global scope without false prefixes;
   - Unique scoped symbols (e.g., `Widget::s_count` referenced by short name) normalize to their full qualified name;
   - Explicit `::g_var` preserves strict global lookup.

> **About `Ctrl+W` vs. Close Editor**: `Ctrl+W` is scoped to `inDebugMode && debugType == 'haltd' && editorTextFocus`. Outside Haltd debugging—or when focus is in a terminal, sidebar, or Live Watch—`Ctrl+W` still closes tabs. See [Section 6.2](#62-keybindings--rebinding-keybindingsjson) to rebind.

### Breakpoints, Data Watchpoints & Fault Capture

Click the gutter to set a breakpoint, or right-click **Edit Breakpoint** to combine conditions, hit counts, and logpoints:

| Kind | Example | Behavior |
|---|---|---|
| Condition | `count > 10 && g_state.items[2].gain != 0` | Halts only when expression evaluates true |
| Hit Count | `5`, `>5`, `>=5`, `<5`, `<=5`, `%10` | Exact hit, comparison, or every 10th hit |
| Logpoint | `tick={uwTick} mode={g_state.mode}` | Logs to Debug Console without staying halted |

**Expression notes**:
- Supports arithmetic, comparisons, logic, bitwise ops, scalar casts, member access, indexing, `&`, and `*` (firmware function calls are not supported).
- Integer expressions evaluate with signed arbitrary-range precision (`i128`); unsigned subtraction does not wrap silently (`0 - 1` yields `-1`). Use `(uint32_t)(count - 1)` when C wraparound is intended.
- Invalid conditions (e.g., unknown symbol) halt and surface the diagnostic instead of failing silently.
- Condition evaluation runs on the host in a few milliseconds per hit; avoid placing conditional breakpoints inside high-frequency ISRs (use Timeline or DWT watchpoints instead).
- Stepping across a logpoint line does not emit log output.
- **When hardware FPB slots are exhausted**, breakpoints spill to flash breakpoints automatically (requires probe FlashBP support; set `flashBreakpoints: never` in `.haltd/project.yaml` to disable).

**Data Watchpoints**: Right-click any variable in Variables or Live Watch to break on Read, Write, or Access via CoreSight DWT comparators (with optional condition). Size must be 1/2/4 bytes and naturally aligned.

**Automatic Fault Capture & Decoding**: HardFault, BusFault, MemManage, and UsageFault vector catch are enabled by default (configurable in the Breakpoints view). Triggering a fault displays decoded `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR` details and unwinds past `<exception N>` to the faulting line (note: imprecise bus errors `IMPRECISERR` cannot pinpoint the exact instruction).

**Cycle Counter**: On each halt, the status bar shows `DWT_CYCCNT` elapsed cycles and converted duration since the previous stop (including ISRs serviced during run time).

---

## 4. Live Observation Without Halting (Live Watch & Timeline)

These features read memory over AHB-AP / HSS without halting the CPU.

### Live Watch

Docked in the bottom **Panel** by default (`LIVE WATCH`, revealed on debug start; also accessible via the bottom-left `Live Watch` status bar button or `Haltd: Open Live Watch`). Click **Pop out** in the view toolbar to move it into an editor tab beside your source code (**Dock** returns it to the Panel). While debugging with `haltd`, the built-in Watch view hides by default and redirects **Add to Watch** actions to Live Watch.

- **Multi-column tree-table**: Displays `Expression`, `Value` (with an inline clickable `auto`/`dec`/`hex` format badge), `Type`, `Address` (with bitfield span), and `Rate`. Toggle columns via header right-click or `haltd.liveWatch.columns`, and drag dividers to resize.
- **Freshness highlights**: Live value changes flash red and cool down smoothly (`2500 ms` default); changes across a halt or step stay solid red until resumed. Hovering shows `previous -> current`.
- **Quick add bar & offline ELF resolution**: Type ≥ 2 characters in `+ Add expression…` for ELF symbol autocomplete; assign per-row polling rates from `0–20 Hz` (`5 Hz` default, `0` = refresh on halt only). **When offline**, Haltd inspects `target.elf` from `.haltd/project.yaml` to render full struct/array/bitfield layouts (`value: "—"`), updating automatically whenever the `.elf` is rebuilt.
- **Stack frame locals (`Locals — #k func()`)**: On breakpoint pause or frame switch, the top group displays current-frame locals/parameters (`scopes`/`variables`, `-O2` synthetic structs, halt-change red highlight, format toggle, inline `setVariable`); while running, the group dims as `stale` for side-by-side reference. Right-click any local to **Pin to Live Watch** (`static` locals pin symbolically; stack locals pin as `*(T*)0xADDR` with a frame-lifetime note).
- **In-place write & formats**: Switch `Default` / `Dec` / `Uint` / `Hex` / `Bin` / `Float` / `Char`; double-click writable scalars to modify memory (`0x`, `0b`, `_` separators, `'A'` chars, and C/C++ enum constants like `STATE_RUN`).
- **Dynamic dereferencing & expressions**: Re-evaluates `*ptr`, `ptr->field`, `arr[idx]` at runtime (recovers cleanly once pointers become non-NULL), plus read-only expressions such as `g_adc * 3.3 / 4096.0`, `(reg >> 4) & 1`, or `&g_motor`.
- **Observe-to-debug loop**: Right-click a Live Watch row to set DWT watchpoints (Break on Write / Access / Read), jump to Memory view, or press **`Ctrl+G`** to plot on Timeline.
- **Queue Timeline offline**: Right-click in a C/C++ editor or offline Live Watch and pick **Haltd: Add to Timeline (HSS)** to append validated leaf signals to `.haltd/timeline-presets.json`'s active preset (inspect/remove via `Haltd: Open Timeline`); once a debug session binds with an empty Timeline, `activePreset` loads automatically.

### Timeline Oscilloscope

An Ozone Timeline / Data Graph-inspired multi-track oscilloscope: each track features an independent left legend (`HSS` / `POLL` / `RTT` badge + live value), waveform canvas, shared time axis, and draggable cursors (`S` / `A` / `B`). Open via status bar `Timeline`, **`Ctrl+Shift+T`**, **`Haltd: Open Timeline`**, or <http://127.0.0.1:47110/timeline>.

- **Signals & Workspace Presets**:
  - Add signals via **`Ctrl+G`**, the top expression input bar (2+ char ELF autocomplete), or dragging channels from the `RTT` drawer onto tracks/empty canvas; structs/arrays auto-expand (up to 64 channels by default).
  - Save signal sets, sample rate, track grouping, colors, and Y-axis bounds to `.haltd/timeline-presets.json` via the **Presets** menu (or **`Haltd: Load Timeline Preset`**), supporting both **Replace** and **`+` Append**.
  - **Choose a rate (`20 Hz` – `1 kHz`) in the `Sample` selector to start HSS/Poll acquisition** (`Off` pauses HSS/Poll; RTT arrives continuously as firmware writes).

| Sampling Mode | Description |
|---|---|
| `auto` | Uses HSS while within probe budget; overflows automatically demote to `poll` |
| `hss` | J-Link High-Speed Sampling (up to 1 kHz on V9, subject to block/byte budget) |
| `poll` | Host polling up to 100 Hz |
| `rtt` | Decoded RTT telemetry signals |

**Mouse & Keyboard Controls**:
- **Wheel**: Pan timeline horizontally; `Shift + Wheel`: zoom Y-axis of hovered track; `Ctrl + Wheel`: zoom time axis around cursor.
- **Drag**: Left/middle drag pans; `Shift + Left Drag` pans Y-axis vertically; `Ctrl + Left Drag` box-zooms time window.
- **Cursors & Markers**: Click places sampling cursor `S`; `A` / `B` place measurement cursors (`Δt`, `1/Δt`, `ΔV`, `dV/dt` shown in footer); right-click adds fixed markers `M1`, `M2`, ...; `Esc` clears cursors; `Space` toggles follow/pause; `Home`/`End` jumps to bounds; `Ctrl+0` fits full history.
- **Recording, 5-Min Rolling Retention & Offline Playback**: Connecting a probe automatically streams segmented `.hlrec` frames into `<workspace>/.haltd/recordings/rolling/` (retaining the last 5 minutes by default, with `recordings/` auto-added to `.haltd/.gitignore`). Even on sudden USB unplug or debug interruption, captured segments are sealed (`Save 5m` snapshots at any time, and the disconnect banner jumps straight to recovery playback). Switch between `Live`, `Rolling (5 min)`, and `saved/*.hlrec` in the top source selector (or run `Haltd: Open Timeline` offline). Stop a manual `Record` session or open any saved file to replay or **`Export CSV…`** (`Cursor A..B` priority, visible-only filter, **Zero-Order Hold**, relative `0.000 s` timestamps, native Save As dialog).

---

## 5. FreeRTOS, Dual-Debugger Sync & Automatic SVD Peripherals

- **FreeRTOS Tasks View**: Reads TCB and task list offsets directly from ELF DWARF (CM3 / CM4F / CM7), showing task states, priorities, stack high-water marks, and per-task call stacks. `haltd.rtos.threadView` defaults to `currentOnly` (keeping Call Stack focused on the active context like Ozone while listing all tasks in `FreeRTOS Tasks`).
- **Simultaneous Attach with SEGGER Ozone**: Haltd can attach alongside Ozone on the same board; external resumes, halts, and steps update UI state and call stacks, while warning if hardware breakpoints collide.
- **Auto-Cached CMSIS-SVD Peripherals View**:
  - Resolution order: **1) Explicit `svd`** (`.haltd/project.yaml` / `.haltd/local.yaml` or `launch.json`) → **2) Global cache `<cache_root>/svd/files/`** → **3) Installed Ozone / STM32CubeCLT / STM32CubeIDE directories** → **4) Background download** (prefers `Open-CMSIS-Pack/STM32<Family>xx_DFP`, falling back to `cmsis-svd/cmsis-svd-data`).
  - Launches are never blocked waiting on downloads; once cached, `haltd/reloadSvd` hot-reloads the `Peripherals` view. Trigger **`Haltd: Fetch / Refresh Device SVD`** anytime manually.
  - **Read Side-Effect Protection**: Registers such as `DR` / `RDR` / `RXDR` / `RXDATA` / `FIFO` on `USART/UART/LPUART/SPI/I2S/I2C/ADC/SDIO/SDMMC/DCMI/SAI` (plus any SVD `readAction` register) display `<not read: reading changes it>` until explicitly read via inline context menu; bitfields support read-modify-write editing.

---

## 6. Full Customization Reference

Complete reference of extension settings, keybindings, `.haltd/` configs, Lua visualizers, RTT decoders, presets, and environment variables.

### 6.1 VS Code Extension Settings (`settings.json`)

Configure in User or `.vscode/settings.json`:

| Setting | Type | Default | Description |
|---|---|---|---|
| `haltd.path` | `string` | `"haltd"` | Path to `haltd` binary (checks bundled `bin/`, `~/.cargo/bin/`, then `PATH`) |
| `haltd.replaceWatchView` | `boolean` | `true` | Hide built-in Watch view during Haltd sessions and redirect Add to Watch to Live Watch |
| `haltd.rtos.threadView` | `"currentOnly" \| "currentFirst"` | `"currentOnly"` | Call Stack strategy: active context only (Ozone-style) or active task followed by all tasks |
| `haltd.liveWatch.columns` | `string[]` | `["type", "address", "rate"]` | Optional Live Watch columns (`Expression` and `Value` are always shown) |
| `haltd.liveWatch.freshnessDurationMs` | `number` (`0..10000`) | `2500` | Red fade-out duration (ms) for runtime value changes (`0` disables fade, keeps stop-change red) |
| `haltd.liveWatch.openOnDebugStart` | `boolean` | `true` | Automatically reveal the Live Watch panel when a Haltd session starts |
| `haltd.svd.autoDownload` | `boolean` | `true` | Automatically download and cache missing CMSIS-SVD files from official repos |
| `haltd.svd.mirrorPrefix` | `string` | `""` | Optional prefix prepended to GitHub Raw SVD URLs for proxies/mirrors |

### 6.2 Keybindings & Rebinding (`keybindings.json`)

#### Global & Editor Keybindings

| Shortcut | macOS | Scope (`when`) | Command ID | Action |
|---|---|---|---|---|
| `F6` | `F6` | `debugType == haltd` | `haltd.buildAndReload` | Run `preLaunchTask` and incremental flash reload |
| `Ctrl+W` | `Cmd+W` | `inDebugMode && debugType == 'haltd' && editorTextFocus` | `haltd.addSelectionToWatch` | Selection-free smart extract to Live Watch |
| `Ctrl+G` | `Cmd+G` | `inDebugMode && debugType == 'haltd' && editorTextFocus` | `haltd.addSelectionToTimeline` | Selection-free smart extract to Timeline (HSS) |
| `Ctrl+Shift+T` | `Cmd+Shift+T` | `debugType == 'haltd'` | `haltd.openTimeline` | Open Timeline panel |

#### Live Watch Tree-Table Shortcuts (Focused Inside Live Watch)

| Shortcut | Action |
|---|---|
| `↑` / `↓` | Move focus row (`Shift+↑/↓` range select, `Ctrl/Cmd+Click` multi-select) |
| `→` / `←` | Expand / collapse node (or jump to parent from child with `←`) |
| `F2` / `Enter` | Edit writable scalar in place; expand/collapse non-writable parents (`F2` edits root expression) |
| `Del` / `Backspace` | Delete selected watch entries |
| `Ctrl+G` / `Cmd+G` | Send selected rows (supports multi-select) to Timeline (HSS) |
| `Ctrl+R` / `Cmd+R` | Quick-adjust refresh rate (`0–20 Hz`) for selected rows |
| `Ctrl+C` / `Cmd+C` | Copy selected items as `expr = value` |
| `Ctrl+F` / `Cmd+F` | Open in-table filter box |
| `/` or `+` | Focus the bottom `+ Add expression…` input |

#### Custom Rebinding Example (`keybindings.json`)

To keep `Ctrl+W` bound to closing editor tabs while debugging and move Watch extraction to `Alt+W`:

```json
[
  {
    "key": "ctrl+w",
    "command": "-haltd.addSelectionToWatch",
    "when": "inDebugMode && debugType == 'haltd' && editorTextFocus"
  },
  {
    "key": "alt+w",
    "command": "haltd.addSelectionToWatch",
    "when": "inDebugMode && debugType == 'haltd' && editorTextFocus"
  }
]
```

### 6.3 Launch & Attach Configurations (`.vscode/launch.json`)

`.haltd/project.yaml` (plus `.haltd/local.yaml`) is the official single source of truth; `.vscode/launch.json` holds only VS Code entrypoints and optional per-launch overrides:

```jsonc
{
  "version": "0.2.0",
  "configurations": [
    { "name": "Haltd: Build & Debug", "type": "haltd", "request": "launch", "preLaunchTask": "CMake: build" },
    { "name": "Haltd: Attach", "type": "haltd", "request": "attach" }
  ]
}
```

All optional override fields in `launch.json`:

| Field | Requests | Type / Values | Default / Inherited From |
|---|---|---|---|
| `type` | `launch` & `attach` | `"haltd"` | Required |
| `request` | `launch` & `attach` | `"launch" \| "attach"` | `launch` programs/resets; `attach` inspects non-intrusively |
| `device` | `launch` & `attach` | `string` | Optional override; inherits `.haltd/project.yaml` `target.device` |
| `elf` | `launch` & `attach` | `string` | Optional override; inherits `.haltd/project.yaml` `target.elf` |
| `interface` | `launch` & `attach` | `"SWD" \| "JTAG"` | Optional override; inherits `project.yaml` or `"SWD"` |
| `speed` | `launch` & `attach` | `number \| "auto"` | Optional override; inherits `project.yaml` or `4000` kHz (`8000`–`12000` recommended for 1 kHz HSS) |
| `flash` | `launch` | `"changed" \| "always" \| "never"` | Optional override; inherits `project.yaml` or `"changed"` |
| `runToMain` | `launch` | `boolean` | Optional override; inherits `project.yaml` (`true` recommended) |
| `stopOnEntry` | `launch` | `boolean` | Optional override; default `false` (overrides `runToMain`) |
| `preLaunchTask` | `launch` | `string` | `.vscode/tasks.json` task `label` run before debug & on `F6` |
| `project` | `launch` & `attach` | `string` | Default `${workspaceFolder}/.haltd/project.yaml` |
| `svd` | `launch` & `attach` | `string` | Optional override for `project.yaml` `svd`; auto-fetched when omitted |
| `dll` | `launch` & `attach` | `string` | Optional override for `.haltd/local.yaml` `probe.dll` (or legacy `target.dll`) |
| `serial` | `launch` & `attach` | `number \| string` | Optional override for `.haltd/local.yaml` `probe.selector` (or legacy `target.serial`) |
| `rtt.autoDecode` | `launch` & `attach` | `boolean` | Inherits `project.yaml` (`true`) |
| `rtt.autoTimeline` | `launch` & `attach` | `boolean` | Inherits `project.yaml` (`true`) |

### 6.4 Official Project Config & Local Directory Spec (`.haltd/project.yaml` / `.haltd/local.yaml`)

`.haltd/` is Haltd's canonical config and data directory across all clients (CLI / Daemon / WebUI / VS Code / other DAP editors):
- **`.haltd/project.yaml`** (team-shared in Git): MCU, ELF, interface, default clock speed, build command, debug freeze behavior, sampling rates, RTT, rolling recording options, SVD, visualizers.
- **`.haltd/local.yaml`** (machine-local overrides, with `probe` plus `target` / `build` / `svd` overrides): stores personal `probe: { kind, selector, dll }` (backward compatible with legacy `target.serial` / `target.dll`) or higher `speed`; automatically gitignored via `.haltd/.gitignore`.
- **`.haltd/.gitignore`**: automatically maintained idempotently with `recordings/`, `runs/`, `state.json`, `local.yaml`.

```yaml
# .haltd/project.yaml (commit to Git; keep personal serial / dll in .haltd/local.yaml)
target:
  device: "STM32H723VG"                # Required; autocomplete, hover, and unknown-device check
  family: stm32h7                      # Optional: stm32f1 | stm32g4 | stm32h7 | stm32h74 (inferred from device)
  elf: "build/firmware.elf"            # Firmware ELF path (relative to workspace root recommended)
  interface: SWD                       # SWD | JTAG
  speed: 4000                          # kHz or "auto"
  flash: changed                       # changed | always | never
  runToMain: true

build:
  command: "cmake --build build"       # Optional; exposed via haltd project / AI Skill

debug:
  freezeOnHalt: [iwdg1, wwdg1, tim1]   # Freeze peripherals while halted (prevents watchdog resets / PWM lockups)
  flashBreakpoints: auto               # auto (spill after HW limits) | never | always
  maskInterruptsOnStep: true           # Mask interrupts during single-stepping
  vectorCatch: true                    # Intercept HardFault / BusFault / MemManage / UsageFault

sampling:
  periodUs: 1000                       # Sample period in us (also supports rateHz or legacy hss.periodUs)
  watchRateHz: 5                       # Default Live Watch polling rate (0..20 Hz)

svd: path/to/custom.svd                # Optional override (relative to workspace root)
visualizers:                           # Optional custom C++ Lua visualizers
  - .haltd/visualizers.lua

rtt:
  config: .haltd/rtt.yaml              # Reads .haltd/rtt.yaml by default
  autoDecode: true
  autoTimeline: true

recording:
  autoRolling: true                    # Stream segments to .haltd/recordings/rolling/ on connect
  retentionSecs: 300                   # Rolling retention window (seconds; default 5 min)
  maxSizeMb: 512                       # Rolling disk cap (MiB)
  segmentSecs: 10                      # Max segment duration (seconds)
  segmentMaxMb: 4                      # Max segment file size (MiB)
  flushIntervalMs: 200                 # Flush interval (ms)
  syncIntervalMs: 1000                 # Periodic sync_data() fsync interval (ms)
```

> Machine-local override example (`.haltd/local.yaml`, gitignored):
> ```yaml
> probe:
>   kind: auto                           # auto | jlink | probe-rs | xrdap
>   selector: "123456789"                # J-Link serial / probe-rs VID:PID[:SN] / XR-DAP typed selector (usb:<SN> | serial:<port> | tcp:<host[:port]> | mdns:<SN>; legacy target.serial also works)
>   dll: "/opt/SEGGER/JLink/libjlinkarm.so"
> target:
>   speed: 8000
> ```

#### Built-in Family `debug.freezeOnHalt` Peripheral Names

> Defined in `devices/*.yaml` (embedded into the `haltd` binary):

| Profile (`target.family`) | Matching Devices | Allowed `freezeOnHalt` Names |
|---|---|---|
| `stm32f1` | `STM32F1*` | `iwdg`, `wwdg`, `tim1`, `tim2`, `tim3`, `tim4` |
| `stm32g4` | `STM32G4*` | `iwdg`, `wwdg`, `rtc`, `lptim1`, `i2c1`, `i2c2`, `i2c3`, `i2c4`, `tim1`, `tim2`, `tim3`, `tim4`, `tim5`, `tim6`, `tim7`, `tim8`, `tim15`, `tim16`, `tim17`, `tim20`, `hrtim1` |
| `stm32h7` | `STM32H7*` (except H74/H75, e.g. `STM32H723`) | `iwdg1`, `wwdg1`, `rtc`, `lptim1`, `lptim2`, `lptim3`, `lptim4`, `lptim5`, `i2c1`, `i2c2`, `i2c3`, `i2c4`, `i2c5`, `tim1`, `tim2`, `tim3`, `tim4`, `tim5`, `tim6`, `tim7`, `tim8`, `tim12`, `tim13`, `tim14`, `tim15`, `tim16`, `tim17`, `tim23`, `tim24` |
| `stm32h74` | `STM32H74*` / `STM32H75*` | `iwdg1`, `wwdg1`, `rtc`, `lptim1`, `lptim2`, `lptim3`, `lptim4`, `lptim5`, `i2c1`, `i2c2`, `i2c3`, `i2c4`, `fdcan`, `hrtim`, `tim1`, `tim2`, `tim3`, `tim4`, `tim5`, `tim6`, `tim7`, `tim8`, `tim12`, `tim13`, `tim14`, `tim15`, `tim16`, `tim17` |

### 6.5 Custom C++ Type Visualizers (`.haltd/visualizers.lua`)

Built-in rules cover `units::unit_t`, `Eigen::Matrix` / `Quaternion`, `std::array` / `std::tuple` / `std::optional` / `std::variant` / `std::span` / `std::basic_string_view<char>`, and `etl::vector` / `ivector` / `array` / `string`.

User `visualizer { ... }` rules loaded via `.haltd/project.yaml` take precedence over built-in rules.

#### Rule Interface & Host Handle Methods

```lua
visualizer {
  -- Lua pattern matching canonical DWARF type name (after stripping typedef/cv)
  match = "^MyNs::RingBuffer<(.+), (%d+)>$",

  -- Optional summary string (`captures` contains match groups)
  summary = function(v, captures)
    local cap = tonumber(captures[2])
    local cnt = v:field("count_"):num()
    return string.format("size=%d/%d", math.floor(cnt), cap)
  end,

  -- Optional child list.
  -- `resolving == true` when statically resolving addresses for Live Watch / Timeline (e.g. buf[0]);
  -- expose potential slots even when empty so signals can be bound up front.
  children = function(v, captures, resolving)
    local elems = v:field("storage_"):elements()
    local cnt = resolving and #elems or math.min(#elems, math.floor(v:field("count_"):num()))
    local out = {}
    for i = 1, cnt do
      out[#out + 1] = { name = "[" .. (i - 1) .. "]", value = elems[i] }
    end
    return out
  end,
}
```

**Value Handle `v` Methods**:

| Method | Returns / Behavior |
|---|---|
| `v:field(name)` | Child struct/class field handle (searches base classes too); throws -> falls back cleanly |
| `v:has(name)` | `boolean` indicating whether member `name` exists |
| `v:num()` | Reads integer, enum, bool, float, or pointer as Lua number |
| `v:str()` | Formats child handle with Rust default summary renderer |
| `v:type()` | C/C++ type string of this handle |
| `v:deref()` | Dereferences pointer/reference (equivalent to `v:at(0)`) |
| `v:at(index)` | Pointer element offset by `index` |
| `v:pointee_size()` | Byte size of pointee/referenced type |
| `v:cstring(len)` | Reads up to `len` bytes from `char*` into a Lua string |
| `v:elements()` | 1-based Lua table of all direct array/container elements |
| `v:tuple()` | Element handle list for `std::tuple` |

> **Virtual Member Path Expressions (`VirtualMembers`)**: Child names returned by rules (e.g., `value` or `[0]`) become addressable in Live Watch / Timeline expressions directly—for instance `g_opt.value`.

### 6.6 Custom RTT Structured Decoding (`.haltd/rtt.yaml` & Lua Decoders)

Enabled automatically whenever `_SEGGER_RTT` exists in the ELF or `.haltd/rtt.yaml` is present. **Zero-config auto-decoding** runs when no `rtt.yaml` is specified:
1. **`auto-struct`**: Name your `SEGGER_RTT_ConfigUpBuffer` channel `Type`, `struct:ns::Type`, or `Type@0xA55A` (`@0x...` enables sync-word framing; without `@0x...` or `sync`, firmware must use `SEGGER_RTT_MODE_NO_BLOCK_SKIP`). All scalar fields decode as `<channel>.<field>`.
2. **`auto-text`**: Remaining text channels preserve full terminal output while extracting `name=value` / `name: value` numbers per line (ignoring `0x` hex and `1.2.3` versions; up to 32 signals per channel).

#### Explicit `.haltd/rtt.yaml` Example

```yaml
controlBlock: auto                 # auto (reads _SEGGER_RTT from ELF) or hex like 0x24000000
channels:
  0:
    name: log
    type: text
    ansi: true
  1:
    name: sysview
    type: systemview
    file: build/trace.SVDat
  2:
    name: telemetry
    type: struct
    sync: 0xA55A                   # Sync word; optional struct `seq` field tracks drops
    struct: TelemetryFrame         # Qualified C/C++ struct/class name in ELF
    timestamp:                     # Optional cycle counter field to remove USB jitter
      field: cyccnt
      clockHz: 550000000
    timeline:                      # Optional field filter pushed to Timeline (defaults to all numeric fields)
      - jointPos[0..6]             # Inclusive [a..b] range expansion supported
      - { expr: loopUs, group: timing }
  3:
    name: metrics
    type: text-regex
    group: control                 # Optional default Timeline group
    pattern: 'err=(?P<err>-?\d+(?:\.\d+)?)\s+iq=(?P<iq>-?\d+(?:\.\d+)?)'
  4:
    name: motor
    type: lua
    script: .haltd/decode_motor.lua
```

#### Custom Binary Lua Decoder (`.haltd/decode_*.lua`)

When `type: lua`, define global `decode(bytes, state)`:
- `bytes`: newly read raw bytes from the RTT channel;
- `state`: persistent Lua table preserved across calls (store partial tail frames in `state.rest`);
- Returns: array of `{ signal_name (string), rel_time_sec (number | nil), value (number) }`.

```lua
-- .haltd/decode_motor.lua: decodes fixed 6-byte [0xAA, 0x55, iq_i16_le, id_i16_le] frames
function decode(bytes, state)
  local buf = (state.rest or "") .. bytes
  local out = {}
  local pos = 1
  while pos + 5 <= #buf do
    local b0, b1 = buf:byte(pos, pos + 1)
    if b0 == 0xAA and b1 == 0x55 then
      local iq = string.unpack("<i2", buf, pos + 2) * 0.01
      local id = string.unpack("<i2", buf, pos + 4) * 0.01
      out[#out + 1] = { "motor.iq_A", nil, iq }
      out[#out + 1] = { "motor.id_A", nil, id }
      pos = pos + 6
    else
      pos = pos + 1
    end
  end
  state.rest = buf:sub(pos)
  return out
end
```

### 6.7 Workspace Presets & Persistent State (`.haltd/timeline-presets.json` / `state.json`)

- **`.haltd/timeline-presets.json`**: Managed via Timeline **Presets** toolbar; stores `activePreset`, `rateHz`, `division`, `splitLanes`, `showBands`, `signals` (`kind`/`expr`/`mode`/`group`/`color`/`hidden`), and `tracks` (Y-bounds & collapsed heights).
- **`.haltd/state.json`**: Automatically persists Live Watch `watches` (`expr`, `rateHz`, `format`) and `liveWatch` layout (`visibleColumns`, `columnWidths`, `formats`).
- **Git guidance**: Commit `.haltd/project.yaml`, `.haltd/rtt.yaml`, `.haltd/visualizers.lua`, `.haltd/timeline-presets.json`, and `.haltd/.gitignore`; `recordings/`, `runs/`, `state.json`, and `local.yaml` are auto-ignored.

### 6.8 MCU Metadata (`crates/targets` + `devices/*.yaml`) & Env Vars / Cache Layout

Flash/RAM layouts come from the built-in probe-rs Registry. `haltd devices` merges the Registry and available J-Link catalog; membership does not imply debug or flash support. Substring search only suggests candidates. Memory maps require a unique full model or declared package (e.g. `STM32H743IIT6` selects `STM32H743II`). J-Link still receives the original string. Unknown models no longer inherit a representative layout. `devices/<family>.yaml` configures post-connect and freeze policies independently.

Migrating from 0.9.3: F1/G4 models formerly sharing sizes now have individual layouts. Registry regions replace the old F4 nonvolatile map and L4/H7 bank groupings. H743 no longer assumes an extra D2 alias or 4 KiB backup SRAM. Multicore H745/H747 devices are no longer treated as single-core H743 parts. Specify the full target name and check sampling ranges against the actual map.

**Global Cache & Environment Variables**:

| Variable | Default / Effect |
|---|---|
| `HALTD_CACHE_DIR` | Override global cache root (Linux default `$XDG_CACHE_HOME/haltd` or `~/.cache/haltd`; Windows default `<Documents>\haltd`) |
| `HALTD_PROBE` | Override probe backend (`auto` \| `jlink` \| `probe-rs` \| `xrdap`) |
| `HALTD_XRDAP_TCP_DEPTH` | Experimental: explicit XR-DAP TCP `SUB_READ` prefetch depth (`1..=4`, default `1`) |
| `HALTD_DLL` | Explicit path to `libjlinkarm.so` or `JLink_x64.dll` |
| `HALTD_DEVICE` | Override default CLI device (`STM32H723VG`) |
| `HALTD_LOG` | CLI log filter (e.g. `info`, `jlink=trace`; daemon `serve.log` stays at `info`) |

Cache subdirectories: `index/` (`blake3` ELF symbol caches), `svd/` (`files/` and repo `index/`), `recordings/` (global fallback `.hlrec` / CSV dir), and `serve.log` (resident daemon log).

---

## 7. End-to-End Case Study: 7-DOF Robotic Arm Gravity Compensation

This walkthrough uses a real **STM32H723VG + C++20 + FreeRTOS dual-arm robot firmware** to extract `ConceptArm::leftArm` in `App/src/thread.cpp`, verify gravity-compensation torques in Live Watch, and plot/export them at 1 kHz in Timeline.

### Context & Project Layout

Built with CMake + `arm-none-eabi-g++` (`C++20 -O2 -g -gdwarf-5`):
- `App/RoboArm/roboArm.hpp`: declares global arm objects under `namespace ConceptArm`: `extern LeftArm leftArm; extern RightArm rightArm;`
- `App/RoboArm/ConceptArmCore.hpp` & `RoboArmType.h`: contains:
  - `frame_.jointState.angle` (`std::array<units::angle::radian_t, 7>`)
  - `frame_.jointState.measuredTorque` (`std::array<units::torque::newton_meter_t, 7>`)
  - `dynamicsData_.modelTorque` (`std::array<units::torque::newton_meter_t, 7>`)
  - `externalForceState_.residual.value` (residual external torque after subtracting model)
- `App/src/thread.cpp`: `RoboArmThread` runs the control loop every 1 ms:
  ```cpp
  if (!std::holds_alternative<std::monostate>(ConceptArm::leftArm.getStatus())) {
      ...
  } else ConceptArm::leftArm.tick();
  ```

### Step 1: One-Click Project Setup & SVD Auto-Fetch

1. Open the workspace in VS Code and run **`Haltd: Configure Project`** (`Ctrl+Shift+P`);
2. Select **`STM32H723VG`** from the chip hints detected in `CMakeLists.txt`;
3. Haltd locates `build/eng27Arm.elf` and links task `CMake: build`, writing `.haltd/project.yaml` and minimal `.vscode/launch.json`:
   ```yaml
   # .haltd/project.yaml
   target:
     device: "STM32H723VG"
     family: stm32h7
     elf: "build/eng27Arm.elf"
     interface: SWD
     speed: 4000
     flash: changed
     runToMain: true
   build:
     command: "cmake --build build"
   ```
   ```jsonc
   // .vscode/launch.json
   {
     "version": "0.2.0",
     "configurations": [
       { "name": "Haltd: Build & Debug", "type": "haltd", "request": "launch", "preLaunchTask": "CMake: build" },
       { "name": "Haltd: Attach", "type": "haltd", "request": "attach" }
     ]
   }
   ```
4. Simultaneously, `STM32H723.svd` downloads in the background from `Open-CMSIS-Pack/STM32H7xx_DFP` into `<cache_root>/svd/files/`.

> **Bandwidth Tip**: To sample multiple joint channels simultaneously at **1 kHz** on Timeline, raise `speed` from `4000` to **`8000`** or **`12000`** (as signal integrity allows), scaling per-frame HSS budget from `150 B` to `300–450 B`.

### Step 2: Configure Safety Protections in `.haltd/project.yaml`

Prevent watchdog resets while halted and configure 1 kHz HSS + 5 Hz Live Watch:

```yaml
target:
  family: stm32h7

debug:
  freezeOnHalt: [iwdg1, wwdg1]
  flashBreakpoints: auto
  maskInterruptsOnStep: true
  vectorCatch: true

sampling:
  hss:
    periodUs: 1000
  watchRateHz: 5
```

### Step 3: One-Key Watch `ConceptArm::leftArm` Without Highlighting

1. Pick **`Haltd: Attach`** (`F5`) if the board is already running (or **`Haltd: Build & Debug`** to flash and run);
2. Open `App/src/thread.cpp` at `ConceptArm::leftArm.tick();`;
3. **Without highlighting**, place the cursor on `leftArm` and press **`Ctrl+W`**:
   - Haltd follows `::` and enclosing `DocumentSymbol` context to resolve **`ConceptArm::leftArm`**;
   - **Live Watch** reveals `ConceptArm::leftArm` (click **Pop out** anytime to inspect side-by-side in an editor tab).
4. Expand arrows `▸`:
   - `ConceptArm::leftArm` → `private` members `frame_` and `dynamicsData_` expand cleanly from DWARF;
   - Built-in `std::array` and `units::unit_t` visualizers display `0.5234 rad`, `1.842 N·m`, etc. with live change highlights.

### Step 4: Plot Joint Compensation Torques & Export CSV

1. `Ctrl`-select shoulder/elbow signals in Live Watch (`[1]`, `[3]` of `angle`, `measuredTorque`, `modelTorque`, `residual.value` — 8 floats = `32 B`, running cleanly at 1 kHz HSS even at 4 MHz SWD!) and press **`Ctrl+G`**:
   - Drag `angle` into `Joint Angles (rad)` and group `measuredTorque`, `modelTorque`, and `residual` into `Torque Compare (N·m)`;
   - Save via **Presets → Save as New Preset…** (`LeftArm Gravity Cal`).
2. Switch `Sample` to **`1 kHz`**, click **`Record`**, gently move the arm through test poses, then stop and click **`Export CSV…`** with **Zero-Order Hold** and relative `0.000 s` timestamps.
3. Adjust link parameters in C++, hit **`F6`** (Build & Reload): Haltd recompiles, flashes changed sectors, and automatically rebinds all expanded watches and Timeline tracks.

---

## 8. CLI, AI Closed-Loop Skill Workflow & Troubleshooting

### CLI (`haltd`)

`haltd` works standalone with structured `--json` output, deterministic exit codes, and daemon reuse. Inside any directory containing `.haltd/project.yaml`, missing flags inherit automatically via **`CLI flags / HALTD_* env > .haltd/local.yaml > .haltd/project.yaml > defaults (STM32H723VG / SWD / 4000 kHz)`** with zero dependency on `.vscode/`:

```bash
# Project init, config patching & offline ELF analysis (no probe required)
haltd project init --device STM32H723VG --elf build/firmware.elf --json
haltd project --json
haltd project set --flash changed --speed 8000 --json
haltd probe select --kind xrdap --selector usb:<SN> --json
haltd svd resolve STM32H723VG --json
haltd svd fetch STM32H723VG --json
haltd symbols --inspect g_pid --depth 2 --json
haltd symbols firmware.elf --lookup main
haltd symbols --sizes --top 15 --json

# Probe & target operations (auto-inherits device/elf from .haltd/ and forwards to active daemon)
haltd info --fault --json
haltd flash --json
haltd read g_state.speed --json
haltd write g_kp 0.45 --yes --json
haltd halt --json && haltd go --json && haltd reset --halt
haltd break-at main --locals --backtrace --json
haltd wait-for "g_ready == 1" --timeout 5s --json
haltd assert "g_err == 0" --json
haltd capture --expr g_ref --expr g_pos --duration 3s --rate 500 --allow-partial --json
haltd record list --json
haltd record save --last 60s --json
haltd record export rolling --csv run.csv --zoh --json
haltd record prune --keep-days 7 --json
haltd export run.hlrec --csv run.csv --zoh --json
haltd rtt --channel 0 --duration 2s --json
haltd rpc eval.read '{"target":"uwTick"}' --json
haltd devices --filter STM32H7 --json
haltd probe list --json                                      # List local probes without attaching or browsing LAN
haltd probe list --lan --timeout-ms 1500 --json              # Opt-in mDNS scan for LAN XR-DAP probes (preview)
haltd probe xrdap wifi status --selector usb:<SN> --json     # Read-only local XR-DAP Wi-Fi status (usb:/serial:, never writes config)
haltd probe udev status --json                               # Linux: inspect USB udev rule status and permission-denied probes
sudo haltd probe udev install                                # Linux: install 69-haltd.rules (XR-DAP / CMSIS-DAP v2 / ST-Link)
```

Common global flags: `--json`, `--port <port>` (default `47110`), `--no-daemon` (fail with exit code `6` if probe is busy), `--probe <kind>`, `--interface <swd|jtag>`, `--speed <khz>`, `--serial <selector>` (alias `--selector`), `--dll <path>`, `--log <filter>`. Run `haltd --help` for full help.

| Exit Code | Meaning |
|---|---|
| `0` | Success |
| `1` | Usage / invalid argument or missing write confirmation (`--yes` / `HALTD_ALLOW_WRITE=1`) |
| `2` | Probe missing or failed to open |
| `3` | Target read/write/flash failure |
| `4` | ELF / symbol resolution error |
| `5` | Assertion / `wait-for` / `analyze.py` metric failure |
| `6` | Probe busy (`--no-daemon`) |

> Debugging starts a background `haltd` daemon holding the probe on `127.0.0.1:47110` (WebSocket `/ws` + HTTP `POST /api/rpc`; see **[ws-protocol.en.md](ws-protocol.en.md)**). During active IDE sessions, compatible CLI commands forward seamlessly through the daemon.

### AI Closed-Loop Skill Workflow (No MCP Required)

Install the bundled CLI-driven skill (`skills/haltd/`) for mainstream AI coding agents or any custom directory, with built-in version alignment checks:

```bash
haltd skill install --target claude             # installs to .claude/skills/haltd/
haltd skill install --target agents             # installs to .agents/skills/haltd/
# Additional targets: codex | cursor | gemini | copilot | windsurf | opencode
# Add --global for user-wide install, or --path <DIR> for any custom directory
haltd skill check --json                        # verify installed skill version matches haltd
haltd skill update --all --json                 # update outdated installed skill bundle(s)
```

Built-in scripts use Python stdlib only:
1. **Discover & check symbols**: `haltd project --json` and `haltd symbols --inspect` / `--sizes`;
2. **Flash & verify entry**: `haltd flash --json` and `haltd break-at main --locals --json`;
3. **Capture & assert**: `scripts/capture.py` (archives `samples.csv` + `meta.json` under `.haltd/runs/<ts>/`) and `scripts/analyze.py --spec verify.yaml` (computes steady-state error, overshoot, settling time, exiting `5` on threshold miss).

### Troubleshooting

| Symptom | Suggested Action |
|---|---|
| J-Link library not found | Verify SEGGER J-Link driver installation; configure `probe.dll` in `.haltd/local.yaml` (legacy `target.dll` also supported), or pass `--dll` / `HALTD_DLL` |
| Cannot connect to target | Run `haltd info [--device <MCU>]`; check SWD wiring/power or lower `speed` |
| `Ctrl+W` does nothing or misses namespace | Ensure Haltd debug is active, a C/C++ language extension (e.g. `clangd`) provides symbols, and cursor is not on a call return chain like `fn().x` |
| Empty Peripherals view / missing SVD | Run `Haltd: Fetch / Refresh Device SVD`; behind firewalls set `haltd.svd.mirrorPrefix` or set `svd` in `.haltd/project.yaml` / `local.yaml` |
| Unbound gray breakpoints | Ensure ELF was built from current source with `-g` and the line emitted instructions |
| No waveforms in Timeline | Check `Sample` rate is not `Off`, target is running, and variables are global/static |
| Signals won't fit in HSS | Reduce variable count/sizes, raise SWD `speed`, lower sample rate, or switch to `auto`/`poll` |
| No RTT output | Confirm firmware initializes RTT and `_SEGGER_RTT` exists in ELF (`SEGGER_RTT_MODE_NO_BLOCK_SKIP` recommended for binary telemetry) |
| Windows flash path error | Windows J-Link DLL accepts system ANSI codepage (`CP_ACP`) paths only; avoid characters outside the active Windows codepage |
| Other diagnostics | Run **`Haltd: Collect Diagnostics`** and inspect Output panel `Haltd` and `<cache>/serve.log` |

### Known Limitations & Hardware Verification Status

- **Hardware verified**: **STM32F103C8**, **STM32G4**, **STM32H723** with **J-Link V9**; **STM32H74x/H75x** profile is authored from `RM0433` and awaiting full hardware test coverage. Other Cortex-M / STM32 parts connect cleanly without family-specific `DBGMCU` / `freezeOnHalt` maps.
- Interactive probe dialogs (read-protection unlock or J-Link firmware updates) should be completed beforehand so the background daemon does not stall.
- If `runToMain: true` is set on firmware that deadlocks before `main`, click Pause or Stop to interrupt waiting.
- **Offline playback**: `.hlrec` recordings and `.haltd/recordings/rolling/` can be replayed offline in Timeline (`Haltd: Open Timeline` / source switcher) or exported to CSV via `haltd record export`.
