# XR-DAP Measured Behaviors & Caveats

> [中文](xrdap-notes.md) | **English**

While building and hardware-testing `Haltd`'s XR-DAP (CMSIS-DAP v2 + XR vendor extensions) backend across **wired (`Local`)** and **wireless 1:1 (`Host ↔ Remote`)** links, we observed several undocumented behaviors that can easily be mistaken for each other. This note records the symptoms, measured data, root causes, and workarounds.

> Local comparisons in §§2–3 used **XR-DAP-S3 (FW `0.7.0`, protocol `2.0.0`, USB Full-Speed `wMaxPacketSize = 64 B`, negotiated `packet_size = 1024 B`, `packet_count = 4`, `ring_bytes = 32768`, `features = 0xEF`)** on standalone **STM32F103C8** and **STM32H743VGT6** boards (no external peripherals, no relay).

---

## 1. Field guide: a read worked, then failed

First check **whether the USB device disappeared**, then **which probe's uptime fell**. A single SWD fault does not establish a brownout.

| Symptom | Check first | Controlled comparison |
|---|---|---|
| Pairing or large transfers cause `device disconnected` / `Errno 108` and USB re-enumeration | A laptop Type-A port and long cable may not handle S3 radio TX peaks. If only `Diag(L)` uptime falls, start with **Host** power | Keep the workload fixed. Try a short cable and a well-powered USB-C / Thunderbolt port; power Host and Remote separately. Connector type alone guarantees nothing (§2) |
| USB stays up but Remote diagnostics time out or only `Diag(R)` uptime falls | Check **Remote** power, paired slot and range. A timeout alone does not prove a reboot | Move closer and check peer identity and uptime before changing target firmware |
| Remote replies or the link is wired. Previously readable addresses now report `status 31 (0x1F)`, corrupt `DPIDR` or `NO_ACK` | For one address, check mapping and permissions first. For intermittent faults across known-good addresses, inspect target power, common ground, SWDIO/SWCLK leads and **series damping resistors** for possible ringing, especially on H7 | Shorten wires, keep a ground return next to each signal and check for missing or 0 Ω series links. Even 100 kHz failed on the test setup (§3) |
| Target goes dark on erase, halt or reset but the probe stays up | Check **target** power, not just laptop USB. On a separate H723 board VTref fell to 0–0.4 V and the board restarted after about 778 ms | Check target rail and reset flags before assuming SWD signal problems |
| `SUB_READ 0xFF` only under load; USB stays up | Check radio and SWD load. Forwarding timed out at 10 MHz with 16 channels × 6.25 kHz | Keep wiring fixed, try 16 channels × 2–3 kHz or 8 × 5 kHz, then compare skips, drops and backlog at stop before increasing rates |

These are checks, not automatic diagnoses. Haltd preserves the underlying error and failing memory address. It does not reconfigure GPIOs, switch slots or shrink radio packets.

---

## 2. Issue 1: ESP32-S3 Hardware Brownout Reset (`ESP_RST_BROWNOUT`) Under Wireless 1:1 20 dBm TX Bursts

### Symptoms

- On a single standard USB Type-A cable in wireless 1:1 bridge mode (`role = Host, paired = true`), sustained large transfers (`>= 112 B`) or starting pairing (`0x20`, which runs full-power `phy_init` RF calibration when NVS is empty) reboot the **PC-side Host ESP32-S3**: `USB receive failed: device disconnected` (`Errno 108`), Linux re-enumerates the USB device number, and `Diag(L).uptime_ms` resets to `~2–4 s`, while the target-side remote probe (`Diag(R)`) and target MCU stay up.
- One remote probe reboot was also observed during wireless `0x06 TransferBlock READ 128w` (`516 B` radio TX reply: `Diag(R).uptime_ms: 487492 → 2143 ms`).

### Measurements & Hardware Register Proof (`ESP_RST_BROWNOUT = 9`)

