---
name: haltd
description: >-
  Embedded firmware build, offline ELF symbol inspection, J-Link flashing,
  breakpoint/Fault diagnostics, high-speed variable capture, and closed-loop
  hardware verification via haltd CLI (no MCP). Use when compiling STM32/ARM
  firmware, checking symbols/layouts offline, flashing via J-Link, reading or
  writing target variables, capturing HSS/RTT traces, or running iterative
  hardware-in-the-loop tuning and tests.
---

# Haltd Embedded Closed-Loop Workflow

Always prefer machine-readable `--json` output, inspect exit codes, and never
touch the probe during offline stages (`build`, `symbols`). No MCP server is
required: use `haltd` CLI commands and the stdlib Python scripts in `scripts/`.

## Closed-Loop Workflow

1. **Discover project** (`haltd project --json`):
   Resolve `device`, `elf`, `svd`, `buildCommand`, `family`, and `activePreset`
   from `.vscode/launch.json`, `.vscode/tasks.json`, `.haltd/project.yaml`, and
   `CMakePresets.json` / `Makefile`.
2. **Build offline**:
   Run the project's native build (for example `cmake --build --preset Debug` or
   `make -j`). Parse GCC `file:line:col: error:` diagnostics and fix compile
   errors before touching hardware.
3. **Inspect symbols offline** (`haltd symbols <elf> --inspect <expr> --json`):
   Verify every variable/expression exists, check exact byte offsets/types/sizes,
   and confirm `plottable` before flashing or sampling. Use `--list` or
   `--sizes` when checking symbol names or Flash/RAM usage.
4. **Flash & reset** (`haltd flash <elf> --device <dev> --json`):
   Program only changed sectors. If an IDE or `haltd serve` session already
   holds the probe, `haltd` transparently forwards via `POST /api/rpc` unless
   `--no-daemon` is given.
5. **Snapshot / Fault check**:
   - Quick read: `haltd read <expr> --elf <elf> --device <dev> --json`
   - Breakpoint locals & backtrace: `haltd break-at <func|file:line> --elf <elf> --locals --backtrace --json`
   - Fault check: `haltd info --fault --elf <elf> --device <dev> --json`
6. **Capture trace** (`scripts/capture.py` or `haltd capture`):
   Default output is CSV (ready for analysis) with optional `--also-hlrec` for
   raw binary archive. Artifacts go under `.haltd/runs/<timestamp>/`.
7. **Analyze metrics** (`scripts/analyze.py`):
   Compute `rise_time_s`, `overshoot_pct`, `settling_time_s`,
   `steady_state_error`, `rms_noise`, `min`, `max`, `mean` and evaluate all
   `verify.yaml` assertions (`0` = pass, `5` = assertion failed).
8. **Iterate or stop**:
   - **Parameter tuning only** (within `verify.yaml` `safety.writable_bounds`
     and safety rules): use `haltd write <expr> <val> --elf <elf> --yes --json`
     without reflashing, then re-run steps 6–7.
   - **Firmware logic change needed**: edit code and repeat from step 2.
   - **Stop immediately** when all assertions pass, a HardFault occurs, an
     iteration cap (default 5) is reached, or actuator/motor motion requires
     human confirmation.

## CLI Quick Reference

| Task | Command |
|---|---|
| Project context | `haltd project --json` |
| Offline symbol tree | `haltd symbols <elf> --inspect <expr> --depth 3 --json` |
| Offline symbol list | `haltd symbols <elf> --list --filter <pat> --json` |
| Offline section sizes | `haltd symbols <elf> --sizes --top 20 --json` |
| Incremental flash | `haltd flash <elf> --device <dev> --json` |
| Non-halting read | `haltd read <expr\|0xADDR> --elf <elf> --device <dev> --json` |
| Gated write | `haltd write <expr\|0xADDR> <val> --elf <elf> --device <dev> --yes --json` |
| Run control | `haltd halt\|go\|reset [--halt] --device <dev> --json` |
| Breakpoint snapshot | `haltd break-at <func\|file:line> --elf <elf> --locals --backtrace --json` |
| Condition wait / check | `haltd wait-for "<expr> == 1" --elf <elf> --timeout 2s --json` |
| Capture CSV (+hlrec) | `haltd capture --elf <elf> --expr a --expr b --mode hss --rate 1000 --duration 2s --out run.csv --json` |
| Export `.hlrec` to CSV | `haltd export rec.hlrec --csv out.csv --zoh --json` |
| Capture RTT stream | `haltd rtt --elf <elf> --channel 0 --duration 2s --out rtt.log --json` |
| Fault report | `haltd info --fault --elf <elf> --device <dev> --json` |
| Daemon RPC passthrough | `haltd rpc session.status` |

## Exit Codes

- `0`: success (and all `assert` / `wait-for` / `analyze.py` checks passed)
- `1`: CLI usage, invalid argument, or write-gate error
- `2`: probe not found or probe connection failed
- `3`: target / flash / memory read-write error
- `4`: symbol not found or ambiguous
- `5`: timeout or assertion failed (`wait-for`, `assert`, `break-at`, trigger, `analyze.py`)
- `6`: probe busy (held by another debugger/daemon when `--no-daemon` is set)

## Safety Rules (Mandatory)

- Read `reference/safety.md` before any `haltd write`, `halt`, or actuator test.
- Never execute `haltd write` without `--yes` (or `HALTD_ALLOW_WRITE=1`) and
  checking explicit `[min, max]` bounds.
- Ask the user for explicit confirmation before any action that energizes,
  enables, or moves motors, servos, or power stages.
- Verify `debug.freezeOnHalt` in `.haltd/project.yaml` and the MCU's `DBGMCU`
  timer freeze bits (`devices/*.yaml`) before halting a live PWM stage.
- See `reference/cli.md` for JSON schemas and `reference/workflows.md` for
  end-to-end recipes.
