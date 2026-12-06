# Haltd Hardware & Actuator Safety Rules

Embedded debugging touches live physical hardware (motors, power converters,
servos, heaters, GPIOs). Follow these rules strictly before writing memory or
halting the CPU.

## 1. Write Gate (`haltd write`)
- `haltd write` refuses to run unless `--yes` is explicitly passed or
  `HALTD_ALLOW_WRITE=1` is set in the environment.
- Never bypass symbol validation by writing to arbitrary hardcoded hex
  addresses unless the user specifically supplied the address and verified its
  peripheral/SRAM mapping.
- Always check `writable_bounds` (`[min, max]`) from `verify.yaml` before
  issuing any `haltd write`. Never step a parameter by more than 25–50% of its
  safe range in a single iteration.

## 2. Halting CPU While Timers / PWM Are Running
When a Cortex-M core enters `halt` (via `haltd halt`, `haltd break-at`, or
`tasks --halt`), peripheral timers continue counting unless frozen by `DBGMCU`.
An unfrozen PWM timer will freeze its duty cycle at whatever compare value was
active at the moment of halt, which can drive full current through a motor
winding or FET bridge until hardware fault or thermal failure.

Before halting a live power stage:
1. Inspect `.haltd/project.yaml` -> `debug.freezeOnHalt`.
2. Verify the MCU family profile under `devices/` supports freezing the
   active PWM timers:
   - `devices/stm32f1.yaml`: `iwdg`, `wwdg`, `tim1`, `tim2`, `tim3`, `tim4` (`DBGMCU_CR` `0xE0042004`)
   - `devices/stm32g4.yaml`: `tim1`, `tim2..tim7`, `tim8`, `tim15..tim17`, `tim20`, `hrtim1`, `i2c1..4`, `lptim1`, `rtc`, `wwdg`, `iwdg`
   - `devices/stm32h7.yaml` & `devices/stm32h74.yaml`: family-specific `DBGMCU` timer/watchdog freeze bits
3. Prefer non-halting `haltd read` and HSS `haltd capture` whenever possible on
   active motor drives.

## 3. Mandatory Human Confirmation Boundaries
STOP and ask the user for explicit confirmation before executing any action that:
- Enables power stages, arms motor controllers, sets non-zero torque/current/velocity
  or position step targets on physical hardware;
- Modifies safety limits (current limit, speed limit, voltage cutoff, fault masks);
- Performs `haltd halt` or `haltd break-at` when PWM/power outputs are live and
  `debug.freezeOnHalt` has not been verified for the active timers;
- Writes to peripheral control registers or unverified raw memory addresses.

4. Re-enabling or machine-local configuration: put personal probe `serial` or `dll` overrides only in gitignored `.haltd/local.yaml` (never commit them into shared `.haltd/project.yaml`), and place scratch captures/dumps under `.haltd/runs/`.

## 4. Safe-Stop Path
If `analyze.py` detects runaway overshoot, `haltd info --fault` reports a fault,
or an unexpected physical behavior occurs:
1. Immediately write the firmware's safe-disable flag (e.g., `g_ctrl.enable = 0`
   or target current/duty `0`) if safe to do so, OR hold the core in reset:
   `haltd reset --halt [--device <dev>] --json` (ensure gate drivers pull outputs
   to Hi-Z on reset).
2. Report the failure metrics and ask the user to inspect hardware before
   re-enabling power.
