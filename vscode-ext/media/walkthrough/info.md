### Inspect target hardware, config & memory map

Open the **Haltd** sidebar from the left Activity Bar (or run **`Haltd: Open Project & Memory Info`**) at any time — no active debug session or probe is required:

- **Instant selectors** — switch probes (with one-click USB / LAN refresh), target MCU, built ELF artifacts, SWD clock, flash policy, and debug switches directly without saving forms.
- **Freeze-on-halt protection** — pick timers and watchdogs (`tim1`, `iwdg1`, etc.) from a filterable peripheral symbol table so PWM and watchdog hardware stop safely on breakpoints.
- **Memory Map** — inspect FLASH / DTCM / AXI-SRAM usage with build-to-build deltas, drill into a file-level treemap, jump to source, or send globals straight to Live Watch.

[Info Panel Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/info-panel.md)
