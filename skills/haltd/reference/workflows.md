# Haltd v2 AI Workflow Recipes

## Recipe A: Initialize / Discover -> Build -> Verify Symbols -> Flash -> Assert

When `.haltd/project.yaml` exists in the workspace (or any parent directory), `haltd` inherits `device`, `elf`, `interface`, `speed`, `probe`, `selector`/`serial`, and `dll` (`CLI / HALTD_* > .haltd/local.yaml > .haltd/project.yaml`).

```bash
# 0. Verify skill version matches local haltd binary
haltd skill check --json

# 1. Initialize once if `.haltd/project.yaml` does not exist yet, then inspect
haltd project init --device STM32F103C8 --elf build/Debug/fw.elf --json
haltd project --json

# 2. Offline compile
cmake --build --preset Debug

# 3. Offline symbol & memory-map verification (never flash unverified symbols)
haltd symbols --inspect g_app_state --depth 3 --json
haltd symbols --map --json

# 4. Incremental flash and run (standalone; use F6 Build & Reload if DAP holds the probe)
haltd flash --json

# 5. Wait for firmware initialization flag and check invariants
haltd wait-for "g_app_state.init_done == 1" --timeout 3s --json
haltd assert "g_app_state.fault_code == 0" --json
```

## Recipe B: Breakpoint Snapshot (Standalone Locals + Backtrace)

Inspect function-local variables and stack trace at a breakpoint without opening an IDE session (run standalone when no daemon/DAP session owns the probe):

```bash
haltd break-at "App/src/ctrl.cpp:84" --timeout 5s --locals --backtrace --resume --json
```

Or break on a function name:

```bash
haltd break-at ControlLoop_Step --elf build/Debug/fw.elf --device STM32F103C8 \
  --locals --backtrace --json
```

## Recipe C: Streaming Capture, HLREC v3 Runs & Offline Analysis

`haltd capture --mode auto` picks the probe's best sampling engine (J-Link HSS, XR-DAP hardware `ProbeTimed`, or CMSIS-DAP v2 / ST-Link `HostPoll`) and streams `.csv`, `.jsonl`, or an immutable **HLREC v3 Run** directory directly to disk so disconnects or `Ctrl-C` keep partial samples intact. When omitted, `--out` defaults to `.haltd/runs/capture-<ts>.csv`.

```bash
# Cross-probe streaming capture (CSV + sealed HLREC v3 Run; exits 3 on disconnect unless --allow-partial)
haltd capture \
  --expr g_ctrl.target_pos --expr g_ctrl.actual_pos \
  --mode auto --rate 1000 --duration 2s \
  --out .haltd/runs/step.csv --also-hlrec .haltd/runs/step_run \
  --zoh --allow-partial --json

# Verify the sealed HLREC v3 Run strictly read-only & convert offline
haltd compat inspect .haltd/runs/step_run --json
haltd export .haltd/runs/step_run --csv .haltd/runs/step_reexport.csv --zoh --json

# Offline FFT, read-only operator, and run-to-run diff (zero probe access)
haltd analyze fft .haltd/runs/step_run --series g_ctrl.actual_pos --window hann --json
haltd analyze diff .haltd/runs/baseline_run .haltd/runs/step_run --json

# Query O(log N) window stats or backend FFT spectrum over an active daemon session
haltd rpc timeline.stats '{"seriesIds":[1],"t0":0,"t1":2000000000}' --json
haltd rpc analysis.spectrum '{"seriesId":1,"t0":0,"t1":2000000000,"window":"hann","format":"json"}' --json
```

## Recipe D: HardFault & FreeRTOS Post-Mortem (Standalone)

Write diagnostic dumps under `.haltd/runs/` (auto-gitignored by `.haltd/.gitignore`):

```bash
# Decoded CFSR/HFSR/MMFAR/BFAR + fault PC/line
haltd info --fault --dump-stack .haltd/runs/fault_stack.json --json

# FreeRTOS tasks, stack watermarks, and per-task backtraces
haltd tasks --backtrace --json
```

## Recipe E: Closed-Loop PID Step-Response Tuning

1. Confirm safety bounds in `verify.yaml` and confirm actuator readiness with user (`reference/safety.md`).
2. Run capture & analysis scripts around a step command:
   ```bash
   python3 scripts/capture.py --spec verify.yaml --out-dir .haltd/runs/iter01
   python3 scripts/analyze.py --csv .haltd/runs/iter01/samples.csv --spec verify.yaml --out-dir .haltd/runs/iter01 --json
   ```
3. If `overshoot_pct` or `steady_state_error` fails, adjust gains inside `writable_bounds` via `haltd write` (in daemon mode, grant the parameter range in the active DAP session first):
   ```bash
   haltd write g_ctrl.pid.kp 1.35 --yes --json
   haltd write g_ctrl.pid.kd 0.08 --yes --json
   ```
4. Re-trigger step, re-capture, and re-run `analyze.py` until exit code `0` (max 5 iterations).

## Recipe F: Complex / Custom C++ Containers (`.haltd/visualizers.yaml`), `--addr` Fallback & Atomic RTT