1. **Single Type-A cable failure reproduction (standalone STM32H743VG, read-only `0x81 READ`)**:

| Command & Wire Size | Full-Speed OUT Packets | Single Type-A Result | Host `Diag(L)` / USB | Remote `Diag(R).uptime_ms` |
|---|---:|---|---|---|
| `5 items` (`OUT = 57 B`, `IN = 38 B`) | 1 | **7,300 / 7,300 PASS** (plus 54 s flash = `36,720` pkts, 0 resets) | No disconnect | Continuous |
| `6 items` (`OUT = 68 B`, `IN = 45 B`) | 2 | **7,850 / 7,850 PASS** | No disconnect | Continuous |
| `10 items` (`OUT = 112 B`, `IN = 73 B`) | 2 | **Reboot @ iter 254/300** (probabilistic; another 6,500 passed) | Re-enumerated, `21239 → 2189 ms` | Continuous (`443529 → 446442 ms`) |
| `11 items` (`OUT = 123 B`, `IN = 80 B`) | 2 | **Reboot @ iter 41/300** | Re-enumerated, `2189 → 2180 ms` | Continuous (`446442 → 448930 ms`) |
| `12 items` (`OUT = 134 B`, `IN = 87 B`) | 3 | **Two reboots**: iter **31/50** & **16/500** | Re-enumerated (`348565 → 9814 ms`) | Continuous (`422053 ms`) |
| `32 items` (`OUT = 354 B`, `IN = 227 B`) | 6 | **Reboot @ iter 3/200** (probabilistic; another 4,500 passed) | Re-enumerated (`95981 ms → reset`) | Continuous |
| `60 items` (`354 B + 310 B` back-to-back) | 6 + 5 | **Reboot @ iter 390/1000** | Re-enumerated, `246051 → 4300 ms` | Continuous (`301298 → 308895 ms`) |
| **Control: wired `Local` `60 items` (`662 B`)** | 11 | **1,000 / 1,000 PASS** (`3.63 s`, 0 disconnects, 0 errors) | No disconnect | No radio link |

2. **3-way power A/B test + hardware reset-reason register proof** (ESP32-S3 DevKit with `1000 mA` `CJ6107A33GW` LDO, `XRDAP-ESP v0.7.0` + `IDF v5.5.2`, exposing `esp_reset_reason()` in `0x40 Diag`, with `nvs` `0x210000..0x217000` erased):

| Power Setup (Same Board `E072A1D3BA38`) | Firmware & Condition | Result | `esp_reset_reason()` |
|---|---|---|---|
| **Single Type-A cable** | Web-flasher stock & local stock-config, empty NVS + `0x20` Start Pair | **Instant reboot in `< 0.5 s`** (web-flasher 2/2 + local 1/1) | **`9 (ESP_RST_BROWNOUT)`** |
| **Type-A + CH343 dual supply (test setup only, not general wiring advice)** | Unmodified web-flasher stock, empty NVS + `0x20` Start Pair | **Passed on the first try** (`pair_state=1`, 0 resets); plus `8,600+` large pkts (up to `1005 B`) with 0 resets | No reset |
| **Single Thunderbolt / USB-C cable** | Local stock-config (`free_heap = 12,928 B`), empty NVS + `0x20` + full H743 stress | **`0x20` passed 100%**; after pairing, full H743 suite **100% PASS, 0 resets** (below) | **`1 (ESP_RST_POWERON)`** (no reset) |

3. **Full wireless H743 stress on single Thunderbolt/USB-C cable (`2 MHz`, ~20,000 radio packets, 0 reboots, 0 new `radio_err`)**:
   - All 16 `bisect` cases × 100 iters (`0x81 READ` 5–16 items, `0x83 SUB_START` 3–32 items `488 B`, `0x06 TB READ` `56w/64w/250w (1004 B IN)`, `0x06 TB WRITE` `14w/15w/16w/64w (261 B OUT)`): **1,600 / 1,600 PASS**;
   - Heavy max-size stress: `0x81 READ 60 items (662 B OUT)` **500/500 PASS** (`4.68 s`), `0x06 TB WRITE 250w (1005 B OUT)` **500/500 PASS** (`5.58 s`, **`87.5 KiB/s`**), `0x06 TB READ 250w (1004 B IN)` **500/500 PASS** (`5.03 s`, **`97.1 KiB/s`**).

