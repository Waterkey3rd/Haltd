# Haltd v2 Kernel

[中文](architecture.md) · [Module design](DESIGN.en.md) · [Extension case studies](extension-cases.md)

Haltd separates debug control, live acquisition, recording, and analysis. Editors, WebUI, and the CLI share one daemon. The daemon can also serve symbol queries, ingest external streams, and replay Runs with no probe attached.

## Four objects

| Object | Responsibility |
|---|---|
| Plan | Signals, sampling modes and rates, windows, clock quality, bandwidth, and storage. Admission reports the actual plan and any fallback so the caller can decide whether to start. |
| Session | Device, firmware, controller, and generation. The debug session handles breakpoints, stepping, stop snapshots, and reload. |
| Run | Explicit acquisition and its evidence. A detached Run can keep the probe after DAP disconnects. Sealed records are read-only. |
| View | A query context opened by `viewId`. Each view selects its source, range, and alignment. Different clients can inspect live and recorded data concurrently. |

## Design constraints

1. **Centralized hardware arbitration.** The daemon uses [ControlBroker](../crates/session/src/broker.rs) for admission and operation state and [ProbeActor](../crates/probe-api/src/actor.rs) to serialize driver calls. Session, firmware, or grant changes require rechecking requests and late results. Long operations have a transaction boundary and a cancellation path. Uncertain hardware state enters recovery. Standalone CLI commands use their own probe connection and follow the command's forwarding or busy rules if a daemon already owns the target.
2. **Bounded acquisition.** Admit the workload before allocating read and storage capacity. Recording, subscriptions, and analysis have bounded queues or independent cursors. Slow consumers skip independently. Count acquisition gaps, recorder loss, subscriber skips, and late analysis separately. Use the [performance guide](performance.md) to measure overhead and responsiveness.
3. **Raw evidence and derived results.** The [RunEngine](../crates/run/src/engine.rs) preserves source, order, clock, and gaps, including the distinction between zero, missing, and invalid data. Sealed HLREC v3 segments are immutable. Indexes and derived results are rebuildable. External raw sources can be recorded, while operator outputs stay in the derived layer.
4. **Explicit extension contracts.** The engine owns execution and hardware state. Decoders receive bounded host-provided bytes, operators derive output from read-only inputs, and tools use authorized transactions. UI extensions register surfaces and actions and reuse the host connection. Built-in privileges come from the host. External privileges follow the role, trust state, and host allowance.
5. **One set of rules across adapters.** `contracts` provides domain identities and semantics, `protocol` owns the wire contract, and `session` handles hardware admission. Offline `run` and `operator` are independent of probes, sessions, and the server. DAP, RPC, CLI, and UI share business rules. The engine currently supports Cortex-M and uses architecture-neutral representations at the general data boundaries.
