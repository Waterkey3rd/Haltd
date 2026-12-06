# Haltd AI Workflow Recipes

## Recipe A: Initialize / Discover -> Build -> Verify Symbols -> Flash -> Assert

When `.haltd/project.yaml` is already initialized in the workspace (or any parent directory), `haltd` automatically inherits `device`, `elf`, `interface`, `speed`, `serial`, and `dll` (`CLI / HALTD_* > .haltd/local.yaml > .haltd/project.yaml`).

```bash
# 1. Initialize once if `.haltd/project.yaml` does not exist yet, then inspect
haltd project init --device STM32F103C8 --elf build/Debug/fw.elf --json
haltd project --json

# 2. Offline compile
cmake --build --preset Debug

# 3. Offline symbol verification (never flash unverified symbols)
haltd symbols --inspect g_app_state --depth 3 --json

# 4. Incremental flash and run (inherits device & target.elf from .haltd/)
haltd flash --json

# 5. Wait for firmware initialization flag and check invariants
haltd wait-for "g_app_state.init_done == 1" --timeout 3s --json
haltd assert "g_app_state.fault_code == 0" --json
```

## Recipe B: Breakpoint Snapshot (Locals + Backtrace)

Inspect function-local variables and stack trace at a breakpoint without opening an IDE session:

```bash
haltd break-at "App/src/ctrl.cpp:84" --timeout 5s --locals --backtrace --resume --json
```

Or break on a function name (passing explicit overrides if outside a configured workspace):

```bash
haltd break-at ControlLoop_Step --elf build/Debug/fw.elf --device STM32F103C8 \
  --locals --backtrace --json
```

## Recipe C: 1 kHz Streaming Capture, Rolling 5-Min Recovery & Analysis

`haltd capture` streams `.csv`, `.jsonl`, or `.hlrec` directly to disk so mid-capture disconnects or `Ctrl-C` keep partial samples on disk. When omitted, `--out` defaults to `.haltd/runs/capture-<ts>.csv`. Meanwhile, any active daemon streams live probe samples into `.haltd/recordings/rolling/` (5-minute rolling window) and seals them automatically on probe disconnect.

```bash
# Direct CLI streaming capture (CSV + raw .hlrec archive; exits 3 on disconnect unless --allow-partial)
haltd capture \
  --expr g_ctrl.target_pos --expr g_ctrl.actual_pos \
  --mode hss --rate 1000 --duration 2s \
  --out .haltd/runs/step.csv --also-hlrec .haltd/runs/step.hlrec \
  --zoh --allow-partial --json

# Or inspect and recover the 5-minute rolling buffer offline (even after probe unplug)
haltd record list --json
haltd record save --last 60s --json
haltd record export rolling --csv .haltd/runs/rolling.csv --zoh --json

# Export a specific saved .hlrec file offline or prune old archives
haltd export .haltd/runs/step.hlrec --csv .haltd/runs/step_reexport.csv --zoh --json
haltd record prune --keep-days 7 --json
```

## Recipe D: HardFault & FreeRTOS Post-Mortem

Write diagnostic dumps under `.haltd/runs/` (automatically gitignored by `.haltd/.gitignore`):

```bash
# Check decoded CFSR/HFSR/MMFAR/BFAR + fault PC/line
haltd info --fault --dump-stack .haltd/runs/fault_stack.json --json

# Inspect FreeRTOS tasks, stack watermarks, and per-task backtraces
haltd tasks --backtrace --json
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
   haltd write g_ctrl.pid.kp 1.35 --yes --json
   haltd write g_ctrl.pid.kd 0.08 --yes --json
   ```
4. Re-trigger step, re-capture, and re-run `analyze.py` until exit code `0` (max 5 iterations).

## Recipe F: Complex / Custom C++ Containers (`.haltd/visualizers.lua`), `--addr` HSS Fallback, and Atomic RTT Calibration

1. **Inspect STL & Eigen containers offline** (`std::array` aliases/wrappers, `std::optional`, `std::tuple`, `Eigen::Matrix`/`Quaternion`):
   ```bash
   haltd symbols --inspect "ConceptArm::leftArm" --depth 4 --json
   haltd symbols --inspect "ConceptArm::leftController.controllers_[1]" --depth 3 --json
   ```
   Use the verified `leaves[].expr` paths directly in `haltd read` or `haltd capture --mode hss`:
   ```bash
   haltd capture --mode hss --rate 500 --duration 3s \
     --expr "ConceptArm::leftArm.frame_.jointState.angle[0].m_value" \
     --expr "ConceptArm::leftArm.externalForceState_.wrench.value.value.force[0].m_value" \
     --expr "ConceptArm::leftController.controllers_[1].minPivotRatio" \
     --expr "ConceptArm::leftController.controllers_[1].filteredWrenchTool_[0]" \
     --out .haltd/runs/admittance.csv --json
   ```

2. **Persist custom project container rules in `.haltd/visualizers.lua`**:
   For project-specific structs/wrappers, add a Lua rule in `.haltd/visualizers.lua` (auto-discovered by CLI & IDE, or pass `--visualizer custom.lua`):
   ```lua
   visualizer {
     match = "^MyNs::RingBuffer<",
     children = function(v) return v:field("storage_"):elements() end,
   }
   ```
   Then verify offline (`haltd symbols --inspect g_ring --json`) and sample directly with `haltd capture --expr "g_ring[0]"`. If a daemon is already running, pass `--visualizer .haltd/visualizers.lua` or call `haltd rpc visualizers.reload '{}'` to hot-reload.

3. **Immediate zero-config `--addr` HSS fallback**:
   Never drop down to a slow `eval.read` loop (~6 Hz) when a dynamic container cannot be resolved offline. Look up `rawAddress` once with `haltd symbols --inspect` and pass `--addr` (or pointer-cast `--expr`) straight to HSS `haltd capture`:
   ```bash
   haltd capture --mode hss --rate 500 --duration 3s \
     --addr 0x2000e040:f32[6] \
     --addr 0x2000e790:f32 \
     --out .haltd/runs/admittance_addr.csv --json
   ```
   For one-shot snapshots across multiple non-contiguous structs, batch them into a single RPC via `eval.readBatch` instead of issuing N `eval.read` calls.

4. **Preventing & handling SWD asynchronous tearing**:
   - Because SWD HSS and `eval.read` sample asynchronously while the CPU runs, an isolated single-frame outlier (such as a lone `0.000` sample during a `tick()` zero-and-recompute window) can occur. Screen for isolated single-tick glitches when computing statistics.
   - When strict same-tick cross-field atomicity is required (e.g., force/torque calibration or multi-axis system identification), copy all fields into a single packed telemetry frame in firmware and capture via `haltd rtt --channel 0 --duration 3s --out .haltd/runs/cal.log --json`.