### Root Cause, Recommendations & `Haltd` Policy

- **Root cause**: Source audit of `XRDAP-ESP v0.7.0` (`d07971d`) / `xrdap-core v0.7.0` / `libxr 0a159c31` found no `> 64 B` USB Bulk OUT reassembly bug. The actual trigger is hardware **`ESP_RST_BROWNOUT (9)`** from three compounding factors:
  1. `esp_raw_transceiver.cpp` hardcodes maximum Wi-Fi TX power **`esp_wifi_set_max_tx_power(80)` (20 dBm)**;
  2. `sdkconfig` defaults to the strictest brownout threshold **`CONFIG_ESP_BROWNOUT_DET_LVL=7` (~2.9–3.0 V)**;
  3. Even with a 1000 mA LDO, single Type-A port headroom + A-to-C cable resistance + onboard Schottky diode drop + small bulk decoupling caps dip the 3.3 V rail below ~2.9 V during **20 dBm full RF calibration (~450–500 mA spike)** or **back-to-back long-packet 20 dBm TX bursts** (longer PA on-time than `<= 64 B` packets);
  4. Stock firmware disables UART0 console (`CONFIG_ESP_CONSOLE_NONE=y`) and omits `LastResetReason()` from `0x40 Diag`, making brownout resets look like silent crashes.
- **Recommendations**:
  - Power Host and Remote from a **high-headroom USB-C / Thunderbolt port with a short low-resistance cable** (use separate powered ports for the two boards if necessary);
  - Upstream `XRDAP-ESP` suggestion: lower or expose configurable Wi-Fi TX power for desktop 1:1 radio (e.g. 13–15 dBm default) and include `LastResetReason()` in `0x40 Diag`.
- **`Haltd` packet sizing**: `64 B` is the USB endpoint packet size, not the DAP command limit. Wired and paired USB share one path. Host v0.7.1 splits `0x81/0x82` by negotiated size and a maximum of 32 items. Haltd therefore sends 60 items as 32 + 28, unlike the single-request stress test above. Flash `TransferBlock` reads and writes share one budget: up to 250 words at `packet_size=1024` (1005 B OUT or 1004 B IN), fewer on smaller links.
- **Triage**: For `device disconnected`, check the PC cable, port power and USB re-enumeration. Check Host and Remote power separately for radio. A disconnect alone does not prove brownout. If USB stays up but Remote diagnostics fail, inspect the remote board and radio link. If Remote replies but SWD attach fails, check target power, shared ground and SWD wiring; see the H7 notes below.

### Historical Wireless Caps (STM32H743VG, not current defaults)

| Path | Wireless Cap | SWD Clock | Measured Rate | Req/s | RTT (p50 / p99) |
|---|---|---:|---:|---:|---|
| `0x06 TB READ` | `56w` (`5 B` OUT / `228 B` IN) | `1 MHz` / `2 MHz` | **`35.71`** / **`63.99 KiB/s`** | `163.2` / `292.5` | `5.57 / 11.98` · `3.27 / 4.77 ms` |
| `0x06 TB WRITE` | `14w` (`61 B` OUT / `4 B` IN) | `1 MHz` / `2 MHz` | **`14.86`** / **`23.24 KiB/s`** | `271.7` / `425.0` | `3.03 / 7.99` · `2.25 / 4.06 ms` |
| `0x81 CMD_READ` | `5 items` (`57 B` OUT) | `1 MHz` / `2 MHz` | **`8.03`** / **`12.53 KiB/s`** | `411` / `641.5` | `2.01 / 4.00` · `1.51 / 2.92 ms` |
| `0x82 CMD_WRITE` | `4 items` (`62 B` OUT) | `1 MHz` / `2 MHz` | **`11.03`** / **`9.92 KiB/s`** | `705.7` / `634.9` | `1.00 / 4.40` · `1.50 / 3.35 ms` |
| `0x85 SUB_READ` (sampling) | `3 B` OUT / up to `1000 B` IN | `2 MHz` (H743) / `24 MHz` (F103) | **`152.7 KiB/s`** (32ch) / **`660–738 KiB/s`** (F103) | `depth=4` pipeline | 0 drops |

