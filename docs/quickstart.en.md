# Haltd 5-Minute Quick Start

> [中文](quickstart.md) | **English**

Get from installation to live debugging and real-time variables in five minutes, tailored to your probe backend. For the full configuration reference, see the [User Guide](usage.en.md).

---

## Step 1: Install & Prepare Your Probe

Install the platform `.vsix` package in VS Code (≥ 1.90); the `haltd` backend binary is bundled inside. Choose the path matching your probe:

### Path A: J-Link
1. Install **SEGGER J-Link Software** (`/opt/SEGGER/JLink` on Linux, `C:\Program Files\SEGGER\JLink` on Windows).
2. For portable or custom locations, set `probe.dll` in `.haltd/local.yaml` or export `HALTD_DLL`.
3. Highlights: 1 kHz HSS sampling, native RTT, Flash breakpoints, and Ozone co-attach.

### Path B: ST-Link / DAPLink / CMSIS-DAP v2 (`probe-rs`, no J-Link DLL)
1. **No J-Link installation required.**
2. On Linux, run `sudo haltd probe udev install` to install USB udev permissions (covers XR-DAP, CMSIS-DAP v2, and ST-Link; then reconnect the probe); Windows uses built-in WinUSB drivers.
3. Run `haltd probe list` to verify detection.

### Path C: XR-DAP-S3 (Wired / 1:1 Wireless)
1. **No J-Link installation required.**
2. Connect via USB (on Linux, run `sudo haltd probe udev install` first; for 1:1 wireless TX power stability, see [XR-DAP Notes](xrdap-notes.en.md)).
3. Experimental Wi-Fi TCP discovery is opt-in via the Info Panel's **LAN scan** icon or `haltd probe list --lan`.

---

## Step 2: Configure Your Project

1. Build your firmware with DWARF debug info (`-g`, fully compatible with `-O2`).
2. Open the firmware workspace in VS Code and run **`Haltd: Configure Project`** from the Command Palette (`Ctrl+Shift+P`), or open the built-in **Get Started with Haltd** walkthrough.
3. Confirm the detected MCU and `.elf` artifact. Haltd writes:
   - `.haltd/project.yaml` — team-shared device, ELF path, SWD clock, and safety settings (commit to Git).
   - `.haltd/local.yaml` — personal probe selector / DLL overrides (auto-ignored in `.haltd/.gitignore`).
   - `.vscode/launch.json` — thin `Haltd: Build & Debug` and `Haltd: Attach` entries.

---

## Step 3: Verify Hardware & Memory in the Haltd Info Panel (Offline-Capable)

Click the **Haltd** icon in the left Activity Bar (or run **`Haltd: Open Project & Memory Info`**):

1. **Pick a probe**: the Probe selector lists online USB probes automatically; use the adjacent refresh icon to rescan USB or the LAN icon for XR-DAP mDNS discovery. Selection writes straight to `.haltd/local.yaml`.
2. **Check memory usage**: horizontal bars show `FLASH`, `DTCM`, `AXI-SRAM`, and other regions at a glance; click any region to open the drill-down **Memory Map** treemap.
3. **Configure freeze-on-halt safety**: click **Select peripherals** under **Freeze on halt** to toggle `iwdg*`, `tim1`, `tim8`, etc. so watchdogs and PWM timers pause cleanly at breakpoints.

---

## Step 4: Press F5 & Observe Without Halting

1. Connect your probe and board, then press **`F5`** to flash changed sectors and stop at `main` (or launch **Haltd: Attach** without resetting).
2. Inspect live variables:
   - Place the cursor on any symbol or member chain in C/C++ source and press **`Ctrl+W`** (`Cmd+W` on macOS) to add it to **Live Watch**.
   - Press **`Ctrl+G`** (`Cmd+G` on macOS) to stream it to the **Timeline** oscilloscope.
   - After editing code, press **`F6`** for **Build & Reload** without losing watches or breakpoints.
3. View RTT: run **`Haltd: Open RTT Terminal`** to pick any active up-channel, or **`Haltd: Open RTT Signals`** for the multi-channel cached WebUI viewer.

---

## Next Reading

- [Haltd Info Panel Guide](info-panel.en.md)
- [WebUI (Timeline & RTT) Guide](webui.en.md)
- [Troubleshooting](troubleshooting.en.md)
- [Complete User Guide & Reference](usage.en.md)
