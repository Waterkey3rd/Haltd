### Choose your debug probe

Haltd talks to three probe backends through one unified daemon:

- **J-Link** — install SEGGER J-Link Software (supports 1 kHz HSS, native RTT, FlashBP, and Ozone coexistence).
- **ST-Link / DAPLink / CMSIS-DAP** — built-in via `probe-rs`, no extra runtime required (on Linux, ensure udev USB permissions are installed).
- **XR-DAP** — USB wired, 1:1 wireless, or opt-in LAN discovery.

Run **Select Debug Probe** to inspect connected probes and save your personal selection to `.haltd/local.yaml` without touching team files.

[Quick Start Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/quickstart.md)