> The old `14w` cap yielded roughly `15–33 KiB/s` while flashing. The `87.5 / 97.1 KiB/s` figures above measure raw block writes / reads, not end-to-end flash programming with sector comparison, erase and verification.

---

## 3. Issue 2: STM32H7 Reset-Default `PA13 (SWDIO) = Very High` Ringing & Crosstalk on Un-terminated Wires

### Symptoms

- On **STM32H723** and **STM32H743** connected to XR-DAP over un-terminated jumper wires (in **both wired `Local` and wireless `Remote`** modes), SWD randomly loses frame sync at **all** frequencies (even **`100 kHz`**):
  - Pure `DPIDR` reads hit `[05, 00, 09]` (`SWD PROTOCOL_ERROR`), immediately followed by persistent `[05, 00, 07]` (`NO_ACK`) until a line reset;
  - Occasional high-byte bit-shifted `DPIDR` corruption (`0x6BA02477 → 0xB3A02477` / `0xF6F81477` / `0xDDD01277`);
  - Memory/register reads fail randomly with `XR-DAP item status 31 (SWD error)`;
  - The exact same probe works cleanly on **STM32F103C8**.

### Reversible A/B/A Proof Across All 4 `GPIOA->OSPEEDR` (`PA13`) Levels (Zero Wire Changes)

Toggling STM32H743 `GPIOA->OSPEEDR` (`0x58020008`, controlling `PA13 SWDIO` output slew rate) in wired `Local` mode:

| `PA13 OSPEEDR` (`0x58020008`) | `1 MHz` (200×5 READ) | `4 MHz` (200×5 READ) | `12 MHz` (200×5 READ) | `20 MHz` (200×5 READ) | Pure `DPIDR` 200× sweep (`500k–20M`) |
|---|---|---|---|---|---|
| **`11` Very High (H7 reset default `0x0C000000`)** | `05 00 07` NO_ACK | `05 00 07` NO_ACK | `05 00 07` NO_ACK | iter 31 `status=31` | Most clocks `0/200` |
| **`10` High (`0x08000000`)** | `05 00 07` NO_ACK | `05 00 07` NO_ACK | `05 00 07` NO_ACK | iter 52 `status=31` | Most clocks `0/200` |
| **`01` Medium (`0x04000000`)** | `05 00 07` NO_ACK | `05 00 07` NO_ACK | `05 00 07` NO_ACK | iter 162 `status=31` | `500k/1M/8M/10M/16M` all `0/200`; `20M` captured `0xB3A02477` |
| **`00` Low (`0x00000000`)** | **200/200 PASS** (`0.22s`) | **200/200 PASS** (`0.07s`) | **200/200 PASS** (`0.07s`) | **200/200 PASS** (`0.05s`) | **`500k / 1M / 8M / 10M / 12M / 16M / 20M` all 200/200 (0 err)**; `24M` = `0/200` |

With `PA13 = Low (00)` on the exact same probe and jumper wires:
- `0x06 TB READ 250w` (`1004 B` IN): `4 MHz` 200/200 (**`305 KiB/s`**), `12 MHz` 200/200 (**`407 KiB/s`**);
- `Haltd @ 12 MHz` full debug suite (FreeRTOS, BP + active-FPB `next`, `stepIn/stepOut`, conditional BP, DWT watchpoint, `IWDG1` freeze) and sampling (`1ch @ 100 kHz` 49.0 kfps, `8ch @ 5 kHz` full rate, `32ch @ 6.25 kHz` `166k pts/s / 650 KiB/s`) all passed with **0 errors and 0 dropped frames**.