1. **Inspect STL & Eigen containers offline**:
   ```bash
   haltd symbols --inspect "ConceptArm::leftArm" --depth 4 --json
   ```
   Use verified `leaves[].expr` paths directly in `haltd read` or `haltd capture --mode auto`:
   ```bash
   haltd capture --mode auto --rate 500 --duration 3s \
     --expr "ConceptArm::leftArm.frame_.jointState.angle[0].m_value" \
     --expr "ConceptArm::leftController.controllers_[1].filteredWrenchTool_[0]" \
     --out .haltd/runs/admittance.csv --json
   ```
2. **Persist custom zero-Lua declarative rules in `.haltd/visualizers.yaml`**:
   ```yaml
   - matchPrefix: "MyNs::PidState"
     summaryTemplate: "kp={kp} ki={ki}"
     children:
       - name: kp
         fieldPath: kp
       - name: ki
         fieldPath: ki
   ```
   Verify offline (`haltd symbols --inspect g_pid --json`) and reload on a running daemon via `--visualizer .haltd/visualizers.yaml` or `haltd rpc visualizers.reload '{}'`.
3. **Zero-config `--addr` fallback**:
   Never drop to a slow `haltd read` loop (~6 Hz). Read `rawAddress` once with `haltd symbols --inspect` and stream via `--addr`:
   ```bash
   haltd capture --mode auto --rate 500 --duration 3s \
     --addr 0x2000e040:f32[6] --addr 0x2000e790:f32 \
     --out .haltd/runs/admittance_addr.csv --json
   ```
4. **SWD asynchronous tearing**:
   Screen for isolated single-frame outliers in post-processing; when strict same-tick cross-field atomicity is required on J-Link, pack a snapshot struct in firmware and capture via `haltd rtt --channel 0 --duration 3s --out .haltd/runs/cal.log --json`.

## Recipe G: Multi-Probe Discovery, Linux USB udev Setup, Pack Matrix & XR-DAP Diagnostics

```bash
# 1. Enumerate local probes passively (does not touch target or scan LAN)
haltd probe list --json

# 2. Check the honest per-backend Pack verification matrix (identify/connect/uid/debug/flash)
haltd tool pack-matrix --json

# 3. On Linux, if `permissionDenied: true` appears for XR-DAP / CMSIS-DAP v2 / ST-Link:
haltd probe udev status --json
# Ask user to approve privileged rule installation, then run:
sudo haltd probe udev install --json
# (For SSH/headless hosts without desktop uaccess seat: add --group plugdev or --mode 0666)

# 4. Verify exact MCU name & DBGMCU freeze peripherals (mandatory for probe-rs & XR-DAP)
haltd devices --source probe-rs --filter STM32H743 --json
haltd devices --describe STM32H743IIT6 --json

# 5. Pin personal probe selection into gitignored .haltd/local.yaml (validated & comment-preserving)
haltd probe select --kind probe-rs --selector 0483:3748:53FF6A06 --json
# Or initialize both .haltd/project.yaml and .haltd/local.yaml together on a fresh repo:
haltd project init --device STM32H743IIT6 --elf build/fw.elf \
  --probe probe-rs --selector 0483:3748:53FF6A06 --json

# 6. XR-DAP: inspect local Wi-Fi status read-only (USB or Espressif 303A:1001 serial)
haltd probe xrdap wifi status --selector usb:1A2B3C4D --json

# 7. XR-DAP LAN discovery (opt-in preview)
haltd probe list --lan --timeout-ms 1500 --json
```

> Reminder: XR-DAP is **daemon-only**. Ensure a daemon/DAP session is connected first (`haltd serve --ensure` + IDE/DAP attach), then run `haltd read`, `capture`, etc. without `--no-daemon`.

## Recipe H: Offline Flash / RAM Region & Symbol Budget Audit

Use `--map` after each firmware build to inspect exact `PT_LOAD` placement across Flash, DTCM, AXI-SRAM, and CCM (counting `.data` in both Flash LMA and RAM VMA):

```bash
haltd symbols --map --device STM32H743IIT6 --max-symbols 500 --json
```

Compare `regions[].usedBytes / regions[].size` against target limits and inspect top `symbols[]` entries (with `file` and `line` attribution) to catch sudden code-size or RAM regressions before flashing.

## Recipe I: Probe-Free Live Sources, Unified Plugins & Live/Offline Operator Loop

Build and test a live+offline decoder or simulator data source without touching hardware (full spec in `reference/plugins.md`):

```bash
# 1. Scaffold & offline self-test (validates schema, chunk invariance 1 vs 4096, and live streaming roundtrip)
haltd plugin init .haltd/plugins/can_op --role operator --lang python --id com.acme.can-op --json
haltd plugin list --json
haltd plugin test .haltd/plugins/can_op --json

# 2. Ensure background daemon is running (no probe needed) and inject probe-free live data
haltd serve --ensure --json
haltd rpc source.register '{"kind":"scalar","name":"sim.iq","role":"source","unit":"A"}' --json
haltd rpc timeline.push '{"name":"sim.iq","role":"source","timeMode":"relative","samples":[[10000000,5.0],[20000000,18.5]]}' --json

# 3. Trust and attach the operator live (with optional 2-stage alignment to sim.iq)
haltd rpc plugin.enable '{"id":"com.acme.can-op","workspace":".","trust":true,"fromStart":true}' --json
haltd rpc source.derivedOverlays '{"operatorId":"com.acme.can-op"}' --json
```
