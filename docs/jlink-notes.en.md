# Measured J-Link Behaviors & Caveats

> [中文](jlink-notes.md) | **English**

While developing and hardware-testing `Haltd`, we observed several undocumented or counter-intuitive behaviors in SEGGER J-Link probes and the official J-Link DLL. This note summarizes those findings both to explain `Haltd`'s internal design choices and to help developers test or extend support for other probe and MCU models.

> Measurements below were primarily collected on **J-Link V9 (firmware 2021-05-07 / DLL V8.96–V9.80)** against **STM32F103C8**, **STM32G4**, and **STM32H723**. Newer hardware revisions (V10/V11/PLUS/PRO/OB) may have higher throughput and different limits.

---

## 1. SWD Clocks Use Discrete Dividers

- On J-Link V9, the SWD interface clock is quantized to **`12 MHz / n`** (e.g., `12 MHz`, `6 MHz`, `4 MHz`, `3 MHz`, ...).
- When a non-exact frequency (such as `8 MHz` or `15 MHz`) is requested, the DLL silently rounds down to a supported step; `Haltd` displays the actual clock rate reported by J-Link in its status bar and diagnostics.

---

## 2. HSS (High-Speed Sampling) Limits & Actual Behavior

### Measured Limits (J-Link V9)

- `GetCaps` reports `MaxBlocks = 10` and `MaxFreq = 1000 Hz`.
- Each HSS record consists of a **`4-byte header + concatenated block payloads`** (`flags=0` puts a sequence number in the header; `flags=1` puts a microsecond timestamp).
- At 4 MHz SWD, the per-frame bandwidth budget is approximately `bytes + 8 × blocks ≤ 150` (scaling proportionally with SWD frequency and sampling period); maximum continuous read throughput is roughly `225 KB/s`.
- Nearby variables separated by at most `32 bytes` are merged into one contiguous block to save header overhead.

### Key Finding: Over-Budget Throttles Silently Instead of Dropping or Erroring

- When requested HSS byte counts or block counts exceed probe throughput, **the J-Link DLL neither returns an error nor reports dropped samples—it silently stretches the actual sampling period**.
- Accordingly, `Haltd`'s sampling planner evaluates the bandwidth budget before starting: signals that fit use HSS, while overflow signals are automatically demoted to polling (`poll`) so they do not slow down the HSS group.

### HSS Timestamp Quirks

- The microsecond timestamp attached to HSS records **freezes while the CPU core is halted** and resumes counting once execution continues.
- Measured probe local clocks exhibit roughly `+0.37%` rate drift against the host monotonic clock, and USB bulk transfer delivery jitters between `0` and `11 ms`.
- `Haltd` detects empty-read windows (~100 ms with no data indicates a halt/re-anchor), tracks a sliding minimum offset, and applies a measured `3 ms` delivery-delay offset to align HSS timestamps cleanly onto the host timeline.

---

## 3. Data Watchpoints & `JLINKARM_SetWP` Side Effects

- **Critical hardware caveat**: after calling `JLINKARM_SetWP`, the J-Link DLL rewrites Cortex-M `DEMCR` to keep only `TRCENA` on every `go` (including after reset), **silently clearing `VC_HARDERR` / `VC_BUSERR` / `VC_MEMERR` / `VC_STATERR` exception vector-catch bits**.
- This disables HardFault/BusFault interception silently; even re-writing `DEMCR` after `go` leaves an ~`1 ms` race window where an immediate fault is missed.
- For this reason, `Haltd` **does not call `JLINKARM_SetWP`**; instead it programs the CoreSight DWT comparator registers (`DWT_COMP` / `DWT_MASK` / `DWT_FUNCTION`) directly.
  - Watched sizes must be a power of two and naturally aligned (a Cortex-M DWT hardware constraint).
  - Reading `DWT_FUNCTION.MATCHED` clears the sticky match bit, so hit detection is latched and cached on read.

---

## 4. Flash Breakpoints & Erase Timing

- J-Link APIs to set or clear flash breakpoints return almost instantaneously (a few microseconds), but **the J-Link DLL defers actual flash erase/program operations until the next `go`** (observed `go` latency with pending flash-breakpoint changes is ~`180+ ms`).
- Before Build & Reload (`F6`), `Haltd` clears all active breakpoints so leftover software breakpoint instructions in flash do not confuse sector diffing.
- When programming ELFs, J-Link may skip alignment gaps between sections (such as `.isr_vector` and `.text`), leaving erased `0xFF` bytes intact.

---

## 5. RTT & HSS Coexistence

- **Stale state across resets**: when restarting RTT after a target reset, the J-Link DLL may still report the previous channel count, ignore a new control-block address passed to a second `START` call, and skip validating the `_SEGGER_RTT` magic header.
  - `Haltd` clears the old `_SEGGER_RTT` magic in RAM upon reset and explicitly passes the address via `JLINK_RTTERMINAL_CMD_SETADDR` (`SetRTTAddr`) before polling after firmware re-initialization.
- **Full-RAM scanning starves HSS**: when RTT is not configured, `Haltd` avoids background full-RAM scanning for `_SEGGER_RTT`, which would saturate SWD bandwidth and stall HSS.
- **Concurrent HSS + RTT**: both share the same SWD bus; heavy RTT traffic competes with HSS slots, while moderate RTT output allows 1 kHz HSS and continuous RTT logging with zero drops.

---

## 6. Thread Safety, Bus Faults & Windows Path Encoding

- **DLL threading model**: the J-Link DLL is not thread-safe; every call must run serialized on a single thread. `Haltd` routes all probe calls through a single-threaded `ProbeActor` with a 5-level priority queue so high-rate runtime polling never starves stepping, halts, or breakpoints. Only one process may hold a given probe at once.
- **Reading unmapped peripheral addresses**: on STM32F103C8, reading a non-existent peripheral address returns a read error without wedging the SWD bus (rendered in UI as `<unreadable>`).
- **Windows DLL path encoding**: `JLink_x64.dll` file-path APIs (such as `JLINK_DownloadFile`) do not accept UTF-8 on Windows and return `-268` on non-ASCII UTF-8 paths. On Windows, `Haltd` converts paths to the system ANSI codepage (`CP_ACP`) and rejects paths containing unrepresentable characters with a clear diagnostic.

---

## 7. Hardware Benchmarking (`jlbench`)

Due to limited hardware on hand, direct verification currently covers **J-Link V9 + STM32F103C8 / STM32G4 / STM32H723**. The repository includes an independent benchmark binary `jlbench` (`bins/jlbench/`) to measure your own probe and MCU (SWD clock steps, memory read latency, HSS throughput limits, flash breakpoint latency, etc.):

```bash
# Safe read-only benchmark (never halts core or writes flash)
cargo run --release -p jlbench -- --device <YOUR_DEVICE>

# Full benchmark (includes halt, step, and flash-breakpoint timing)
cargo run --release -p jlbench -- --device <YOUR_DEVICE> --allow-halt --allow-flash --elf <firmware.elf>
```

If you have other STM32 families (such as STM32H74x/H75x, F4, L4, U5) or newer J-Link probes (V10/V11/V12/PRO), benchmark reports or PRs adding `devices/*.yaml` profiles are very welcome!