### What the measurements establish

With the same leads and clock, changing PA13 slew rate repeatedly changed the outcome. This points to ringing or crosstalk from fast edges, not a direct measurement of every waveform. A lower SWD clock need not slow signal edges. The same setup did not reproduce this on F103C8, and H743 on Low still failed at 24 MHz.

### Workarounds & STM32CubeMX Note

1. **Check hardware first (including reset and flash; validate 24 MHz separately)**:
   - Check schematics and populated resistors on both ends; shorten signal and ground paths. If undamped, compare series resistance (22–100 Ω candidates, starting at 33–47 Ω). Do not use pull-ups or blindly stack resistors. The A/B/A measurement varied PA13 slew rate, not resistor values.
2. **Software workaround (for runtime debugging/sampling up to `20 MHz` without changing wires)**:
   - **STM32CubeMX cannot set SWD pin speed in the GUI**: under `SYS → Debug = Serial Wire`, CubeMX locks `PA13 / PA14` and does not emit a `GPIO_InitStruct` or speed selector for them.
   - Add one line inside a `USER CODE` block after `__HAL_RCC_GPIOA_CLK_ENABLE()`:
     ```c
     /* Lower PA13 (SWDIO) slew rate to Low (00) to avoid SWD crosstalk on un-terminated wires */
     MODIFY_REG(GPIOA->OSPEEDR, GPIO_OSPEEDR_OSPEED13_Msk, 0U);
     ```
   - Note: system reset / pre-flash reset restores `GPIOA->OSPEEDR` to `11 (Very High)` until firmware runs, so hardware damping remains necessary for reliable flashing over long jumper wires.

---

## 4. Other Measured XR-DAP Behaviors & `Haltd` Handling

- **`Auto` role transitions**: With `role_setting = Auto`, rebooting the target-side probe while the PC-side probe stays plugged in can briefly leave the PC probe in `role = Remote` until a `DAP_Connect` re-negotiates `role = Host` (or `role = Local` when directly wired). `Haltd` reconciles radio role after `DAP_Connect` and switches between `wired-low-latency` and `wireless-high-latency`.
- **Radio backoff is not a power workaround.** On paired USB, a `SUB_READ` taking ≥25 ms or both skips and drops increasing in one poll triggers preventive backoff. Skips or drops alone do not. An explicit `0xFF` still collapses the window and drains outstanding replies. Prefetch depth falls to one and can grow with backlog up to four 500 ms after the last trigger. The requested period, SWD clock and packet size are unchanged. The two radio heuristics do not apply to wired Local.
- **Evidence**: At 10 MHz with 16 channels × 6.25 kHz, forwarding timed out and stop failed (5 errors and 30,400 B left). Both counters reached zero in the historical retest with backoff and stop/drain changes together. This does not isolate the optimum threshold or establish Host brownout.
- **Reset failures**: The ~778 ms H723 outage coincided with target rail loss and POR/BOR. Host waits about 500 ms for reset evidence. Haltd does not blindly reconnect for another 1.6 s on arbitrary failures. Regaining SWD access cannot confirm system reset, halt and DEMCR restoration.
- **FPB step-past with `C_MASKINTS`**: Because XR-DAP has no probe-side stepping hook, stepping past an active FPB breakpoint on an RTOS with 1 kHz SysTick can livelock in the ISR. `Haltd` masks interrupts via `DHCSR.C_MASKINTS` for the single step (restoring afterward) and uses a single `DHCSR` write for `resume()`.

---

## 5. XR-DAP 0.7.0 performance targets (Host v0.7.1)

