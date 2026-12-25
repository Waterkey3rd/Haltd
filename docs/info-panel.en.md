# Haltd Info Panel (Configuration & Memory Map)

> [中文](info-panel.md) | **English**

The **Haltd Info Panel** lives in its own **Haltd** sidebar in the left Activity Bar (and can also be dragged to the secondary sidebar or bottom panel, or opened anytime via **`Haltd: Open Project & Memory Info`**). It works **without an active debug session or connected probe**, falling back to the `haltd` CLI offline.

---

## 1. Layout & Interaction Principles

The panel is designed as a flat instrument control bar with two main views (**Overview** and **Memory Map**) and progressive disclosure—**no text-input forms and no Save button**:

- **Header bar**: switches between **Overview** and **Memory Map**, displays live daemon/session pulse (click to inspect capabilities, open `serve.log`, or copy diagnostics), and offers quick icons to refresh, run the setup wizard, or open `.haltd/project.yaml`.
- **Instant apply with Undo**: every selector and toggle performs a comment-preserving YAML edit and shows a brief status toast with one-click **Undo**.
- **Team vs. machine-local separation**:
  - Probe selection (`probe.kind` / `probe.selector`) writes to gitignored **`.haltd/local.yaml`**.
  - Device, ELF, SWD speed, flash policy, debug switches, and `freezeOnHalt` write to team-shared **`.haltd/project.yaml`**.

---

## 2. Overview View

### Target & Debug Controls
- **Probe selector**: automatically enumerates online USB probes via `probe.list` (offline fallback `haltd probe list --json`), with adjacent **USB refresh** and opt-in **LAN scan** icon buttons. The last option invokes the manual TCP/DLL wizard.
- **Device picker**: displays current MCU model and core; click to open `Haltd: Select Device`.
- **ELF selector**: lists discovered 32-bit ARM `.elf`/`.axf` files with build age, paired with a quick **Build & Reload** button.
- **SWD clock & Flash policy**: compact clock dropdown and `Changed / Always / Skip` segmented switch.
- **Core debug flags**: instant toggles for `Run to main`, `Mask IRQ on step`, and `Fault catch`.

### Memory Telemetry & Freeze Protection
- **Memory region bars**: shows primary regions (`FLASH`, `DTCM`, `AXI-SRAM`, etc.) with used/total bytes, utilization percentage, and `±` delta versus the previous build. Click any bar to jump straight into **Memory Map** filtered to that region.
- **Freeze on halt (`freezeOnHalt`)**: displays active peripherals inline; clicking **Select peripherals** opens a searchable symbol-table popover grouped into Watchdogs, Timers, and Comms & Clock with `DBGMCU` register addresses/bits and quick presets.
- **Chip overlay & SVD status**: shows the active `devices/*.yaml` overlay family and SVD cache state, with an inline **Fetch SVD** action when uncached.

### Collapsed Disclosures (On Demand)
- **Hardware memory regions & `postConnect`**: full region address table, `postConnect` writes, and flash algorithms.
- **Effective configuration provenance**: field-by-field table showing effective values and where each originated (`project.yaml`, `local.yaml`, `auto`, `default`).
- **Daemon capabilities & diagnostics**: capability flags, log paths, and one-click diagnostics copy.

---

## 3. Memory Map View & LMA/VMA Accounting

Memory usage is derived directly from **ELF `PT_LOAD` program headers and DWARF compilation units** (not GNU ld `.map` files), so it works identically with GCC and Clang/LLD:

- **Dual LMA/VMA accounting for `.data` / `.ramfunc`**: initialized sections whose load address (`p_paddr`) differs from runtime address (`p_vaddr`) are counted in both their Flash load region and their RAM runtime region.
- **`.bss` / `.noinit`**: `SHT_NOBITS` sections are counted in RAM only.
- **Unmapped buckets**: sections outside declared chip regions (e.g., external QSPI Flash) are grouped into `Other (Flash)` / `Other (RAM)` so totals always conserve.
- **Interactive exploration**:
  - **Treemap** drills down through `directory → source file → symbol` with breadcrumbs.
  - Table switches between **Top symbols**, **Largest delta** (per-file build diff), and **Sections**.
  - Click any symbol to jump to its source declaration; click the eye icon on any global variable to add it to **Live Watch**.

---

## 4. Matching CLI & RPC (Available Outside VS Code)

All underlying data comes from the Rust core and is reusable from CLI scripts or other IDEs:

```bash
# Describe chip memory regions, flash algorithms, and DBGMCU overlay
haltd devices --describe STM32H723VG --json

# Compute PT_LOAD region usage and DWARF-attributed symbol memory map
haltd symbols build/app.elf --map --device STM32H723VG --json

# Discover effective project config, provenance, and ARM ELFs
haltd project --json
```
