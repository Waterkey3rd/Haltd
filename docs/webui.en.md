# Haltd WebUI Guide (Timeline & RTT)

> [中文](webui.md) | **English**

When the Haltd daemon is running, it serves two embedded real-time web views on its local HTTP port (default `http://127.0.0.1:47110`), usable inside VS Code or in any browser:

- **Timeline Oscilloscope**: `http://127.0.0.1:47110/timeline`
- **RTT Multi-Channel Viewer**: `http://127.0.0.1:47110/rtt`

Both pages share a top navigation bar (**Timeline** ⇄ **RTT**), a language switcher (**EN / 中文**, automatically synced via `?lang=` when opened from VS Code), and a theme selector that follows VS Code light/dark/high-contrast themes.

---

## 1. Timeline Oscilloscope (`/timeline`)

### Toolbar & Core Controls
- **Target control**: Resume, Halt, and Reset MCU (Reset asks for confirmation to avoid unintended resets on live power stages).
- **Add signal**: press `/` to focus the expression input with ELF global symbol autocomplete, sampling mode (`Auto`, `HSS`, `Poll`, `RTT`), and optional track group.
- **Timebase & navigation**: `100 µs` to `30 s` per division, `Space` to toggle live following, pan left/right by 1 division, and `Ctrl+0` to fit recorded history.
- **Presets, recording & playback**: save/load workspace `.haltd/timeline-presets.json` presets, switch Source between **Live** and **rolling / `.hlrec` recordings**, and export CSV or PNG snapshots.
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
- **Binary / struct channel handling**: channels decoded as `struct` / `systemview` / `lua` display a clear notice linking to Timeline instead of garbled bytes; decoded numeric signals appear in the left rail with one-click Plot/Remove buttons.
- **Down-channel input**: send text commands with `↑` / `↓` command history.
