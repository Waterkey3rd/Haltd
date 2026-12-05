# Haltd Data Channel Protocol (`WS` + `HTTP /api/rpc`)

The Haltd daemon listens on `127.0.0.1:47110` (configurable via `--port`) and exposes both a low-latency WebSocket stream and a stateless HTTP JSON-RPC endpoint for IDE views, CLI forwarding, and automation scripts.

## Endpoints & Origin Policy

| Endpoint | Transport | Purpose |
|---|---|---|
| `ws://127.0.0.1:47110/ws` | WebSocket | JSON-RPC 2.0 requests + pushed binary sample/RTT/event frames + binary `timeline.query` replies |
| `http://127.0.0.1:47110/api/rpc` | HTTP `POST` | Stateless JSON-RPC 2.0 dispatch (returns `400 Bad Request` on invalid JSON; rejects binary-only replies such as `timeline.query` with `-32000`) |
| `http://127.0.0.1:47110/api/export.csv` | HTTP `GET` | Direct CSV export from TSDB window or `.hlrec` recording |
| `http://127.0.0.1:47110/api/recording.hlrec` | HTTP `GET` | Download current or specified `.hlrec` recording |
| `http://127.0.0.1:47110/timeline`, `/rtt` | HTTP `GET` | Embedded Web UI pages |

**Origin check (`crates/server/src/http.rs`)**:
- Native CLI/Python clients that omit the `Origin` header are allowed.
- Browser requests are allowed only when `Origin` starts with `http://127.0.0.1` or `http://localhost` (with optional port). Any other `Origin` receives `403 Forbidden`.

---

## JSON-RPC 2.0 Envelope

Request:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "eval.read",
  "params": { "target": "g_state.speed", "count": 1, "width": 4 }
}
```

Success response (`200 OK` on `/api/rpc`):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": { ... }
}
```

