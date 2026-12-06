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

1. **Discover or initialize project** (`haltd project --json` / `haltd project init`):
   Resolve `device`, `elf`, `interface`, `speedKhz`, `serial`, `dll`, `svd`,
   `buildCommand`, `family`, `configSource`, and `activePreset` from
   `.haltd/project.yaml`, `.haltd/local.yaml`, `CMakePresets.json` / `Makefile`,
   and `*.ioc` (completely independent of `.vscode/`). If `.haltd/project.yaml`
   is missing, bootstrap it with `haltd project init --device <DEV> --elf <ELF>`;
   once configured, online CLI commands (`flash`, `read`, `capture`, etc.)
   automatically inherit `device`, `elf`, `interface`, `speed`, `serial`, and `dll`.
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
   Streams directly to disk (`.csv` via 100 ms watermark + ZOH, `.jsonl`, or
   `.hlrec`; default `--out` is `.haltd/runs/capture-<ts>.csv`, with optional
   `--also-hlrec` for raw binary archive). On mid-capture probe disconnect or
   `Ctrl-C`, partial data stays flushed on disk (`"partial": true`,
   `"stopReason": "probe_disconnected"`, exit `3` unless `--allow-partial`). Use
   `haltd record save` / `haltd record export rolling` to inspect or recover the
   daemon's last 5 minutes from `.haltd/recordings/rolling/`.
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
| Project init | `haltd project init --device <dev> --elf <elf> --json` |
| Project context | `haltd project --json` |
| Offline symbol tree | `haltd symbols [<elf>] --inspect <expr> --depth 3 --json` |
| Offline symbol list | `haltd symbols [<elf>] --list --filter <pat> --json` |
| Offline section sizes | `haltd symbols [<elf>] --sizes --top 20 --json` |
| Incremental flash | `haltd flash [<elf>] [--device <dev>] --json` |
| Non-halting read | `haltd read <expr\|0xADDR> [--elf <elf>] [--device <dev>] --json` |
| Gated write | `haltd write <expr\|0xADDR> <val> [--elf <elf>] [--device <dev>] --yes --json` |
| Run control | `haltd halt\|go\|reset [--halt] [--device <dev>] --json` |
| Breakpoint snapshot | `haltd break-at <func\|file:line> [--elf <elf>] --locals --backtrace --json` |
| Condition wait / check | `haltd wait-for "<expr> == 1" [--elf <elf>] --timeout 2s --json` |
| Capture CSV (+hlrec) | `haltd capture [--elf <elf>] --expr a --addr 0x2000e040:f32[3] --mode hss --rate 1000 --duration 2s [--out run.csv] [--allow-partial] --json` |
| Rolling list / save | `haltd record list --json` / `haltd record save --last 60s --json` |
| Rolling / file export | `haltd record export <rolling\|latest\|file.hlrec> --csv out.csv --zoh --json` |
| Prune recordings | `haltd record prune --keep-days 7 [--include-rolling] --json` |
| Export `.hlrec` to CSV | `haltd export rec.hlrec --csv out.csv --zoh --json` |
| Capture RTT stream | `haltd rtt --elf <elf> --channel 0 --duration 2s --out rtt.log --json` |
| Fault report | `haltd info --fault --elf <elf> --device <dev> --json` |
| Daemon RPC passthrough | `haltd rpc session.status` |

## Sampling Strategy & C++ Container Rules (`.haltd/visualizers.lua`)

- **Always prefer `haltd capture --mode hss` over polling `haltd read` / `eval.read`**:
  HTTP JSON-RPC polling (`eval.read` across multiple fields) only reaches ~5–30 Hz
  and introduces cross-call time skew, whereas HSS (`haltd capture --mode hss`)
  streams at 500–1000+ Hz with `dropped: 0`. Reserve `haltd read` and
  `eval.readBatch` (single-roundtrip multi-address RPC) for one-shot snapshots.
- **Built-in + `.haltd/visualizers.lua` container rules across CLI & IDE**:
  Built-in Lua visualizer rules cover `std::array` (including `using`/`typedef`
  aliases and single-base wrappers via `[i]`), `std::optional` (`.value` and
  `.has_value`), `std::tuple` (`[i]`), `Eigen::Matrix` / `Eigen::Quaternion`,
  `units::unit_t`, and `etl::*` consistently across `symbols --inspect`, `read`,
  `write`, `wait-for`, `assert`, `capture`, and VS Code. Always verify paths with
  `haltd symbols <elf> --inspect <expr> --depth 4 --json` and use `leaves[].expr`.
- **Custom project containers without modifying `haltd`**:
  When a firmware project defines its own custom container or wrapper struct, add
  a `visualizer { match = "...", children = ... }` rule to `.haltd/visualizers.lua`
  (auto-discovered from `.haltd/` or listed in `.haltd/project.yaml` under
  `visualizers:`), or pass `--visualizer <FILE>` directly to CLI commands (when
  using a running daemon, `--visualizer` also reloads rules via `visualizers.reload`).
- **Immediate zero-config fallback (`--addr`)**:
  If a dynamic container depends on runtime pointers/counts not resolvable offline,
  never fall back to a slow `eval.read` loop. Grab exact `rawAddress` values
  from `haltd symbols --inspect` and stream them via **HSS `haltd capture`**
  using `--addr 0xADDR:f32[N]` or pointer-cast expressions
  `--expr "*(float*)0xADDR"`.
- **SWD asynchronous tearing awareness**: SWD HSS and `eval.read` sample SRAM
  asynchronously while the CPU executes, so an isolated single-frame mid-tick
  transient (e.g., a lone `0.000` sample caught while a control loop clears and
  recomputes a buffer) can appear. Filter or check for single-frame outliers in
  post-processing; whenever strict same-tick cross-field atomicity is required
  (such as calibration or system identification), pack a snapshot struct in
  firmware and stream it over `haltd rtt`.
- **Official `.haltd/` project directory layout**:
  - Team-shared (commit to Git): `.haltd/project.yaml`, `rtt.yaml`,
    `visualizers.lua`, `timeline-presets.json`.
  - Auto-gitignored via `.haltd/.gitignore`: `.haltd/local.yaml` (personal
    J-Link `serial` / `dll` overrides), `state.json`, `recordings/` (5-min
    `rolling/` + `saved/`), and `runs/` (`capture` & verification archives).

## Exit Codes

- `0`: success (or `--allow-partial` capture after disconnect; and all `assert` / `wait-for` / `analyze.py` checks passed)
- `1`: CLI usage, invalid argument, or write-gate error
- `2`: probe not found or probe connection failed
- `3`: target / flash / memory read-write error, or mid-capture probe disconnect (partial data preserved on disk)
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
