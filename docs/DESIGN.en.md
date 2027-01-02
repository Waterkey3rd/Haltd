# Haltd Architecture & Design Document

> [中文](DESIGN.md) | **English**
>
> All `DESIGN §x` references in source comments point to the matching section below (same numbering as the Chinese document).

---

## Table of Contents

1. [Positioning & Goals](#1-positioning--goals)
2. [Design Inputs & Target Project Assumptions](#2-design-inputs--target-project-assumptions)
3. [Feature Scope](#3-feature-scope)
4. [Overall Architecture](#4-overall-architecture)
5. [Module Detailed Design](#5-module-detailed-design)
6. [External Protocols](#6-external-protocols)
7. [Configuration Files](#7-configuration-files)
8. [VS Code Extension](#8-vs-code-extension)
9. [Other Editor Integrations](#9-other-editor-integrations)
10. [Firmware Conventions](#10-firmware-conventions)
11. [Performance Targets & Budgets](#11-performance-targets--budgets)
12. [Repository Layout](#12-repository-layout)
13. [Testing Strategy](#13-testing-strategy)
14. [Appendix](#14-appendix)

---

## 1. Positioning & Goals

**Haltd is a general-purpose embedded debugging kernel** with a resident daemon, standard DAP, and an HTTP/WebSocket data plane. It is designed for low CPU and memory overhead, a small deployment footprint, fast control and analysis, and deep firmware debugging. The current debug engine serves Cortex-M, with STM32 as its primary target. Architecture-neutral data and extension contracts leave room for additional targets. See the [hardware evidence](verification.md) for specific combinations.

### 1.1 Core Pain Points Solved

| Pain Point | Root Cause |
|---|---|
| Editor vs. debugger fragmentation | External GUI debuggers require reloading the ELF and configuration after rebuilding |
| Slow loading of large C++ firmware | Hundred-MB template-heavy DWARF payloads are re-parsed from scratch on every launch |
| Poor `-O2` stepping and inspection | Multiple addresses per line, heavy inlining, omitted frame pointers, registerized locals |
| Trade-off between live observation and control | Need live variables, waveforms, and RTT telemetry without halting real-time control loops |

### 1.2 Core Goals

- **G1**: Full source-level debugging inside VS Code and compatible DAP clients (breakpoints, conditional/data breakpoints, `-O2` stepping, stack unwind, locals, registers, SVD peripherals, HardFault diagnosis, FreeRTOS awareness).
- **G2**: **Live Watch** (brokered stamped reads and controller-approved bounded parameter tuning, breakpoint stack locals `Locals — #k func()`, and offline ELF layout inspection) and **Timeline** (1 kHz HSS / ProbeTimed / automatic poll fallback / RTT decoding unified onto one time axis, 2-minute hot RAM ring + explicit immutable **HLREC v3 Runs**, isolated offline Views, and read-only operator analysis).
- **G3**: **Build & Reload** (`F6`) with incremental sector flashing and hot symbol reloading without disconnecting the probe, automatically rebinding breakpoints and watches.
- **G4**: Complete usability under **RelWithDebInfo (`-O2 -g`)** builds.

[Cortex-M instruction stepping](disassembly.md) runs in the engine. Disassembly uses an optional decoder.

### 1.3 Explicit Non-Goals

- ETM instruction trace, code coverage, and power profiling (requires J-Trace / proprietary probes).
- SWO (ITM / PC sampling): target SWO pins may be muxed to peripherals; `probe-api` only reserves an `SwoApi` extension trait.

---

## 2. Design Inputs & Target Project Assumptions

| Dimension | Assumption & Characteristics | Architectural Impact |
|---|---|---|
| MCU / Core | ARM Cortex-M3 / M4F / M7 (e.g., STM32F1 / G4 / H7; 32-bit `DWT_CYCCNT` wraps every ~7.95 s at 540 MHz) | Budgeted for typical 8 FPB + 4 DWT comparators; clock sync & cycle counters handle 32-bit wrap |
| Build & Optimization | C/C++ RelWithDebInfo (`-O2 -g`, `-ffunction-sections`, commonly `-fno-rtti -fno-exceptions`) | Must handle split line addresses, inline virtual frames, omitted frame pointers, `<optimized out>` (§5.4, §5.5.3) |
| Debug Info Size | DWARF 5 (`.debug_loclists`, `.debug_rnglists`, `.debug_line_str`, `.debug_frame`), ELFs up to hundreds of MB, often without `.debug_names` | Symbol engine uses `mmap` + content-hash disk cache + `rayon` parallel indexing + lazy CU parsing (§5.3) |
| RTOS | Bare-metal or FreeRTOS (`ARM_CM3` / `ARM_CM4F` / `ARM_CM7` ports) with zero firmware modifications | Task state and context offsets are derived dynamically from DWARF types (§5.5.6) |
| SWO Pin | Assumes SWO may be unavailable on the board (e.g., muxed to SPI) | All telemetry uses AHB-AP / HSS and RTT without relying on SWO |
| Debug Probe | J-Link, `probe-rs`, or XR-DAP | Each backend exposes its own capabilities through the probe interface. The actor serializes calls to the selected probe; [verified combinations](verification.md) are tracked separately. |

---

## 3. Feature Scope

| # | Capability | Haltd Implementation | Module |
|---|---|---|---|
| F1 | Source & function breakpoints | DAP `setBreakpoints` / `setFunctionBreakpoints`; FPB hardware first, spilling to flash breakpoints per config | `engine/breakpoints` |
| F2 | Run control & stepping (over / into / out) | Hybrid stepping algorithm tuned for `-O2` and inlined calls (§5.5.3) | `engine/step` |
| F3 | Call stack (exception + inline frames) | `.debug_frame` CFI unwind, inserts `<exception N>` on `EXC_RETURN` and expands inline virtual frames | `symbols/unwind` |
| F4 | Local Data | DWARF location list evaluation at active PC; register locals mapped to synthetic addresses; `<optimized out>` when unavailable | `symbols/loc` |
| F5 | Global / Watched Data | Live Watch: brokered `read.ram` and controller-approved `param.write`, stack locals, and offline ELF inspection | `server/runtime`, `vscode-ext` |
| F6 | Data Sampling + Timeline | 1 kHz HSS / ProbeTimed block sampling with polling fallback; dual-canvas multi-track oscilloscope + backend real FFT spectrum | `sampler`, `tsdb`, `analysis`, `webui` |
| F7 | Terminal (RTT) | J-Link RTT engine; terminal and WebUI share `stream.send` | `rtt`, `server/dap` |
| F8 | Download & ELF hot reload | Guarded Build & Reload (`F6`): UID verification + incremental sector flash, parallel symbol rebuild, fail-closed quarantine | `engine`, `server/dap` |
| F9 | RTT decoding onto Timeline | Zero-config ELF struct / `key=value` decoding plus explicit `rtt.yaml` (`text`, `text-regex`, `struct`, `systemview`) | `rtt/decode` |
| F10 | Conditional BP, hit counts, logpoints | Fast shallow unwind & host evaluation on hit, auto-resuming when false | `engine/conditions` |
| F11 | Data watchpoints | Direct CoreSight DWT comparator programming via DAP `dataBreakpoints` | `engine/breakpoints`, `probe-jlink` |
| F12 | CPU registers (incl. FPU) | `Registers` scope in Variables (`r0–r15`, `xPSR`, `MSP/PSP`, `PRIMASK/BASEPRI/FAULTMASK/CONTROL`, `FPSCR`, `s0–s31`) | `engine/session`, `server/dap` |
| F13 | Peripheral registers (CMSIS-SVD) | `svd` crate parser (`derivedFrom`, `dim`, `cluster`) with read-side-effect protection | `svd`, `engine`, `vscode-ext` |
| F14 | Memory view | DAP `readMemory` / `writeMemory` | `server/dap`, `engine` |
| F15 | Fault analysis | `DEMCR` vector catch halts on entry; decodes `CFSR`/`HFSR`/`MMFAR`/`BFAR`/`AFSR` and unwinds past exception frame | `engine/fault` |
| F16 | Cycle counter | `DWT_CYCCNT` delta on each stop converted to microseconds (32-bit wrap aware) | `engine/session` |
| F17 | RTOS task awareness (FreeRTOS) | Task status, priority, `0xA5` stack high-water mark, per-task call stacks | `engine/rtos` |
| F18 | Expression evaluation & zero-Lua visualizers | Precedence-climbing C/C++ evaluator + pure-Rust / YAML declarative rules & Chip Pack validation | `symbols/expr`, `catalog` |
| F19 | Explicit HLREC v3 Runs, offline analysis & export | Immutable `.hlrec3` segments (`blake3`-sealed + atomic `run_manifest.json`), offline Bundle v1, isolated read-only Views (`view.*`), read-only operators & diff (`operator`), streaming CSV/JSONL & PNG export | `run`, `operator`, `tsdb`, `server`, `haltd`, `webui` |
| F20 | Offline snapshots | Not implemented | — |
| F21 | `.jdebug`-like automation scripts | Not implemented; official project config lives in `.haltd/project.yaml` (+ gitignored `.haltd/local.yaml`), automated via zero-arg `--json` CLI (`POST /api/rpc`) and bundled AI Skill (`skills/haltd/`) | `engine/project`, `haltd`, `skills/haltd` |
| F22 | Disassembly / instruction stepping | Cortex-M, optional decoder | [Design (Chinese)](disassembly.md) |
| F23 | ETM trace / coverage | Out of scope | — |
| F24 | Power profiling | Out of scope | — |
| F25 | SWO (ITM / DWT trace) | Out of scope; `SwoApi` trait reserved in `probe-api` | `probe-api` |

---

## 4. Overall Architecture

```
┌─────────────── VS Code Extension (TS) ───────────────┐    ┌─── CLI (`haltd`) / Other DAP / Browser ───┐
│ DebugAdapterDescriptorFactory │ Thin Editor Host     │    │ haltd --json (`POST /api/rpc` or direct) │
│ Peripherals & FreeRTOS Views  │ Device Assist        │    │ nvim-dap (stdio) │ Browser /timeline,/rtt │
│ Webview Shell (reuses webui Preact / CanvasPlot)     │    │                  │         /watch,/info   │
└──────┬──────────────────────────────┬────────────────┘    └───────────┬──────────────────┬───────────┘
       │ DAP (`haltd dap` stdio↔TCP)  │ WebSocket / HTTP                │ DAP (stdio)    │ WS/HTTP
       ▼                              ▼                                 ▼                ▼
┌───────────────────────────────── haltd v2 Resident Daemon (Rust) ─────────────────────────────┐
│  server:    DAP Server (TCP 47211) │ HTTP static + WebSocket/HTTP JSON-RPC/binary (TCP 47210) │
│             V2Runtime + Entry Gate + RunService + Single HardwareExecutor Seam                │
│  protocol:  Single Wire/DTO SSOT (`haltd-protocol`) → `webui/src/protocol.ts` canonical TS    │
│  contracts / session: Single-authority `ControlBroker`, bounded tuning, controlled tools      │
│  ─────────────────────────────────────────────────────────────────────────────────────────── │
│  engine:    Session FSM │ BP/DWT │ -O2 Step │ Fault │ FreeRTOS │ SVD │ `.haltd/` Config SSOT  │
│  sampler:   HSS/ProbeTimed Planner & Poll Fallback │ Clock Sync │ DisconnectTracker           │
│  rtt:       RTT Discovery & Polling │ Decoders (auto-struct/auto-text/text/regex/struct/sv)   │
│  tsdb:      2-Min Hot Ring Buffers │ 64B Summary Pyramid │ Streaming CSV/JSONL Export         │
│  run / operator: Immutable HLREC v3 Runs │ Offline Bundle v1 │ Compat Corpus │ Operators/Diff │
│  analysis:  RealFFT / RustFFT         │ Windows │ Welch Averaging │ Harmonics & THD          │
│  symbols:   ELF mmap + blake3 cache │ Parallel Name Index │ Lazy DWARF 5 │ CFI Unwind │ Expr │
│  catalog:   Zero-Lua Declarative Visualizers (units/Eigen/std/etl + .haltd/visualizers.yaml)  │
│  ─────────────────────────────────────────────────────────────────────────────────────────── │
│  probe-api (ProbeActor P0..P4)  ←──  probe-jlink / probe-probers / probe-xrdap             │
│                                                  └──  probe-mock  (Sim & Disconnect/Replay)  │
└──────────────────────────────────────────────────┬───────────────────────────────────────────┘
                                                   │ libloading (libjlinkarm.so / JLink_x64.dll)
                                                   ▼
                                          J-Link Probe ── SWD/JTAG ── Cortex-M MCU
```

### 4.1 Key Design Decisions

| Decision | Rationale |
|---|---|
| **Resident daemon** outliving individual DAP sessions | Reuses probe connection and loaded `SymbolDb` across launches and reloads |
| **DAP for run control; WebSocket for high-rate streams** | Native editor breakpoints/stacks use DAP while 1 kHz waveforms, RTT, and Watch bypass DAP request queuing |
| **Embedded WebUI** (`rust-embed` + `axum`) | VS Code Webview iframe and external browsers share identical `webui/` assets |
| **Single-threaded `ProbeActor`** | J-Link DLL is not thread-safe; one actor thread with 5 priority queues keeps high-rate polling from blocking steps |
| **Content-addressed `blake3` ELF cache** | Parallel DWARF name indexing runs once per ELF binary, avoiding full re-scans |
| **Shared `Tsdb` time origin** | HSS, polled signals, RTT telemetry, and control/fault events share monotonic nanoseconds from daemon start |
| **Canonical protocol & shared core SSOT** | `crates/protocol` owns wire constants, exit codes, and DTOs, while `webui/src/protocol.ts` is the sole TS source (re-exported by `vscode-ext/src/shared/protocol.ts`); `engine::project` and `haltd_run::export` unify config & HLREC v3 export across CLI and daemon |
| **Probe-decoupled resident daemon** | Daemon starts cleanly without a probe (`haltd serve --ensure`) to serve offline project discovery, symbol inspection, device catalog, preset CRUD, Pack matrix, and offline Run analysis |
| **Loopback & Origin isolation** | DAP (`47211`) and HTTP/WS (`47210`) bind only `127.0.0.1`; WS/HTTP allow `127.0.0.1` / `localhost` origins or Origin-less CLI clients |

### 4.2 Processes & Lifecycle

- **`haltd serve` (with `--ensure`)** (default HTTP/WS `47210`, DAP `47211 = DEFAULT_PORT + 1`): resident daemon owning `V2Runtime` (`ControlBroker` + `RunService`), `Session`, `Sampler`, `Rtt`, `ControlBus`, and `Tsdb`. Can be ensured offline without a hardware probe (`haltd serve --ensure`) to serve `project.discover`, `symbols.*`, `devices.list`, `timeline.presets.*`, `run.list / summary`, `view.*`, `analyze.*`, and `pack.*`.
- **`haltd dap`** (`crates/server/src/bridge.rs`): lightweight stdio ↔ TCP 47211 bridge spawned by editors. Spawns detached `haltd --log info serve --dap-port <port>` logging to `<cache>/serve.log` if 47211 is unreachable and verifies `/api/identity` (`channel: "v2"`, `protocolVersion: 2`, `buildId`).
- **Single-authority hardware arbitration + CLI/Web coexistence**: Only one DAP controller may hold exclusive execution control at a time; WebSocket/HTTP clients coordinate through `ControlBroker` RPCs (`control.request`, `param.request`/`write`, `read.ram`, `plan.*`, `run.*`, `tool.*`), while retired unbrokered direct hardware RPCs are blocked and audited at `entry_gate`.
- **Idle timeout (`IdleTracker`)**: Defaults to `--idle-exit-secs 30` (`0` disables exit). Once DAP disconnects, only an active explicit HLREC v3 Run keeps the probe alive; otherwise the probe is released cleanly while preserving the hot ring and offline Views.

### 4.3 Kernel Boundaries

The [kernel contract](architecture.en.md) defines ownership, Plan/Session/Run/View, overload boundaries, and placement of extension work. Follow it when adding a client, probe, or analysis path. The [extension case studies](extension-cases.md) trace examples from Git history to current behavior and regression tests.

---

## 5. Module Detailed Design

### 5.1 `probe-api`: Probe Abstraction

Defines hardware-agnostic traits and target descriptors (`crates/probe-api/src/lib.rs`):

- **`Probe` trait** (`Send`):
  - Connection & info: `info() -> ProbeInfo`, `connect(&ConnectCfg) -> Result<TargetInfo>`, `disconnect()`
  - Run control: `halt()`, `resume()`, `step_instr()`, `reset(ResetKind::{Normal, Core, Pin}, halt_after)`, `is_halted()`
  - Registers & memory: `read_core_regs(&[Reg], &mut [u32])`, `write_core_reg(Reg, u32)`, `read_mem(addr, buf, AccessWidth)`, `write_mem(addr, data, AccessWidth)`
  - Breakpoints: optional `breakpoint_hook()`, otherwise FPB; watchpoints use DWT.
  - Flash: optional `flash_backend()`.
  - Optional capabilities: `hss() -> Option<&mut dyn HssApi>`, `rtt() -> Option<&mut dyn RttApi>`, `swo() -> Option<&mut dyn SwoApi>`
  - Extensions & stats: `exec(cmd)`, `set_speed(khz)`, `call_stats() -> CallStats`
- **`ProbeExt`**: provides `read_u32`, `write_u32`, and `modify_u32` helpers.
- **`targets`**: `TargetRegistry` supplies devices, package aliases and memory maps. Optional `devices/*.yaml` overlays provide `postConnect`, low-power and `freezeOnHalt` policies. An absent overlay is fine; a malformed matching overlay is an error.

#### 5.1.1 Catalog, selection and session ownership (0.10.1)

```sh
haltd devices --source probe-rs --filter STM32H743IIT6 --json
haltd probe list --json
haltd info --probe probe-rs --serial <selector> --device STM32H743II --json
```

1. **Search metadata.** `devices.list` and `haltd devices` share one search. The default `all` merges sources by name; `jlink` queries only the DLL; `probe-rs` never loads it. `sources` is provenance, not proof of debug or flash support. `matchKind` distinguishes canonical, package, family and fuzzy hits. The example returns `matchedPackage=STM32H743IITx`. VS Code tries the daemon, then the CLI. The bundled snapshot cannot infer package aliases.
2. **Select the probe and target.** `probe.list` / `haltd probe list` enumerate without attaching; unknown occupancy is `null`. Selection lives in `server::probe_factory`; ambiguity requires an explicit choice. Before forwarding, the CLI checks an explicit device, backend and serial or selector against the daemon binding. Generic attach requires an exact device or unique package, never a guessed target. J-Link forwards the original device name to the DLL.
3. **Use runtime capabilities.** `session.status` and `info --json` expose the bound probe and `capabilities`. Generic probes use HostPoll and FPB, without FlashBP, HSS, native RTT or an RTT reader. A custom RTT implementation remains undecided. For XR-DAP (0.10.2), haltd owns the probe and other tools talk to haltd, without USB/IP or an external proxy process.
4. **Observe breakpoint changes.** probe-rs may clear hardware breakpoints on attach and release (`clearsHwBreakpoints`). External debuggers must reapply theirs. During a session DAP checks placed generic FPB slots roughly every 500 ms. A cleared or replaced slot produces a `breakpoint` event with reason `changed`; if all locations are gone, `verified=false`. A failed read does not invalidate placements. Only a new client request rebinds the breakpoint. External resume and halt still produce `continued` and `stopped`. This is not two-way breakpoint list synchronization with another debugger.
5. **Acceptance.** DAPLink (CMSIS-DAP v2) and ST-Link launch, full FPB, stepping, Live Watch, HostPoll, ELF download and recovery still need hardware testing. Binary distributions include NOTICE with the unmodified serialport version, MPL-2.0 terms and source URL.

#### 5.1.2 XR-DAP: first attach path (0.10.2)

The daemon links [XRDAP-Host v0.7.1](https://github.com/Jiu-xiao/XRDAP-Host/tree/v0.7.1) in process. A DAP controller creates the session. Other tools use haltd's semantic RPCs or subscribe to its streams. Neither standalone CLI commands nor generic CMSIS-DAP fallback may open an XR-DAP. A conservative file lease covers **one XR-DAP per shared temporary directory**, from before open through handle drop. It does not arbitrate between different hosts.

- **USB and radio:** use `usb:<full serial>` from passive USB enumeration. A paired 1:1 radio bridge is still USB on the host. Read the current role and peer UID when available; check the UID before session reuse. Do not pair, scan or switch slots automatically. Host exposes up to eight stored peers with **one active slot**, not eight simultaneous debug sessions. **`RMLINK-S3` (1-to-8 / multi-slot management) is not yet supported.**
- **Other transports & Wi-Fi (preview):** explicitly select `serial:<port>`, `tcp:<host[:port]>` (default 3241), or `mdns:<full serial>`. `haltd probe list --lan [--timeout-ms]` / `probe.list` provide opt-in mDNS browsing; default enumeration never hits the LAN. Use trusted networks only; do not probe arbitrary serial ports. `haltd probe xrdap wifi status --selector usb:<SN>|serial:<port>` provides read-only local status without attaching. **Wi-Fi provisioning writes (`set` / `clear` / captive auth) are not yet supported.**
- **Sampling:** `SamplerState` decodes hardware frames. The timeline uses its aligned clock, skips missing items and drains the tail before releasing the stream. The 10 µs minimum request is not a sustained rate guarantee. USB transport pipelines up to 4 in-flight `SUB_READ` requests (fenced by debug/control commands without dropping buffered replies); on a paired 1:1 radio bridge, `0xFF`, RTT ≥ 25 ms, or concurrent skips and drops collapse the window to depth 1 for a 500 ms cooldown. TCP defaults to depth `1`; `HALTD_XRDAP_TCP_DEPTH=1..=4` enables the experimental TCP FIFO pipeline with control-frame fencing. Static Live Watch scalars and HostPoll use vendor batched reads. A single address fault does not invalidate adjacent items.
- **Flashing:** enabled for USB transport (wired `Local` and paired 1:1 radio bridges) and identity-pinned TCP transport (exact serial for `mdns:`, explicit `expectedSerial` for direct `tcp:`) on concrete SWD targets in the registry that have built-in flash algorithms and a mapped 12-byte STM32 UID base (currently `STM32F1` / `F2` / `F4` / `F7` / `G4` / `L4` / `H7`, including exact package aliases). After stopping sampling, the actor lends the same handle to a temporary probe-rs ARM session; `TransferBlock` chunks by the negotiated packet size (up to 250 words on a 1024 B link). FlashLoader preserves unwritten data and verifies the ELF against the registry's memory map. Recheck the peer (when paired), CPUID and chip UID before returning control; do not resume, auto-reconnect, or replay writes after a programming failure. `serial:` and unmapped targets use attach (or `flash: "never"`). Pin reset, FlashBP and native RTT are not available.
- **Recovery:** seal the interrupted recording before rebinding. Retry with bounded backoff (USB `100 / 300 / 900 ms`; TCP `200 / 500 / 1500 ms` under a shared cancellable deadline, re-resolving `mdns:` by serial without cross-link fallback) only for sessions with the same serial, radio peer (when paired), and a verified target UID. Stop on Busy, identity mismatch or an uncertain flash result. A new capture gets fresh series and clock state, without replaying writes.
- **Hardware checks:** verified wired and 1:1 wireless debug, flashing and high-rate sampling on XR-DAP-S3 firmware 0.7.0 with `STM32F103C8` and `STM32H743VG` (strong 1:1 radio performance; see [xrdap-notes.en.md](xrdap-notes.en.md)). `tcp:` / `mdns:` have loopback/fault-injection tests and a short-window check, but are currently slow and heavily affected by network jitter (preview only). Hardware unplug recovery and `serial:` remain unverified on hardware.

### 5.2 `probe-jlink`: J-Link DLL Wrapper

#### 5.2.1 Loading

Dynamically loads SEGGER's shared library via `libloading` at runtime (no proprietary link-time SDK needed):
- Lookup priority: explicit `--dll` / `HALTD_DLL` / `.haltd/local.yaml` `target.dll` (or `launch.json` override) → OS defaults:
  - Linux: `/opt/SEGGER/JLink/libjlinkarm.so` → system `libjlinkarm.so`
  - Windows: registry `HKCU` / `HKLM\Software\SEGGER\J-Link\InstallPath\JLink_x64.dll` → system `JLink_x64.dll`
- Symbols resolve individually to `Option<fn(...)>`; missing optional symbols surface in `ProbeInfo::missing_symbols` with graceful fallback.
- On Windows, file paths passed to `JLINK_DownloadFile` are encoded to the active ANSI codepage (`CP_ACP`)—rejecting unrepresentable characters explicitly to avoid silent `-268` DLL failures on UTF-8 paths.

#### 5.2.2 J-Link APIs Used

- **Connect & device enumeration**: `JLINKARM_OpenEx`, `JLINKARM_Close`, `JLINKARM_ExecCommand`, `JLINKARM_TIF_Select`, `JLINKARM_SetSpeed`, `JLINKARM_Connect`, `JLINKARM_IsConnected`, `JLINKARM_GetSN`, `JLINKARM_GetFirmwareString`, `JLINKARM_GetHardwareVersion`, `JLINKARM_GetDLLVersion`, `JLINKARM_GetEmuCaps`, `JLINKARM_GetEmuCapsEx`, `JLINKARM_DEVICE_GetInfo`, `JLINKARM_Core2CoreName`.
- **Execution & memory**: `JLINKARM_Halt`, `JLINKARM_IsHalted`, `JLINKARM_Go`, `JLINKARM_Step`, `JLINKARM_Reset`, `JLINKARM_SetResetType`, `JLINKARM_ReadReg`, `JLINKARM_ReadRegs`, `JLINKARM_WriteReg`, `JLINKARM_ReadMemEx`, `JLINKARM_WriteMemEx`.
- **Breakpoints & flash**: `JLINKARM_SetBPEx`, `JLINKARM_ClrBPEx`, `JLINKARM_GetNumBPUnits`, `JLINK_SetFlashProgProgressCallback`, `JLINK_DownloadFile` (with `SetSkipProgOnCRCMatch = 1`).
  - *Note*: Because `JLINKARM_SetWP` silently clears `DEMCR` fault vector-catch bits across `go`/reset, `probe-jlink` programs CoreSight DWT comparators (`DWT_COMP` / `DWT_MASK` / `DWT_FUNCTION`) via raw memory writes instead.
- **HSS & RTT**: `JLINK_HSS_GetCaps`, `JLINK_HSS_Start`, `JLINK_HSS_Read`, `JLINK_HSS_Stop`, `JLINK_RTTERMINAL_Control` (`START`, `STOP`, `SETADDR`, `GETNUMBUF`, `GETDESC`, `GETSTAT`), `JLINK_RTTERMINAL_Read`, `JLINK_RTTERMINAL_Write`.

#### 5.2.3 Threading & Scheduling

`ProbeActor` is the sole thread touching `Probe`. Callers interact through `ProbeHandle::call_blocking` and `add_periodic` across 5 priority levels:

| Priority | Purpose |
|---|---|
| `P0` | Run control (halt/go/step/reset), breakpoint updates, debugger commands |
| `P1` | HSS buffer polling (10 ms) & stop-state polling |
| `P2` | RTT channel polling (5 ms) |
| `P3` | Live Watch & polled Timeline signals |
| `P4` | Background tasks (e.g., SVD refreshes) |

Policy: each pass drains `P0` completely before granting `P1`–`P4` a `TIME_SLICE = 2 ms` budget, preempting immediately on new `P0` work. During stepping/control, `suspend_background()` temporarily pauses `P2`–`P4` so background transfers do not contend for USB bandwidth. Latency histograms are tracked per call and exposed in `session.stats`.

#### 5.2.4 Post-Connect Initialization

`probe_api::apply_post_connect` configures on attach/launch:

| Action | Register | Purpose |
|---|---|---|
| Enable trace/debug | `DEMCR` (`0xE000_EDFC`) bit 24 `TRCENA` | Enables DWT and watchpoint comparators |
| Enable cycle counter | `DWT_CTRL` (`0xE000_1000`) bit 0 `CYCCNTENA` | Powers `CYCCNT` timing & RTT timestamps |
| Vector catch | `DEMCR` `VC_HARDERR` / `VC_BUSERR` / `VC_MMERR` / `VC_STATERR` / `VC_CHKERR` / `VC_NOCPERR` / `VC_INTERR` | Halts on fault entry (restored cleanly on detach) |
| Device profile writes | `postConnect` & `freeze` from `devices/<family>.yaml` | Keeps SWD alive in `WFI`/`Stop` (`DBGMCU_CR`) and freezes configured `freezeOnHalt` timers/watchdogs |

### 5.3 `symbols`: ELF & DWARF Engine

Built with `object`, `gimli` (DWARF 4/5), `memmap2`, `rayon`, `bincode`, and `blake3`.

#### 5.3.1 Loading Pipeline

1. Read-only `memmap2` map of the ELF + `blake3` content hash.
2. Check `$HALTD_CACHE_DIR/index/<hash>.idx` (Linux `$XDG_CACHE_HOME/haltd` or `~/.cache/haltd`, Windows `<Documents>\haltd`); load via `bincode` on version/magic match.
3. On miss, scan all DWARF CUs in parallel with `rayon` to build compact name/range indexes (globals, function PC ranges, normalized file-to-CU map, type-name-to-DIE offsets), then write atomically via temp file + rename.
4. Line programs, full type trees, lexical scopes, and location lists parse lazily per CU on first query.

#### 5.3.2 Capabilities

| Area | Details |
|---|---|
| Address ↔ line mapping | Honors `is_stmt` rows; normalizes paths to `/` (lowercase Windows drive letters) with exact and component-suffix matching |
| Type system | Primitives, pointers, references, multi-dim arrays, structs/classes/unions, enums, bitfields, `typedef`, cv-qualifiers, C++ templates |
| Location evaluation | `DW_OP_addr`, `fbreg`, `breg*`, `reg*`, `piece`, `stack_value`, `implicit_value`, `entry_value`, `call_frame_cfa`, DWARF 5 `loclists`; register vars map into synthetic `0xFFF0_0000+` `FrameMemory` |
| Inlined frames | Builds outer-to-inner synthetic inline call stacks via `DW_TAG_inlined_subroutine` (`abstract_origin`, `call_file`/`call_line`, `ranges`) |
| CFI stack unwinding | `.debug_frame` via `gimli::UnwindSection` including `EXC_RETURN` exception frame penetration (§5.5.4) |
| Expression evaluator | Precedence-climbing C/C++ parser (`ns::name`, `.`, `->`, `[]`, `*`, `&`, scalar casts, arithmetic/bitwise/comparison/short-circuit logic) using signed `i128` internals |

#### 5.3.3 ELF Hot Reload

`Session::reload` rebuilds `SymbolDb` in parallel with flash programming, atomically swaps it in, refreshes FreeRTOS metadata, and rebinds source/data breakpoints, Live Watch rows, and Timeline signals by expression and `file:line`.

### 5.4 RelWithDebInfo (`-O2 -g`) Handling

| Optimization Artifact | Haltd Strategy |
|---|---|
| Optimized-out / partial-PC variables | Strictly evaluates location lists at active PC and reports `<optimized out>` instead of stale RAM/registers |
| Heavy function inlining | Exposes virtual inline frames in call stack; `F11` into an inline call increments virtual depth without moving hardware PC (§5.5.3) |
| Split PC ranges per source line | Binds breakpoints to all `is_stmt` addresses on the line, spilling past FPB limits to flash BP |
| Dead/elided source line | Slides up to 10 lines forward within the same function to the next valid `is_stmt` and reports adjusted line |
| Omitted frame pointer (`-fomit-frame-pointer`) | Relies entirely on `.debug_frame` CFI for CFA and callee-saved register recovery |
| Instruction scheduling jitter | Stops only when `is_stmt` line changes at equal or outer CFA |
| Deep C++ templates | Zero-Lua `catalog` declarative rules condense `units`, `Eigen`, `std`, and `etl` types (§5.7) |

### 5.5 `engine`: Debug Engine

#### 5.5.1 Session State Machine

`Session` tracks `RunState::{Running, Halted}`. The DAP loop polls `DHCSR.S_HALT` every `POLL_INTERVAL = 20 ms`; on halt, it reads and write-1-clears `DFSR`:

| `DFSR` Bit | Stop Reason |
|---|---|
| `VCATCH` | Fault vector catch |
| `DWTTRAP` | DWT data watchpoint hit |
| `BKPT` | Hardware / software / flash / temporary step breakpoint |
| `EXTERNAL` | External debug request |
| Other (`HALTED`) | Manual pause or single-instruction step |

While halted, expression and variable reads share a `64 B`-cached `HaltedMemory` view to cut USB round-trips.

#### 5.5.2 Breakpoint Management

- **FPB & Flash Allocation**: `BreakpointTable` allocates hardware FPB comparators first, reserving `RESERVED_FOR_STEPPING = 2` slots for stepping escapes; overflow uses flash breakpoints per `flashBreakpoints` (`auto | never | always`). Declarative `setBreakpoints` diffs keep unchanged flash slots untouched.
- **Conditions, Hit Counts & Logpoints**: Evaluated in `filter_stop` via a 1-frame `shallow_unwind` (live registers on running task) within `AUTO_RESUME_BURST = 15 ms` per poll so high-rate logpoints never starve DAP. Broken expressions halt with explicit diagnostics.
- **Data Watchpoints**: Direct DWT `COMP`/`MASK`/`FUNCTION` register programming, aligned power-of-2 sizes (1/2/4 B), optional condition, and sticky `MATCHED` caching on read.

#### 5.5.3 Optimized-Code Stepping Algorithm

1. **Inline Step Into**: Advancing into an inlined callee increments virtual inline depth without executing target instructions.
2. **Instruction Loop & Subroutines**: Single-steps instructions (with `DHCSR.C_MASKINTS` set by default) tracking `CFA` and `PC`. On subroutine entry (`CFA` deepens or call target entered, incl. tail calls), Step Over places a temporary hardware breakpoint at the return address (verifying CFA, task, and exception match); Step Into stops if line info exists or steps out otherwise.
3. **Long Loops & `DetachedRun`**: After `SINGLE_STEPS_BEFORE_ESCAPE = 64` single steps on one line, switches to temporary FPB escape breakpoints on sibling lines + return address (`SINGLE_STEPS_BEFORE_FLASH_ESCAPE = 2048` before flash fallback; hard cap `MAX_SINGLE_STEPS = 20_000`). If free-running past `DETACH_AFTER = 500 ms` (e.g., infinite loop), `run_to` returns `StopReason::StillRunning` (`DetachedRun`) so `poll()` and user `pause` stay responsive.

#### 5.5.4 Cortex-M Stack Unwinding

- Unwinds up to `MAX_FRAMES = 64` frames from `r0–r15`, `xPSR`, `MSP`, `PSP`, `CONTROL`, `FPSCR`, `s0–s31` and `.debug_frame` CFI.
- When return address falls in `0xFFFF_FF00..0xFFFF_FFFF` (`EXC_RETURN`), inspects bit 2 (`MSP`/`PSP`), bit 4 (basic 8-word vs +18-word FP frame), and stacked `xPSR` bit 9 (4-byte alignment pad) to restore the preempted context and insert an `<exception N>` separator frame.

#### 5.5.5 Fault Analysis (F15)

On vector-catch stop, reads `CFSR`, `HFSR`, `MMFAR`, `BFAR`, `AFSR`, formats human explanations (only showing `MMFAR`/`BFAR` when `MMARVALID`/`BFARVALID` are set; flagging `IMPRECISERR` as imprecise), unwinds past `<exception N>` to highlight the faulting frame while deemphasizing handlers, and emits `haltd/fault`.

#### 5.5.6 FreeRTOS Task Awareness (F17)

- Activates automatically from `pxCurrentTCB` and `pxReadyTasksLists` in ELF, reading `TCB` and `List_t` offsets dynamically from DWARF across Ready / Delayed1 / Delayed2 / PendingReady / Suspended / WaitingTermination lists.
- Restores non-running task registers from `pxTopOfStack` (`ARM_CM3` or FP `ARM_CM4F`/`CM7`) for per-task call stacks and scans `0xA5` stack paint from `pxStack` for free-stack high-water marks.

### 5.6 `sampler`: Live Watch & Timeline Sampling

#### 5.6.1 Signal Resolution & Mode Selection

Leaf numeric scalars from C/C++ expressions expand via `symbols` + `visualizer`:
- `auto`: assigns to HSS within bandwidth/block limits and demotes excess signals to polling.
- `hss` / `poll`: forces explicit mode.

#### 5.6.2 HSS Scheduling & Clock Sync

- **Block Merging & Bandwidth Budget**: Sorts addresses and merges gaps `≤ HSS_MERGE_GAP (32 B)` into `HssBlock`s constrained by `max_blocks` (10 on J-Link V9) and per-record byte budget `Σ(bytes + 8) ≤ BUDGET` (`150 B` baseline at 4 MHz SWD / 1 kHz, scaling with speed and period). Excess signals are demoted by `(priority, insertion order)`.
- **Periodic Reads & `timesync::ProbeClock`**: Polls `hss_read` every `10 ms` (`P1`). Because the probe's microsecond clock pauses while halted, drifts (~`+0.37%` on V9), and arrives over USB with `0–11 ms` jitter, `ProbeClock` applies:
  - `QUIET_READS = 10` (100 ms) empty polls trigger halt re-anchoring;
  - Sliding-window (`32 → 256` batches) minimum-offset estimator separates USB jitter and tracks probe-vs-host clock ratio;
  - Subtracts measured `HSS_DELIVERY_LATENCY_NS = 3 ms`;
  - After `SETTLING_RECORDS = 32`, gaps `≥ 1.75` periods are recorded as dropped records.

#### 5.6.3 Polled Sampling, Brokered Live Watch & Disconnect Detection

- **Polled Timeline & Admitted Reads**: Merges reads within `POLL_MERGE_GAP = 64 B` on `P3` (up to `MAX_POLL_HZ = 100 Hz`), timestamped at the monotonic read midpoint; one-shot scalar reads and condition evaluation pass through brokered `read.ram` and `read.truthy`.
- **Live Watch**: Clients issue stamped `symbols.inspect` (`live: true`) or `read.ram` calls reading plain RAM and peripheral/SCS registers (distinguishing live reads from timestamped cache), and tune via paired `symbols.write` / `param.tune` or request a bounded grant via `param.request` / paired WS `approval.grantParam` / `param.write`, with no unbrokered background watch polling thread.
- **Probe Disconnect Detection (`DisconnectTracker` & `BindListener`)**: On fatal probe errors or sustained consecutive error windows, `DisconnectTracker` records `EventKind::Disconnected (7)` into `Tsdb`, preserves captured hot-ring samples, unbinds hardware, and invokes `BindListener::disconnected` so `V2Runtime::hardware_lost` retires hardware authority, latches `RecoveryRequired`, and broadcasts `session.disconnected`.

### 5.7 `catalog`: Zero-Lua Declarative Visualizers & Chip Pack Validation

`crates/catalog` permanently replaces the legacy `mlua` runtime with pure-Rust built-in rules (`units::unit_t`, `Eigen::Matrix`/`Quaternion`, `std::{array,optional,variant,span,string_view,tuple}`, `etl::{vector,ivector,array,string}`) plus declarative `.haltd/visualizers.yaml` (YAML/JSON) field projection and summary templates bounded by `ReadAdmissionBudget`. It also validates declarative Chip Pack manifests (`blake3`-verified, strictly rejecting `.FLM` executables) and maintains the 6×5 per-backend verification matrix.

### 5.8 `rtt`: RTT Engine

- **Discovery & Reset Safety**: Enables when `_SEGGER_RTT` is in ELF or `.haltd/rtt.yaml` exists (avoids blind RAM scans so HSS isn't starved). On reset, clears stale `"SEGGER RTT"` magic in RAM and issues `SETADDR` explicitly before restarting RTT.
- **Decoupled Reading & Decoding**: Polls channels every `5 ms` on `P2` and dispatches bytes to a decoder thread. Supports `.haltd/rtt.yaml` explicit modes (`text`, `text-regex`, `struct`, `systemview`) plus zero-config `auto-struct` (`Type` / `struct:Type` / `Type@0xSync`) and `auto-text` (`key=value`, capped at 32 unique series/channel).

### 5.9 `tsdb`, `run`, `operator` & `analysis`: Hot Ring, HLREC v3 Runs & Offline Analysis

- **Hot Ring Buffer & 64-Byte Summary Pyramid** (`crates/tsdb/src/{ring,summary}.rs`): Hot ring capacity defaults to `HOT_RING_CAPACITY = 120_000` samples/channel (2 min at 1 kHz; longer history lives in sealed HLREC v3 Runs). Cache-line-aligned 64-byte `SummaryNode` blocks power pixel-column LOD queries, O(log N) window stats (`timeline.stats`), and Zone-Map pruned search (`timeline.search`).
- **Event Track**: Stores all 7 kinds (`Halted = 1`, `Resumed = 2`, `Reset = 3`, `Reload = 4`, `SamplingChanged = 5`, `Fault = 6`, `Disconnected = 7`) on the shared nanosecond axis.
- **Immutable HLREC v3 Runs & Offline Bundles v1** (`crates/run`; full spec in [hlrec-format.en.md](hlrec-format.en.md)):
  - `RunEngine`: writes `HLREC\x003\n` segments with lossless `TAG_BATCH_COMPRESSED`, `blake3` seals, and atomic `run_manifest.json`; missing manifests fall back strictly read-only to segment scanning.
  - `OfflineBundle` (`executesCode = false`) & cross-version `compat` corpus: verifiable and readable on boardless empty-cache hosts.
  - `StreamingCsvWriter` / `StreamingJsonlWriter` & `haltd_run::export`: canonical streaming CSV/JSONL export shared across CLI and daemon.
- **Read-Only Offline Operator SDK** (`crates/operator`): NDJSON pipe producing canonical `Waveform` / `Table` / `Span` / `DiagnosticCard` outputs invariant across chunk sizes (1/7/4096) with evictable sidecar caches.
- **Backend Real FFT** (`crates/analysis/src/lib.rs`): RealFFT and RustFFT for real `f32` transforms. Each worker reuses its latest plan, window and buffers. The pipeline includes uniform resampling, windows, Welch averaging, harmonic extraction, and THD.

### 5.10 `flash`: Guarded Incremental Flashing & Hot Reload

- **Guarded Reload (`Session::reload_guarded`)**: Enters `BrokerPhase::Reloading { flash_blocked: true }`, revokes active parameter grants and cached RAM, verifies probe serial and MCU UID, runs incremental sector flash and `SymbolDb` rebuild in parallel via `std::thread::scope`, verifies and resets the core, advances `generation`, and fails closed into `RecoveryRequired` if any side-effecting stage fails.

---

## 6. External Protocols

### 6.1 DAP Subset Supported

Implemented in `crates/server/src/dap/`:

- **Lifecycle**: `initialize`, `launch`, `attach`, `configurationDone`, `restart`, `terminate`, `disconnect`
- **Breakpoints**: `setBreakpoints` (conditions, hit counts, logpoints), `setFunctionBreakpoints`, `setExceptionBreakpoints` (`hardfault` / `busfault` / `memmanage` / `usagefault`), `dataBreakpointInfo`, `setDataBreakpoints`, `exceptionInfo`
- **Run Control**: `continue`, `pause`, `next`, `stepIn`, `stepOut`
- **State & Memory**: `threads` (FreeRTOS tasks), `stackTrace`, `scopes` (Locals / Registers / Globals), `variables`, `setVariable`, `evaluate`, `readMemory`, `writeMemory`
- Use `granularity: "instruction"` for machine steps. Enable a decoder before initialization for `disassemble`.

**Custom requests**:
- Debug helpers: `haltd/reload`, `haltd/faultInfo`, `haltd/rtosTasks`, `haltd/cycleCounter`, `haltd/peripherals`, `haltd/peripheralRead`, `haltd/peripheralWrite`, `haltd/reloadSvd`, `haltd/watchpoint`.
- Authenticated controller arbitration: `haltd/brokerStatus`, `haltd/runStart`, `haltd/runPin`, `haltd/runStop`, `haltd/toolCancel`, `haltd/toolFinish`. Approvals (`approval.decideControl`, `approval.grantParam`, `approval.decideTool`, `approval.decideAction`) run over paired WebSocket connections in the built-in WebUI Approvals panel (or via CLI controller RPCs).

**Custom events**: `haltd/bound`, `haltd/reloaded`, `haltd/fault`, `haltd/cycles`, `haltd/controlSynced`.

### 6.2 Data Channel (HTTP / WebSocket `127.0.0.1:47210`)

See **[ws-protocol.en.md](ws-protocol.en.md)** for full request/response schemas and examples (governed by SSOT `crates/protocol` and `webui/src/protocol.ts`):

- **HTTP Endpoints** (`crates/server/src/http.rs`): `/api/identity`, `/` and `/timeline`, `/rtt`, `/watch`, `/info`, `/ws`, stateless JSON-RPC **`POST /api/rpc`**, and `/api/export.csv`.
- **Canonical v2 JSON-RPC 2.0 Methods** (`crates/server/src/rpc/`):
  - Session, project & discovery: `session.status`, `session.stats`, `project.discover`, `project.patch`, `probe.list`, `probe.select`, `svd.resolve`, `svd.fetch`, `paths.info`, `devices.list`, `target.describe`
  - Symbols & declarative visualizers: `symbols.complete`, `symbols.resolve`, `symbols.inspect`, `symbols.list`, `symbols.sizes`, `symbols.memoryMap`, `visualizers.reload`
  - Broker arbitration, tuning & reads: `broker.status`, `control.{claim,handoff,release,request,decide}`, `param.{request,grant,write}`, `read.{published,truthy,ram}`
  - Capture plans, explicit Runs & isolated Views: `plan.{admit,apply}`, `run.{start,append,appendRtt,reanchorClock,recordFault,pin,stop,status,list,summary}`, `view.{open,snapshot,close}`
  - Timeline, stats, spectrum, presets & CSV export: `timeline.{list,rate,update,query,stats,search,subscribe,unsubscribe}`, `analysis.spectrum`, `events.query`, `timeline.presets.{list,save,delete,rename,setActive,appendSignals,removeSignal}`, `export.csv`
  - Read-only RTT observation: `rtt.{status,channels,signals,subscribe,unsubscribe,read,plot,unplot}`
  - Offline bundles, operators, controlled tools & Pack matrix: `bundle.{export,inspect}`, `analyze.{operator,diff}`, `tool.{manifest,request,decide,step,cancel,finish,processExit}`, `pack.{matrix,validate}`
- **Binary Wire Frames** (little-endian, `VERSION = 2`): `KIND_SAMPLES (1)`, `KIND_RTT (2)`, `KIND_EVENT (3)`, `KIND_QUERY (4)`, `KIND_QUERY_RAW (5)`, `KIND_QUERY_UNCHANGED (6)`, `KIND_SPECTRUM (7)`.
- **Text Push Notifications (`/ws`)**: `session.disconnected`.

---

## 7. Configuration Files

### 7.1 VS Code `launch.json` (Thin Entrypoints & Optional Overrides)

`.haltd/` is the single config SSOT across all clients (Rust engine/CLI/daemon never read `.vscode/`). `Haltd: Configure Project` generates minimal entrypoints:

```jsonc
{
  "version": "0.2.0",
  "configurations": [
    { "name": "Haltd: Build & Debug", "type": "haltd", "request": "launch", "preLaunchTask": "CMake: build" },
    { "name": "Haltd: Attach", "type": "haltd", "request": "attach" }
  ]
}
// Optional per-launch overrides: device / elf / interface / speed / flash / runToMain / stopOnEntry / svd / dll / serial / rtt
```

### 7.2 `.haltd/project.yaml` & `.haltd/local.yaml` (Official Config SSOT)

- `.haltd/project.yaml` stores team-shared project settings; `.haltd/local.yaml` overlays machine-local `serial` / `dll` / `speed` / `svd`; `.haltd/.gitignore` automatically ignores `recordings/`, `runs/`, `state.json`, and `local.yaml`.

```yaml
target:
  device: "STM32H723VG"                # Zero-arg inheritance source for CLI / DAP
  family: stm32h7                      # optional; inferred from device (stm32f1/stm32g4/stm32h7/stm32h74)
  elf: "build/firmware.elf"
  interface: SWD                       # SWD | JTAG
  speed: 4000                          # kHz or "auto"
  flash: changed                       # changed | always | never
  runToMain: true

build:
  command: "cmake --build build"

debug:
  maskInterruptsOnStep: true
  vectorCatch: true
  freezeOnHalt: [iwdg1, wwdg1]         # register/bit definitions in devices/<family>.yaml
  flashBreakpoints: auto               # auto | never | always

sampling:
  periodUs: 1000
  watchRateHz: 5

svd: path/to/device.svd
visualizers:
  - .haltd/visualizers.yaml
rtt:
  config: .haltd/rtt.yaml
  autoDecode: true
  autoTimeline: true
```

### 7.3 `.haltd/rtt.yaml`

```yaml
controlBlock: auto                     # auto reads _SEGGER_RTT from ELF, or explicit hex address
channels:
  0: { name: log, type: text, ansi: true }
  1: { name: sysview, type: systemview, file: build/trace.SVDat }
  2:
    name: telemetry
    type: struct
    sync: 0xA55A
    struct: haltd::TelemetryFrame      # C/C++ struct/class/union name in ELF
    timestamp: { field: cyccnt, clockHz: 540000000 }
    timeline:
      - jointPos[0..5]
      - { expr: loopUs, group: timing }
  3: { name: metrics, type: text-regex, pattern: 'err=(?P<err>-?\d+)' }
```

---

## 8. VS Code Extension

Under `vscode-ext/` (TypeScript + esbuild, re-exporting canonical protocol types from `webui/src/protocol.ts`):

| Component | Implementation |
|---|---|
| Debug Adapter & Project Setup (`extension.ts` / `projectSetup.ts` / `projectConfigCore.ts`) | Registers `type: "haltd"` `DebugAdapterDescriptorFactory` (`haltd dap`); `Haltd: Configure Project` writes `.haltd/project.yaml` + thin `launch.json` |
| Device Assist & SVD Cache (`deviceAssist.ts` / `svdCache.ts`) | `device` autocomplete, core/Flash/RAM + profile hover info, unknown-device diagnostics across both `.haltd/*.yaml` and `launch.json`, `Haltd: Select Device` (`devices.list` with bundled `devices-stm32.json` fallback); background CMSIS-SVD fetching/caching from `Open-CMSIS-Pack` / `cmsis-svd-data` |
| Live Watch (`liveWatch.ts` / `exprExtract.ts` / `offlineSymbols.ts`) | Panel / Pop-out multi-column tree-table (`0–20 Hz`), change freshness highlights, ELF autocomplete, dynamic expressions, breakpoint stack locals (`Locals — #k func()`), offline ELF inspection, `.haltd/state.json` persistence, `Ctrl+W` / `Ctrl+G` smart extraction |
| Timeline & RTT Panels | `BackendPanel` embeds `127.0.0.1:47210/timeline` & `/rtt` in Webview iframes with bidirectional theme sync; supports offline Timeline preset queuing (`timeline.presets.*`), explicit HLREC v3 Runs, isolated read-only Views, offline analysis / Bundle / Approvals panels, and disconnect alerts; paired RTT downlink uses `stream.send` |
| Peripherals & FreeRTOS Views | `debugViews.ts` backed by `haltd/peripherals`, `haltd/peripheralRead`, `haltd/peripheralWrite`, and `haltd/rtosTasks` |
| Status Bar & Build & Reload | Shows probe link, SWD speed, HSS rate/drops, `DWT_CYCCNT` delta, and broker/recovery status; `F6` builds & calls `haltd/reload` |

---

## 9. Other Editor Integrations

Because `haltd dap` exposes DAP directly over stdio and `haltd serve` serves `/timeline` and `/rtt` over HTTP/WS, any DAP-capable editor (e.g., `nvim-dap`) can launch `haltd dap` for full source-level debugging and open <http://127.0.0.1:47210/timeline> / `/rtt` in a browser.

---

## 10. Firmware Conventions

Haltd aims for zero firmware intrusion (FreeRTOS and symbols rely strictly on ELF DWARF), with light conventions for optional features:

1. **RTT non-blocking mode**: High-rate binary telemetry channels should use `SEGGER_RTT_MODE_NO_BLOCK_SKIP` (required for unsynchronized `struct` framing so partial structs are never truncated and control loops never stall).
2. **Zero-config RTT struct channels**: Name channels `<Type>`, `struct:<Type>`, or `<Type>@0x<SyncHex>` (e.g., `TelemetryFrame@0xA55A`) in `SEGGER_RTT_ConfigUpBuffer`, ensuring the struct type survives into DWARF (e.g., via `[[gnu::used]]`).
3. **D-Cache coherency**: If D-Cache is enabled, mark the RTT control block and buffers non-cacheable via MPU.
4. **HSS / Live Watch addressability**: AHB-AP / HSS read RAM addresses directly—variables must be global, static, or reachable through pointers from globals (pure register locals cannot be sampled continuously while running).

---

## 11. Performance Targets & Budgets

Track process CPU, peak and steady RSS, memory growth after the buffers fill, control latency, and loss at each stage. [Performance and regression checks](performance.md) defines the measurement and baseline procedure. The table describes design targets and historical sizing data. A specific build or hardware claim needs a reproducible run.

| Metric | Target / Measured | Notes |
|---|---|---|
| Cold symbol load (hundred-MB ELF) | ≤ 3 s (~180 ms typical on 24 threads) | Parallel name indexing + lazy parsing (§5.3.1) |
| Cached symbol load | ≤ 300 ms (~20 ms typical) | `blake3` index cache |
| Breakpoint stop responsiveness | ≤ 100 ms | `20 ms` stop polling + cached reads & unwind |
| 4 MHz SWD per-frame HSS budget | `bytes + 8 × blocks ≤ 150 B` (1 kHz) | Curve-fitted with `jlbench`; scales with SWD speed & rate |
| Continuous HSS throughput | Target 1 kHz; count losses by stage | Overflow signals demote cleanly to `≤ 100 Hz` polling |
| Live Watch | 0–20 Hz per entry (default 5 Hz) | Reads visible expanded nodes only |
| Incremental Build & Reload | ≤ 5 s (excl. compile) | CRC-skipped flash sectors + parallel symbol reload |
| Timeline replay, search & FFT | 60 fps zoom/pan over multi-GB recordings (bounded RAM); 8192-pt FFT < 0.1 ms | 64B `.hlidx` summary pyramid + `ReplayStore` LRU + custom dual-canvas engine + `crates/analysis` |

Use built-in `bins/jlbench` to benchmark target hardware directly (supports safe read-only and `--allow-halt` / `--allow-flash` modes; see [Measured J-Link Behaviors & Caveats](jlink-notes.en.md)).

---

## 12. Repository Layout

```
.
├─ Cargo.toml                     # Rust workspace (Apache-2.0)
├─ bins/
│  ├─ haltd/                      # CLI/daemon/DAP binary (`info | flash | read | write | halt | go | reset | break-at | wait-for | assert | capture | export | analyze | plugin | tool | compat | rtt | rpc | probe | project | svd | skill | tasks | serve | dap | symbols | devices`)
│  └─ jlbench/                    # J-Link and target MCU benchmark tool
├─ crates/
│  ├─ contracts/                  # Strongly typed session stamps, clocks & cross-crate invariants
│  ├─ protocol/                   # Canonical wire v2 constants, 8B-aligned binary codecs (`frames.rs`) & JSON-RPC DTO SSOT
│  ├─ session/                    # Single-authority `ControlBroker`, bounded tuning, controlled tools & audit
│  ├─ run/                        # Immutable HLREC v3 Runs (arch-neutral `FaultCard`/`TargetCycleCounter`), Offline Bundles v1, compat corpus, frozen surface & CSV export
│  ├─ operator/                   # Unified `haltd-plugin.yaml` (`source`/`operator`/`tool`/`pack`), offline + streaming read-only operator host (`stream_host.rs`) & evictable cache
│  ├─ catalog/                    # Zero-Lua declarative C++ visualizers, read budgets, arch-neutral 64-bit Chip Pack validator (.FLM-fenced) & 6×5 matrix
│  ├─ probe-api/                  # Probe, ProbeActor, capability traits
│  ├─ targets/                    # TargetRegistry + TargetOverlay (`HALTD_PACKS_DIR` / `.haltd/{devices,packs}` external hot-loading + longest-prefix match)
│  ├─ probe-jlink/                # J-Link DLL, FlashBP/HSS/RTT
│  ├─ probe-probers/              # probe-rs: CMSIS-DAP v2 / ST-Link
│  ├─ probe-xrdap/                # XRDAP-Host: USB / serial / TCP
│  ├─ probe-mock/                 # Mock memory probe, disconnect injection, recording/replay harness
│  ├─ symbols/                    # ELF mmap, blake3 cache, lazy DWARF 5, CFI unwind, expr
│  ├─ engine/                     # Session FSM, BP/DWT, -O2 step, fault decode, FreeRTOS, `.haltd/` SSOT edits & probe validation
│  ├─ sampler/                    # HSS/ProbeTimed block planner, polling merge, ProbeClock, DisconnectTracker
│  ├─ rtt/                        # RTT discovery, bounded backpressure queue (`DECODE_QUEUE_CAPACITY`) & decoders (auto-struct/auto-text/text/regex/struct/sysview)
│  ├─ tsdb/                       # 2-min hot ring buffers, 64B summary pyramid, streaming CSV/JSONL export
│  ├─ analysis/                   # RealFFT, windows, Welch averaging, harmonics & THD
│  ├─ svd/                        # CMSIS-SVD parser, auto-fetch cache & side-effect protection
│  └─ server/                     # V2Runtime, DAP server, stdio↔TCP bridge, ControlBus, ExternalSourceRegistry, PluginSupervisor/LiveOperator, HTTP/WS (incl. `/plugins/<id>/ui/*` CSP sandbox) & canonical v2 JSON-RPC
├─ devices/                       # Built-in MCU overlays (stm32f1 / stm32g4 / stm32h7 / stm32h74.yaml with `arch` + `matchPrefixes`)
├─ sdk/python/                    # Stdlib Python Operator SDK (zero-copy `memoryview` frame codecs `wire.py` + CAN/sync_u16 examples)
├─ skills/haltd/                  # Embedded zero-MCP AI debugging & plugin-development skill + stdlib Python scripts
├─ webui/                         # Vite + Preact + dual-canvas engine + main-Timeline 4-view derived overlays (`derivedView.ts`/`derivedDrawer.ts`) + canonical TS protocol SSOT
├─ vscode-ext/                    # Thin VS Code host shell (DAP, editor UX, Peripherals/FreeRTOS views; Webviews reuse webui/src/views)
├─ scripts/                       # Release packagers & quality gates (build-release.sh, release-windows.ps1, check-repo-consistency.py, check-size-ratchet.py, check-coverage-floors.py)
├─ assets/                        # icon.svg, logo.svg
└─ docs/                          # DESIGN(.en).md, plugins(.en).md, usage(.en).md, hlrec-format(.en).md, ws-protocol(.en).md, webui(.en).md, info-panel(.en).md, etc.
```

---

## 13. Testing Strategy

See the [verification record](verification.md) for probe, MCU, and platform coverage and [performance checks](performance.md) for benchmark and HIL entry points.

| Layer | Scope & Method |
|---|---|
| Rust unit & integration tests | `cargo test --workspace`: `probe-mock` + disconnect injection + `RecordingProbe`/`ReplayProbe` covering `ControlBroker`, engine, HSS planner, clock sync, TSDB, HLREC v3 / Bundle v1 compat matrix, read-only operators, zero-Lua `catalog`, `protocol` drift validation, SVD, RTT, and DAP/RPC/WS |
| Real ARM GCC DWARF fixtures | `crates/symbols/tests/fixture.rs`, `crates/catalog/tests/p1_02_pure_visualizers_and_packs.rs`, `crates/engine/tests/freertos.rs`, `crates/rtt/tests/auto_elf.rs`: compiled via `arm-none-eabi-gcc`/`g++ -O2 -g` in `build.rs` (auto-skipped if toolchain absent) |
| Large real-ELF tests (opt-in) | `#[ignore]` tests in `symbols` enabled via `HALTD_TEST_ELF` / `HALTD_TEST_NAMES` / `HALTD_TEST_EXPR` |
| Frontend typecheck & tests | `webui/`: `tsc --noEmit && vite build` + `vitest run`; `vscode-ext/`: `tsc --noEmit`, `esbuild`, and `node --test dist-test/__tests__/*.test.js` |
| Plugin host & Python SDK tests | `crates/server/tests/ext_b_live_sources.rs`, `ext_c_plugins_and_live_ops.rs`, `python3 -m unittest discover -s sdk/python/tests`, and `haltd plugin init / list / test` E2E |

---

## 14. Appendix

### 14.1 Cortex-M Debug Registers Quick Reference

| Register | Address | Purpose |
|---|---|---|
| `DHCSR` | `0xE000_EDF0` | `C_DEBUGEN`, `C_HALT`, `C_MASKINTS`, `S_HALT` |
| `DEMCR` | `0xE000_EDFC` | `TRCENA` (bit 24), fault vector catch `VC_*` |
| `DFSR` | `0xE000_ED30` | Halt cause (`BKPT` / `DWTTRAP` / `VCATCH` / `EXTERNAL` / `HALTED`), W1C |
| `CFSR` / `HFSR` | `0xE000_ED28` / `2C` | Configurable / HardFault status registers |
| `MMFAR` / `BFAR` / `AFSR` | `0xE000_ED34` / `38` / `3C` | Fault address & auxiliary status |
| `DWT_CTRL` / `DWT_CYCCNT` | `0xE000_1000` / `04` | DWT control & 32-bit cycle counter |
| `DWT_COMPn` / `MASKn` / `FUNCTIONn` | `0xE000_1020 + 16n` | DWT hardware watchpoint comparators |

### 14.2 HLREC v3 & Offline Bundle v1 Summary

See **[hlrec-format.en.md](hlrec-format.en.md)** for the full specification and offline CLI tools. Summary (`crates/run/src/{format,bundle,compat}.rs`):

- **20-byte header**: 8-byte magic `HLREC\x003\n` + `version (u32 = 3)` + `required_features (u32)` + `optional_features (u32)`; unknown required features or higher format versions fail fast cleanly.
- **Frame envelope**: `[tag: u8][flags: u8][payload_len: u32 LE][payload]`, covering `TAG_RUN_HEADER (1)`, `TAG_SOURCE_DESC (2)`, `TAG_BATCH (3)`, `TAG_BOUNDARY (4)`, `TAG_SEAL (5)`, `TAG_RAW_RTT (7)`, `TAG_CLOCK_SEGMENT (8)`, `TAG_FAULT_CARD (9)`, `TAG_RESOLVED_PLAN (10)`, `TAG_RTT_DESC (11)`, and lossless `TAG_BATCH_COMPRESSED (12)`.
- **Immutable sealing & Offline Bundle v1**: atomic `run_manifest.json` with `blake3` checksums; missing manifests fall back strictly read-only to segment scanning; Bundles set `executesCode = false`.

### 14.3 Glossary

| Term | Meaning |
|---|---|
| **HSS** | High Speed Sampling — J-Link firmware polls configured RAM blocks periodically and batches records to host |
| **RTT** | Real Time Transfer — lock-free ring buffers in target RAM |
| **FPB** | Flash Patch and Breakpoint — Cortex-M hardware instruction comparator unit |
| **DWT** | Data Watchpoint and Trace — hardware data comparators and `CYCCNT` cycle counter |
| **LOD** | Level of Detail — downsampled min/max pyramid queried per screen pixel column |
| **CFA** | Canonical Frame Address — DWARF CFI base address per stack frame |
