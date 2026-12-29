# Haltd WebUI Guide (Timeline, RTT, Live Watch & Info)

> [中文](webui.md) | **English**

When the Haltd v2 daemon is running, it serves four embedded web views on its local HTTP port (default `http://127.0.0.1:47210`), built on shared semantic theme tokens, Preact, and a unified dual-canvas plotting engine—usable inside VS Code or in any browser:

- **Timeline Oscilloscope & FFT Spectrum**: `http://127.0.0.1:47210/timeline`
- **RTT Multi-Channel Viewer**: `http://127.0.0.1:47210/rtt`
- **Live Watch**: `http://127.0.0.1:47210/watch`
- **Project Info & Memory Map**: `http://127.0.0.1:47210/info`

In standalone browser mode, all four views share a top 4-tab navigation strip (**Timeline** / **RTT** / **Live Watch** / **Info**), a language switcher (**EN / 中文**, automatically synced via `?lang=` inside VS Code), and dark/light/high-contrast theme support following VS Code.

---

## 1. Timeline Oscilloscope (`/timeline`)

### Toolbar & Core Controls
- **Target control**: Resume, Halt, and Reset MCU (Reset asks for confirmation to avoid unintended resets on live power stages).
- **Add signal**: press `/` to focus the expression input with ELF global symbol autocomplete, sampling mode (`Auto`, `HSS`, `Poll`, `RTT`), and optional track group.
- **Timebase & navigation**: `100 µs` to `30 s` per division, `Space` to toggle live following, pan left/right by 1 division, and `Ctrl+0` to fit recorded history.
- **Presets, explicit HLREC v3 Runs & probe-free live follow**: save/load workspace `.haltd/timeline-presets.json` presets, live-follow probe-free `external`/`derived` series automatically, record explicit immutable **HLREC v3 Runs** under `.haltd/runs/` (with a 2-minute live hot RAM ring), inspect historical Runs in isolated read-only views (`view.*`), open the **Offline analysis** (`analyze.*`), **Bundle / Compat** (`bundle.*`), and **Controlled Tool** (`tool.*`) panels, and export CSV (`export.csv`) or PNG snapshots.
- **Main-Timeline 4-view derived overlays & sandboxed plugin UI**: live and offline operator outputs mount directly onto `/timeline` without custom frontend code—`Waveform` plots on main `CanvasPlot` tracks, `Span` renders as severity-colored highlight bands and badges, and `Table` + strictly read-only `DiagnosticCard` appear in the bottom **`Derived`** drawer with bidirectional global cursor sync (moving the cursor highlights the nearest row; clicking a row/span jumps the Timeline; live overlays show `tentative`, `lateArrivals`, and `subscriberSkipped` provenance). Plugins declaring `ui` open inside a restricted `<iframe sandbox="allow-scripts">` (`CSP connect-src 'none'` + manifest `allowedRpcs` `postMessage` whitelist); see [plugins.en.md](plugins.en.md).
- **FFT Spectrum & window stats**: shares the custom dual-canvas engine with the time-domain tracks; click **FFT** in the toolbar to compute backend real Radix-2 FFT (`analysis.spectrum`) over the visible viewport or A/B cursor span (Hann / Flat-Top / Blackman-Harris / Rect windows, Welch averaging, Peak Hold, harmonic snap markers, and THD readout), alongside exact backend `timeline.stats` mean/RMS readouts.
- **Empty-state quick actions**: offers direct buttons to focus expression input, browse RTT signals, or load a preset.

### Common Mouse & Keyboard Shortcuts
| Action | Effect |
|---|---|
| `Wheel` | Scroll along time axis |
| `Ctrl + Wheel` / `+` `-` | Zoom timebase (Time/Div) |
| `Shift + Wheel` | Zoom track Y-axis |
| `Drag` | Pan X / Y |
| `Ctrl + Drag` | Box zoom |
| `Click` / `A` / `B` | Place Sample cursor `S` and measurement cursors `A` / `B` (`Δt`, `1/Δt`, `ΔV`, `dV/dt`) |
| `Space` | Pause / resume live following |
| `/` | Focus expression input |
| `?` | Open full shortcuts modal |

---

## 2. RTT Multi-Channel Viewer (`/rtt`)

The RTT page pairs a left channel & decoded-signal rail with a virtualized log viewport:

- **Per-channel client ring cache**: automatically subscribes to all text up-channels (50,000 lines/channel). Switching channels preserves buffered history without clearing or resubscribing; reconnect backlog replays are deduplicated automatically.
- **Virtualized viewport & ANSI color**: fixed-row virtual scrolling batched via `requestAnimationFrame`, rendering ANSI SGR color sequences cleanly.
- **Filtering & inspection toolbar**:
  - Pause / resume auto-scroll (incoming lines continue buffering while paused);
  - Clear view (clears client view only);
  - Toggle host receive timestamps;
  - Level filters (`All`, `E`, `W`, `I`, `D`);
  - Substring or regular-expression (`.*`) search with previous/next match navigation;
  - Copy visible lines or export `.log` (triggers VS Code's native save dialog inside the extension).
- **Binary / struct channel handling**: channels decoded as `struct` / `systemview` display a clear notice linking to Timeline instead of garbled bytes; decoded numeric signals appear in the left rail with one-click Plot/Remove buttons.
- **Read-only browser boundary**: the WebUI RTT viewer is strictly read-only; send native RTT downlink input from the VS Code RTT terminal in an active debug session (`haltd/rttWrite`).

---

## 3. Live Watch (`/watch`) & Project Info (`/info`)

VS Code's **Live Watch** and **Haltd Info** sidebar webviews share the exact same `webui` Preact components and theme tokens as the standalone `/watch` and `/info` routes:

- **`/watch`**: non-halting variable read/write tree with per-node polling cadence, display formats (Dec/Hex/Bin/Char), address copy, and one-click send to Timeline.
- **`/info`**: offline-capable `.haltd/project.yaml` / `.haltd/local.yaml` workbench, `DBGMCU` freeze-on-halt picker, and `PT_LOAD` Memory Map treemap (see [info-panel.en.md](info-panel.en.md)).
