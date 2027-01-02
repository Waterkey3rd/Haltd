# Haltd WebUI Guide (Unified SPA Workbench: Timeline, RTT, Live Watch & Info)

> [中文](webui.md) | **English**

When the Haltd v2 daemon is running, it serves a **unified single-page application (SPA) workbench** on its local HTTP port (default `http://127.0.0.1:47210`), built on **Preact + Signals + shared design tokens + a custom 60fps Canvas2D engine**. All four surfaces share one bundle and a **single WebSocket connection**, usable inside VS Code or in any browser:

- **Timeline Oscilloscope & FFT**: `http://127.0.0.1:47210/timeline` (or `/?surface=timeline`)
- **RTT & External Byte-Stream Console**: `http://127.0.0.1:47210/rtt` (or `/?surface=console`)
- **Live Watch**: `http://127.0.0.1:47210/watch` (or `/?surface=watch`)
- **Project Info & Memory Map**: `http://127.0.0.1:47210/info` (or `/?surface=info`)

The workbench shares a single-row 38px toolbar, **`Ctrl+K` / `⌘K` Command Palette**, **`◫` split pane** (Timeline + Console or Live Watch side-by-side), language switcher (**EN / 中文**, auto-synced via `?lang=` inside VS Code), and dark/light/high-contrast theme syncing with VS Code. VS Code's **Live Watch** and **Haltd Info** sidebars host the same daemon-served views via **Host Bridge v1** (`?chrome=minimal`), eliminating duplicate webview bundles.

---

## Winc and other standard DAP editors

The [Winc 0.4.0 plugin](../winc-ext/) sets `workspaceFolder` and enables `workbenchActions`. Load it from the repository so the shared parser is available. With Node.js 24 on Winc’s PATH, select an expression or place the cursor on a symbol in a local C/C++ file. Press **Ctrl+Alt+G** for Timeline or **Ctrl+Alt+W** for Live Watch. Both commands reuse the current browser pairing.

Run `haltd dap` as the adapter or connect to the running daemon on `127.0.0.1:47211`. With an existing `.haltd/project.yaml`, try standard `attach` first to avoid flashing. Pass these request arguments using the editor’s configuration format.

```json
{
  "workspaceFolder": "/absolute/path/to/project",
  "webControl": true
}
```

For automatic opening, add `"openWebUI": true` alongside `"webControl": true` on launch or attach. The Winc example enables both. Haltd invokes the default browser once on the daemon host. Leave this off for remote sessions or on shared hosts where launcher arguments might be visible. Embedded hosts supplying their own pairing key never trigger a browser.

1. After `configurationDone`, if the browser did not open automatically, open the private Haltd WebUI link in the debug console. It expires after 120 seconds and works once. Keep it out of logs, repositories and tickets.
2. Look for “Web control enabled” in the footer. Switch surfaces in the same tab. The target menu offers halt, resume and reset. Live Watch submits edits without stopping the CPU. Reset still asks for confirmation.
3. Open **SVD** below Timeline, filter and select a peripheral, then expand registers for fields and enum values. Refresh on demand. Write-only registers are skipped. Reads that could clear flags or consume FIFO data require explicit confirmation. The native VS Code view retains register writes.

Ordinary browser URLs carry no authority. Reattach for a fresh link after a page refresh or disconnect. Use the newly printed link after firmware reload. VS Code pairs automatically in trusted workspaces unless `"webControl": false` is set. If the link is missing, check argument forwarding and DAP `output` visibility. See the [host protocol](ws-protocol.en.md).

## 1. Timeline Oscilloscope (`/timeline`)

