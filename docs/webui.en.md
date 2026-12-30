# Haltd WebUI Guide (Unified SPA Workbench: Timeline, RTT, Live Watch & Info)

> [中文](webui.md) | **English**

When the Haltd v2 daemon is running, it serves a **unified single-page application (SPA) workbench** on its local HTTP port (default `http://127.0.0.1:47210`), built on **Preact + Signals + shared design tokens + a custom 60fps Canvas2D engine**. All four surfaces share one bundle and a **single WebSocket connection**, usable inside VS Code or in any browser:

- **Timeline Oscilloscope & FFT**: `http://127.0.0.1:47210/timeline` (or `/?surface=timeline`)
- **RTT & External Byte-Stream Console**: `http://127.0.0.1:47210/rtt` (or `/?surface=console`)
- **Live Watch**: `http://127.0.0.1:47210/watch` (or `/?surface=watch`)
- **Project Info & Memory Map**: `http://127.0.0.1:47210/info` (or `/?surface=info`)

The workbench shares a single-row 38px toolbar, **`Ctrl+K` / `⌘K` Command Palette**, **`◫` split pane** (Timeline + Console or Live Watch side-by-side), language switcher (**EN / 中文**, auto-synced via `?lang=` inside VS Code), and dark/light/high-contrast theme syncing with VS Code. VS Code's **Live Watch** and **Haltd Info** sidebars host the same daemon-served views via **Host Bridge v1** (`?chrome=minimal`), eliminating duplicate webview bundles.

---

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
  - **Cursors / RTT / Plugin Tabs**: inspect `S / A / B` readouts, drag decoded RTT signals onto tracks, or open custom tabs contributed via sandboxed `<iframe sandbox="allow-scripts">` or trusted Option B ES-module UI extensions (see [plugins.en.md](plugins.en.md)).
- **Overflow Menu (`…`) & Actionable Empty State**: access workspace presets (`.haltd/timeline-presets.json`), Offline Analysis (listing discovered operators & Run byte channels), Bundle / Compat, Controlled Tool, Plugins Manager, CSV/PNG export, and preferences; the empty state surfaces recent Runs for one-click replay and workspace presets.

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
- **Read-Only Browser Boundary**: WebUI Console stays strictly read-only; send native RTT downlink input from the active VS Code RTT terminal (`haltd/rttWrite`).

---

## 3. Live Watch (`/watch`) & Project Info (`/info`)

Browser routes and VS Code sidebars run the exact same Preact views and shared UI kit:

- **`/watch`**: non-halting variable read/write tree with per-node polling cadence, display formats (Dec/Hex/Bin/Char), address copy, offline ELF layout expansion, and one-click send to Timeline.
- **`/info`**: offline-capable `.haltd/project.yaml` / `.haltd/local.yaml` workbench, 6×5 backend verification matrix, `DBGMCU` freeze-on-halt picker, rectangular `PT_LOAD` region occupancy bars, and drill-down DWARF Memory Map treemap (see [info-panel.en.md](info-panel.en.md)).