Error response:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "error": {
    "code": -32000,
    "message": "...",
    "data": { "code": "...", "message": "...", "causes": [], "actions": [] }
  }
}
```

Standard error codes (`crates/server/src/rpc.rs` / `http.rs`):
- `-32700`: Invalid JSON body
- `-32601`: Method not found
- `-32602`: Invalid parameters
- `-32000`: Server / target / diagnostic error (includes HTTP `timeline.query` binary-only rejection)

---

## JSON-RPC Methods

### Session & Diagnostics
- `session.status` `{}` — returns backend state, `nowNs`, recording stats, `lastRecordingPath`, and whether an active DAP `controller` holds run-control.
- `session.stats` `{ "includeCalls"?: bool }` — sampler throughput, HSS utilization, and optional detailed probe call stats.
- `session.fault` `{}` *(0.8.6)* — reads Cortex-M fault registers (`CFSR`, `HFSR`, `MMFAR`, `BFAR`, `AFSR`, stacked frame) via the active DAP controller.

### Symbols
- `symbols.complete` `{ "query"?: string, "limit"?: number }` — prefixes matching ELF globals (`{ items: [{ name, type, address }] }`).
- `symbols.resolve` `{ "candidates": string[] }` — returns `{ resolved, matched, address, type }` for the first matching candidate.

### Live Watch
- `watch.list` `{}` — list current watch entries.
- `watch.add` `{ "expr": string, "rateHz"?: number }` — add watch root (`WatchInfo`).
- `watch.modify` `{ "id": number, "expr": string }` — replace expression.
- `watch.remove` `{ "id": number }` — remove watch entry.
- `watch.expand` `{ "id": number }` / `watch.collapse` `{ "id": number }` — expand/collapse child members.
- `watch.setRate` `{ "id": number, "rateHz": number }` — set per-node polling rate (`0–20` Hz).
- `watch.write` `{ "id": number, "value": string }` — write scalar watch value to target memory.

### Direct Memory / Expression Evaluation *(0.8.6)*
- `eval.read` `{ "target": string, "count"?: number, "width"?: 1|2|4 }` — evaluates an ELF expression, pointer cast (`*(T*)0x...`), or hex address without modifying Live Watch.
- `eval.write` `{ "target": string, "value": string, "width"?: 1|2|4 }` — writes a scalar value or hex integer to an ELF expression or hex address.

### Timeline, Presets & Recording
- `timeline.list` `{}` — active scalar & RTT plot series (`{ series }`).
- `timeline.add` `{ "expr": string, "mode"?: "auto"|"hss"|"poll", "group"?: string, "color"?: string, "priority"?: number }` OR `{ "rttSignal": string, "group"?: string }`.
- `timeline.remove` `{ "seriesId": number }` / `timeline.clear` `{}`.
- `timeline.update` `{ "seriesId": number, "group"?: string, "color"?: string }`.
- `timeline.applyBatch` `{ "replace"?: bool, "rateHz"?: number, "signals": [{ "kind": "expr"|"rtt", "expr": string, "mode"?: string, "group"?: string, "color"?: string }] }`.
- `timeline.rate` `{}` / `timeline.setRate` `{ "rateHz": number }`.
- `timeline.subscribe` `{ "seriesIds": number[], "replace"?: bool }` / `timeline.unsubscribe` `{ "seriesIds": number[] }` — WebSocket only: streams `KIND_SAMPLES` frames and `KIND_EVENT` notifications.
- `timeline.query` `{ "seriesIds": number[], "t0": i64, "t1": i64, "widthPx": number, "ifChangedSince"?: u32, "maxRawPoints"?: number }` — **WebSocket only** (numeric `id` required; returns binary `KIND_QUERY`, `KIND_QUERY_RAW`, or `KIND_QUERY_UNCHANGED`).
- `events.query` `{ "t0"?: i64, "t1"?: i64 }` — query halted/resumed/reset/reload/sampling/fault events (`ns`).
- `timeline.presets.list` `{}`, `timeline.presets.save` `{ "preset": TimelinePreset, "overwriteName"?: string }`, `timeline.presets.delete` `{ "name": string }`, `timeline.presets.rename` `{ "from": string, "to": string }`, `timeline.presets.setActive` `{ "name": string | null }`.
- `record.start` `{ "path"?: string }` / `record.stop` `{}` / `record.export` `{ "format": "csv", "seriesIds": number[], "t0"?: i64, "t1"?: i64, "zoh"?: bool, "relativeTime"?: bool, "fromRecording"?: bool, "hlrecPath"?: string, "seriesNames"?: string[], "path"?: string }` / `record.saveHlrec` `{ "path"?: string }`.

### RTT
- `rtt.status` `{}`, `rtt.channels` `{}`, `rtt.signals` `{}`.
- `rtt.subscribe` `{ "ch": number }` / `rtt.unsubscribe` `{ "ch": number }` — WebSocket binary `KIND_RTT` streaming.
- `rtt.read` `{ "ch": number, "cursor"?: u64, "fromTail"?: bool }` *(0.8.6)* — stateless poll returning `{ data, base64, cursor }`.
- `rtt.write` `{ "ch": number, "data": string }` — write UTF-8 text to down-channel `ch`.

### Target Run Control (Requires Active DAP Controller)
- `target.halt` `{}` — pause the core.
- `target.go` `{}` — resume execution.
- `target.reset` `{ "halt"?: bool }` *(0.8.6)* — reset target (`halt: true` stays stopped at entry; default `false` runs).
- `flash.reload` `{ "elf"?: string }` — flash & reload firmware through active session.

---

## WebSocket Binary Frames

All multi-byte fields are **little-endian**. `VERSION = 1`.

| `kind` (byte 0) | Name | Origin | Payload Layout (after `[u8 kind, u8 ver=1]`) |
|---|---|---|---|
| `1` | `KIND_SAMPLES` | `ws.rs` | `u16 blocks`; per block: `u32 series_id`, `u32 count`, `i64 first_t_ns`, `u32 dt_or_0 (=0)`, `i64 t_ns[count]`, `f64 values[count]` |
| `2` | `KIND_RTT` | `ws.rs` | `u8 count (=1)`, `u8 reserved (=0)`, `u8 channel`, `u32 len`, `u8 bytes[len]` |
| `3` | `KIND_EVENT` | `ws.rs` | `u16 count (=1)`, `i64 t_ns`, `u16 event_kind (1=Halted,2=Resumed,3=Reset,4=Reload,5=SamplingChanged,6=Fault)`, `u16 json_len`, `u8 detail_json[json_len]` |
| `4` | `KIND_QUERY` | `rpc.rs` | `u16 n_series`, `u32 request_id`, `u32 width`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`; per series: `u32 id`, `u32 reserved`, `f64 min[width]`, `f64 max[width]` |
| `5` | `KIND_QUERY_RAW` | `rpc.rs` | `u16 n_series`, `u32 request_id`, `u32 n_pts`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`, `f64 times_sec[n_pts]`; per series: `u32 id`, `u32 has_data (0|1)`, `f64 values[has_data ? n_pts : 0]` |
| `6` | `KIND_QUERY_UNCHANGED` | `rpc.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 revision`, `u32 reserved (=0)` |

Text messages on `/ws` outside request replies include `{"type":"watch","values":[...]}` push notifications for Live Watch updates.

---

## Stdlib Python Example (`POST /api/rpc`)

```python
import json
import urllib.request

def rpc(method: str, params: dict | None = None, port: int = 47110) -> dict:
    payload = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params or {},
    }).encode("utf-8")
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/api/rpc",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        body = json.loads(resp.read().decode("utf-8"))
    if "error" in body:
        raise RuntimeError(f"RPC {method} failed: {body['error']}")
    return body["result"]

if __name__ == "__main__":
    print(json.dumps(rpc("eval.read", {"target": "uwTick"}), indent=2))
```
