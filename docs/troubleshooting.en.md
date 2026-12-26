# Troubleshooting

> [中文](troubleshooting.md) | **English**

When diagnosing an issue, start by capturing baseline output or running **`Haltd: Collect Diagnostics`** in VS Code (generates a sanitized Markdown report including the tail of `serve.log`):

```bash
haltd probe list --json
haltd info --json
```

---

## 1. Probe or Driver Library Not Found

| Symptom | Likely Cause | Fix |
|---|---|---|
| Cannot load J-Link library | SEGGER J-Link Software is not installed or is in a custom portable folder | Only required for J-Link probes. Install SEGGER J-Link Software, set `probe.dll` in `.haltd/local.yaml`, or export `HALTD_DLL`. |
| USB permission denied on Linux (`probe-rs` / `XR-DAP`) | Missing udev USB rules | Run `haltd probe udev status` and install rules via `sudo haltd probe udev install` (for SSH/headless hosts add `--group plugdev` or `--mode 0666`), then reconnect the probe; `packaging/udev/69-haltd.rules` and `scripts/install-udev-rules.sh` are also in the repo. |
| Probe busy (exit code `6`) | Another debugger or external J-Link session holds the probe | Allow default daemon forwarding (omit `--no-daemon`) or close the conflicting debugger. |
| XR-DAP 1:1 wireless drops or brownout resets | Weak USB port power during TX bursts or long jumper-wire ringing | Use a well-powered USB port and lower SWD clock; see [XR-DAP Notes](xrdap-notes.en.md). |

---

## 2. Cannot Attach or Flash Fails

- **Check effective configuration**: run `haltd project --json` or expand **Effective configuration provenance** in the **Haltd Info Panel** to verify which file supplied `device`, `elf`, and `probe`.
- **SWD wiring & clock**: verify `SWDIO`, `SWCLK`, `GND`, and `VTref`; lower SWD clock to `1000`–`4000 kHz` on long jumper wires.
- **Exact MCU model for generic probes**: `probe-rs` and `XR-DAP` require an exact part name or unique package alias; search with `haltd devices --filter STM32H723`.
- **Windows path encoding**: SEGGER's J-Link DLL expects paths representable in the active Windows code page (`CP_ACP`).

---

## 3. Breakpoints, Stepping & Live Observation

- **Unbound (grey) breakpoint**: confirm the ELF matches current source and was compiled with `-g`, or that `-O2` did not fold/eliminate that line.
- **`Ctrl+W` does nothing or cannot resolve enclosing symbol**: ensure a C/C++ language server (such as `clangd`) provides document symbols and the cursor is not on a function-return chain (like `fn().x`).
- **No Timeline waveforms**: confirm sampling rate is not `Off`, the MCU is running, and the expression addresses a global/static variable.
- **Signal exceeds HSS budget**: raise SWD clock, lower sample rate, or switch the signal mode to `Auto` to fall back to polled sampling.
- **Empty Peripherals view**: click **Fetch SVD** in the Info Panel or run `Haltd: Fetch / Refresh Device SVD`; behind a corporate proxy, set `haltd.svd.mirrorPrefix` or specify a local `svd` path in `.haltd/project.yaml`.

---

## 4. RTT Shows No Output or Unsupported

- **Non-J-Link probes (ST-Link / DAPLink / XR-DAP)**: native RTT (`supports_native_rtt`) is currently implemented for J-Link only; generic memory-read RTT for all probe backends is planned next.
- **No RTT output on J-Link**:
  1. Ensure firmware calls `SEGGER_RTT_Init()` and `_SEGGER_RTT` exists in the ELF (`haltd symbols --lookup _SEGGER_RTT`).
  2. If the control block symbol is renamed or stripped, set `controlBlock: 0x2000xxxx` in `.haltd/rtt.yaml`.
  3. For high-rate binary channels, configure `SEGGER_RTT_MODE_NO_BLOCK_SKIP` in firmware so RTT never blocks control loops.
- **Target shell does not echo typed input**: enable `haltd.rtt.localEcho` in VS Code settings for line-buffered local echo.

---

## 5. Collecting Full Diagnostics

Run **`Haltd: Collect Diagnostics`** in VS Code, or inspect the daemon log directly:
- Linux default: `~/.cache/haltd/serve.log`
- Windows default: `%LOCALAPPDATA%\haltd\serve.log`
- Query active paths with `haltd rpc paths.info`.
