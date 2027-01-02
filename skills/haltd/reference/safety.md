# Haltd Hardware & Actuator Safety Rules

Embedded debugging touches live physical hardware (motors, power converters,
servos, heaters, GPIOs). Follow these rules strictly before writing memory,
flashing, or halting the CPU.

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
1. Run `haltd project --json` and inspect `freezeOnHalt` (from
   `.haltd/project.yaml` -> `debug.freezeOnHalt`).
2. Run `haltd devices --describe <DEVICE> --json` and verify `overlay.freeze`
   lists the active PWM timers and watchdogs with their exact `DBGMCU` register
   addresses and bit masks (for example `tim1`, `tim8`, `hrtim1`, `iwdg`, `wwdg`).
   If `overlay` is `null`, the chip lacks a built-in freeze table — treat halting
   a live PWM stage as unsafe until confirmed by the user.
3. Prefer non-halting `haltd read` and `haltd capture --mode auto` whenever
   possible on active motor drives.

## 3. Multi-Probe Safety & Hardware Quirks
- **J-Link (prefer long-lived attach over repeated attach/disconnect)**: J-Link
  attach briefly halts the target MCU on connect even for non-halting commands.
  Prefer keeping a long-lived daemon / DAP session attached (reusing `haltd
  serve` / an active debug session) rather than repeatedly running standalone
  CLI attach/disconnect calls, especially on active real-time control loops.
- **`probe-rs` (CMSIS-DAP v2 / ST-Link)**: attaching or releasing clears hardware
  breakpoints (FPB slots). Do not rely on breakpoints persisting across
  standalone CLI invocations.
- **XR-DAP-S3 (1:1 wireless radio & STM32H7 SWD)**:
  - A weak USB Type-A port can brown-out the radio transmitter during peak TX
    (`ESP_RST_BROWNOUT` in `haltd probe xrdap wifi status`), causing unexpected
    disconnects during active tests. Use a well-powered USB-C/motherboard port.
  - Long flying SWD leads without series damping resistors (especially on
    STM32H7 where `PA13` defaults to Very High slew rate) can cause intermittent
    `status 31 (0x1F)` / `NO_ACK`; shorten leads and lower `--speed`.
- **XR-DAP Wi-Fi TCP flashing**: never flash an unpinned IP (`tcp:<host>`) —
  Haltd requires `mdns:<SN>` or `probe.expectedSerial` in `.haltd/local.yaml` so
  a DHCP change cannot flash the wrong robot/board.
- **Personal vs shared config**: put personal `probe.kind`, `probe.selector`,
  `probe.expectedSerial`, and `probe.dll` only in gitignored `.haltd/local.yaml`
  (never commit them to `.haltd/project.yaml`), and place scratch captures/dumps
  under `.haltd/runs/`.

## 4. Mandatory Human Confirmation Boundaries
STOP and ask the user for explicit confirmation before executing any action that:
- **Flashes or reloads firmware (`haltd flash`, `haltd/reload`, Build & Reload)** —
  always ask the user and receive explicit agreement first, even when no power
  stage is active;
- Enables power stages, arms motor controllers, or sets non-zero
  torque/current/velocity/position step targets on physical hardware;
- Modifies safety limits (current limit, speed limit, voltage cutoff, fault masks);
- Performs `haltd halt` or `haltd break-at` when PWM/power outputs are live and
  `debug.freezeOnHalt` has not been verified for the active timers;
- Writes to peripheral control registers or unverified raw memory addresses;
- Runs privileged Linux udev changes (`sudo haltd probe udev install|uninstall`).

## 5. Safe-Stop Path
If `analyze.py` detects runaway overshoot, `haltd info --fault` reports a fault,
or an unexpected physical behavior occurs:
1. Immediately write the firmware's safe-disable flag (e.g. `g_ctrl.enable = 0`
   or target current/duty `0`) if safe to do so, OR hold the core in reset:
   `haltd reset --halt --json` (ensure gate drivers pull outputs to Hi-Z on reset).
2. Report the failure metrics and ask the user to inspect hardware before
   re-enabling power.
