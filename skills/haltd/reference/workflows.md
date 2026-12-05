# Haltd AI Workflow Recipes

## Recipe A: Edit -> Build -> Verify Symbols -> Flash -> Assert

```bash
# 1. Discover project paths and device
haltd project --json

# 2. Offline compile
cmake --build --preset Debug

# 3. Offline symbol verification (never flash unverified symbols)
haltd symbols build/Debug/fw.elf --inspect g_app_state --depth 3 --json

# 4. Incremental flash and run
haltd flash build/Debug/fw.elf --device STM32F103C8 --json

# 5. Wait for firmware initialization flag and check invariants
haltd wait-for "g_app_state.init_done == 1" --elf build/Debug/fw.elf --device STM32F103C8 --timeout 3s --json
haltd assert "g_app_state.fault_code == 0" --elf build/Debug/fw.elf --device STM32F103C8 --json
```

## Recipe B: Breakpoint Snapshot (Locals + Backtrace)

Inspect function-local variables and stack trace at a breakpoint without opening an IDE session:

```bash
haltd break-at "App/src/ctrl.cpp:84" --elf build/Debug/fw.elf --device STM32F103C8 \
  --timeout 5s --locals --backtrace --resume --json
```

Or break on a function name:

```bash
haltd break-at ControlLoop_Step --elf build/Debug/fw.elf --device STM32F103C8 \
  --locals --backtrace --json
```

## Recipe C: 1 kHz HSS Capture, `.hlrec` Archive, and Analysis

```bash
# Direct CLI capture (CSV default + optional raw .hlrec archive)
haltd capture --elf build/Debug/fw.elf --device STM32F103C8 \
  --expr g_ctrl.target_pos --expr g_ctrl.actual_pos \
  --mode hss --rate 1000 --duration 2s \
  --out .haltd/runs/step.csv --also-hlrec .haltd/runs/step.hlrec --zoh --json

# Or convert an existing .hlrec recording offline
haltd export .haltd/runs/step.hlrec --csv .haltd/runs/step_reexport.csv --zoh --json
```

## Recipe D: HardFault & FreeRTOS Post-Mortem

```bash
# Check decoded CFSR/HFSR/MMFAR/BFAR + fault PC/line
haltd info --fault --elf build/Debug/fw.elf --device STM32F103C8 --dump-stack .haltd/fault_stack.json --json

# Inspect FreeRTOS tasks, stack watermarks, and per-task backtraces
haltd tasks --elf build/Debug/fw.elf --device STM32F103C8 --backtrace --json
```

## Recipe E: Closed-Loop PID Step-Response Tuning

1. Confirm safety bounds in `verify.yaml` and confirm actuator readiness with user (`reference/safety.md`).
2. Run capture script around a step command:
   ```bash
   python3 skills/haltd/scripts/capture.py --spec verify.yaml --out-dir .haltd/runs/iter01
   python3 skills/haltd/scripts/analyze.py --csv .haltd/runs/iter01/samples.csv --spec verify.yaml --out-dir .haltd/runs/iter01 --json
   ```
3. If `overshoot_pct` or `steady_state_error` fails, adjust gains inside `writable_bounds` via `haltd write`:
   ```bash
   haltd write g_ctrl.pid.kp 1.35 --elf build/Debug/fw.elf --device STM32F103C8 --yes --json
   haltd write g_ctrl.pid.kd 0.08 --elf build/Debug/fw.elf --device STM32F103C8 --yes --json
   ```
4. Re-trigger step, re-capture, and re-run `analyze.py` until exit code `0` (max 5 iterations).