### Single-Row Toolbar, Command Palette & Core Workflows
- **Data Source & Target pill (top-left)**: switch between live streams and historical **HLREC v3 Run** replay; popover houses Resume/Halt/Reset controls (Reset confirms before executing) and probe-adaptive sample rate selection.
- **Omnibox & `Ctrl+K` Command Palette**: press `/` to add C/C++ global expressions with ELF autocomplete, or press `Ctrl+K` / `⌘K` to search symbols, open historical Runs directly on the main canvas, switch surfaces, or invoke plugin-registered commands.
- **Timebase & Split Pane**: `100 µs` to `30 s` per division, `Space` to toggle live following, `Ctrl+0` to fit history, and **`◫`** to cycle Single / **Timeline + Console** / **Timeline + Live Watch**.
- **Floating Measurement Capsule (`SelectionCapsule`)**: box-selecting or placing `A` / `B` cursors reveals a compact floating capsule showing exact backend `timeline.stats` (`Δt`, `1/Δt`, `Min`/`Max`/`RMS`/`P-P`) with one-click **Zoom**, **FFT**, **Pin**, **CSV**, and plugin-contributed range actions.
- **Main-Canvas HLREC v3 Replay**: sealed immutable Runs under `.haltd/runs/` mount straight onto the main Timeline via `view.open` and `viewId`-scoped binary LOD/Raw/Stats/FFT queries—completely isolated from live sampling and hardware.
- **Expandable Bottom Inspector Dock**:
  - **FFT (zero-iframe native Preact pane)**: shares A..B cursors and visible range with the main tracks, running backend `analysis.spectrum` (Hann / Flat-Top / Blackman-Harris / Rect windows, linear/log frequency axis, dB/linear amplitude, Peak Hold, harmonic snap markers, and THD readout); toggleable via `haltd.builtin.fft` in Plugins Manager and extensible via custom plugins.
  - **Derived (4-view bidirectional sync)**: live and offline operator outputs render natively—`Waveform` on main tracks, `Span` as severity-colored highlight bands, and `Table` + strictly read-only `DiagnosticCard` in the `Derived` dock synced with the global sample cursor (honest `LIVE` vs `LIVE · TENTATIVE` badges with late/skipped counts).
  - **Approvals (Approval & Message Queue)**: review pending control, parameter, tool, and action tickets (`flash`, `break_at`, `read.fault`, `read.tasks`, `read.stackDump`) over a paired WebSocket alongside bounded message history (also reachable from the `…` overflow menu).
  - **Cursors / RTT / Plugin Tabs**: inspect `S / A / B` readouts, drag decoded RTT signals onto tracks, or open custom tabs contributed via sandboxed `<iframe sandbox="allow-scripts">` or trusted Option B ES-module UI extensions (releases bundle `image-export` and `thumb`, see [plugins.en.md](plugins.en.md)).
- **Overflow Menu (`…`) & Actionable Empty State**: access workspace presets (`.haltd/timeline-presets.json`), Offline Analysis (listing discovered operators & Run byte channels), Bundle / Compat, Approvals, Plugins Manager, CSV/PNG/Image export, and preferences; the empty state surfaces recent Runs for one-click replay and workspace presets.

### Common Mouse & Keyboard Shortcuts
| Action | Effect |
|---|---|
| `Ctrl + K` / `⌘K` | Open Command Palette (signals / historical Runs / commands / plugins) |
| `Wheel` | Scroll horizontally in time |
| `Ctrl + Wheel` / `+` `-` | Zoom timebase (Time/Div) |
| `Shift + Wheel` | Zoom track Y-axis |
| `Drag` | Pan X / Y |
| `Ctrl + Drag` | Box-select zoom & reveal floating measurement capsule |
| `Click` / `A` / `B` | Place Sample cursor `S` and measurement cursors `A` / `B` |
| `Space` | Pause / resume live following |
| `/` | Focus expression input |
| `?` | Open full shortcuts modal |

---

## 2. RTT & External Byte-Stream Console (`/rtt`)

Built with the same design tokens and layout language as Timeline (left channel/stream/signal rail + virtualized log viewport):

- **Unified RTT + External UART/CAN Streams**: lists both hardware RTT channels (`0..15`) and external byte channels (`16+`, e.g. `uart-serial`) with per-channel hot-swap parser mounting (`printf`, `defmt`, custom binary protocols).
- **Per-Channel 50k-Line Ring Cache**: switching channels preserves buffered history; reconnect replays are deduplicated automatically. Clearly distinguishes a disconnected daemon from a connected target missing `_SEGGER_RTT` / `.haltd/rtt.yaml`.
- **Virtualized Viewport, ANSI Colors & Exact Level Filters**: fixed-row virtual scrolling via `requestAnimationFrame`; exact-level segmented filter (`All`, `Err`, `Warn`, `Info`, `Dbg`), substring/regex (`.*`) search with prev/next match navigation, host timestamps toggle, copy visible lines, and `.log` export.
- **Native RTT input**. In a paired workbench, select a down channel and line ending below the log, then press Enter. The down channel is independent of the selected up channel or external stream. The receipt shows actual UTF-8 bytes written. Partial writes are never retried. Requires native RTT support.

---

## 3. Live Watch (`/watch`) & Project Info (`/info`)

Browser routes and VS Code sidebars run the exact same Preact views and shared UI kit:

- **`/watch`**: non-halting variable tree with paired edits of aligned, fixed-address RAM floats and float fields with per-node polling cadence, display formats (Dec/Hex/Bin/Char), address copy, offline ELF layout expansion, and one-click send to Timeline.
- **`/info`**: offline-capable `.haltd/project.yaml` / `.haltd/local.yaml` workbench, 6×5 backend verification matrix, `DBGMCU` freeze-on-halt picker, rectangular `PT_LOAD` region occupancy bars, and drill-down DWARF Memory Map treemap (see [info-panel.en.md](info-panel.en.md)).