[ESP firmware v0.7.0](https://github.com/Jiu-xiao/XRDAP-ESP/releases/tag/v0.7.0) · [Host v0.7.1](https://github.com/Jiu-xiao/XRDAP-Host/releases/tag/v0.7.1) · [CH32](https://github.com/Jiu-xiao/XRDAP-CH32) · [F103C8](https://github.com/Jiu-xiao/XRDAP-F103C8)

These targets come from the **0.7.0 announcement for ESP32-S3 at 24 MHz SWD**, not a Haltd acceptance run. The [performance table shipped with the ESP repo](https://github.com/Jiu-xiao/XRDAP-ESP/blob/v0.7.0/docs/performance.md) still records the **0.6.0** baseline. Wireless means point-to-point radio, not Wi-Fi STA/TCP. UART and OpenOCD results are upstream comparisons, not Haltd features.

| Metric | Wireless 1:1 | Wired USB |
|---|---:|---:|
| One variable, delivered samples/s | 62,500–70,000 | 73,500 |
| 32 variables, aggregate peak | 200,000 points/s | 213,000 points/s |
| 64 variables, sustained | 2.5 kHz × 64 = 160,000 points/s, 0 drops | Not specified |
| Block memory write / read | 472 / 799 KiB/s | 480 / 968 KiB/s |
| Link latency | ~1 ms | Not specified |
| Full erase, write and verify, 105 KB | 10 m through one wall: 2.5 s; 15 m through two walls: 3.1 s | Not specified |
| OpenOCD read, 128 KB | Not specified | 0.17 s |
| UART bridge | 2 Mbaud; zero packet loss alongside wireless SWD | 4 Mbaud |

**Local comparison (2026-12-20, F103C8, 24 MHz)**: With a depth-four USB pipeline on radio, the raw 32-channel test measured 199,727 points/s with zero drops. Three-second runs of the packaged Haltd build recorded 61,371 samples/s on one channel, 188,845 points/s on 32 and 169,637 points/s on 64 at a requested 2.5 kHz (skip/miss/lost all zero on 64). Separate wired Haltd runs measured 60,770 samples/s, 89,036 and 79,969 points/s respectively. Buffered data can skew short windows; figures above the requested rate are not sustained rates.

**Acceptance**: A 6.25 kHz request caps 32 channels at 200,000 points/s. Also test 150 µs for the wired 213,000 target. Use 400 µs for 64 channels. Count valid values against probe timestamps after warm-up, run 60 s × 3, drain the tail, and report skips, drops, missing values, errors and backlog separately. Do not substitute scatter Watch reads for block throughput or an incremental flash skip for a full download. The 2 MHz and 12 MHz runs in §§2–3 are not 24 MHz acceptance data.

### Upstream changes, not a Haltd feature list

- **ESP**: RMLINK-S3 adds eight slots, online scanning, signal display and ~30 ms switching. It distinguishes a USB host from a power-only remote. Tap to switch, hold 3 s to pair or clear; eight RGB LEDs show state. S3 dev boards gain interoperable point-to-point firmware, JTAG, nRESET and UART. The web flasher offers nine images. Wi-Fi firmware bridges UART on TCP 3242; single-board Wi-Fi is optional on RMLINK-S3.
- **CH32 / F103**: wdap, v305 and LinkW gain JTAG and wired/wireless UART. LinkW uses +7 dBm and faster pipelined forwarding. The F103 ST-Link V2 family uses the shared core at 64K/128K × 72/96 MHz; 128K@96 MHz reaches 2 kHz with zero skipped ticks.
- **Host**: Eight-slot GUI, `radio` / `uart` / `diag`, cross-platform `xrdap-ffi` and target-free management of radio, Wi-Fi and sharing. v0.7.1 fixes panel access with empty slots or no target, reconnect after switching, busy scans with a target attached, and pairing logs.
- **Reliability**: Orthogonal channel scanning and interference avoidance; fixes for USB desynchronization on aborted radio debugging, lost settings on role changes or concurrent UART, and ESP32-S2 native USB initialization. Haltd retains exclusive ownership and does not automatically pair or switch slots.
