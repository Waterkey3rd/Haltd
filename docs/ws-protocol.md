# Haltd 数据通道协议（`WS` + `HTTP /api/rpc`）

> **中文** | [English](ws-protocol.en.md)

Haltd 守护进程默认监听 `127.0.0.1:47110`（可通过 `--port` 修改），同时暴露低延迟 WebSocket 实时数据通道与无状态 HTTP JSON-RPC 接口，供 IDE 面板、CLI 透明转发与自动化脚本调用。

所有二进制协议区分码、CLI 退出码映射与共享 JSON-RPC DTO 均以 [`crates/protocol`](../crates/protocol/src/lib.rs)（`haltd-protocol`）作为唯一真相源（SSOT），TypeScript 协议定义集中在 [`webui/src/protocol.ts`](../webui/src/protocol.ts) 并由 [`vscode-ext/src/shared/protocol.ts`](../vscode-ext/src/shared/protocol.ts) 重导出。

## 端点与 Origin 校验策略

| 端点 | 传输方式 | 用途 |
|---|---|---|
| `ws://127.0.0.1:47110/ws` | WebSocket | JSON-RPC 2.0 请求 + 服务端推送的采样/RTT/事件二进制帧 + `timeline.query` 二进制响应 |
| `http://127.0.0.1:47110/api/rpc` | HTTP `POST` | 无状态 JSON-RPC 2.0 分发（非法 JSON 返回 `400 Bad Request`；`timeline.query` 等纯二进制响应方法在此返回 `-32000`） |
| `http://127.0.0.1:47110/api/export.csv` | HTTP `GET` | 从内存 TSDB 窗口或 `.hlrec` 录制文件直接导出 CSV |
| `http://127.0.0.1:47110/api/recording.hlrec` | HTTP `GET` | 下载当前或指定的 `.hlrec` 录制文件 |
| `http://127.0.0.1:47110/timeline`、`/rtt`、`/watch`、`/info` | HTTP `GET` | 守护进程内嵌 Web UI 页面（时间轴、RTT、Live Watch、工程与内存信息） |

**Origin 校验规则（`crates/server/src/http.rs`）**：
- 不带 `Origin` 请求头的原生 CLI / Python 客户端直接放行。
- 浏览器请求仅允许 `Origin` 以 `http://127.0.0.1` 或 `http://localhost`（可带端口）开头；其余来源一律返回 `403 Forbidden`。

---

## JSON-RPC 2.0 信封格式

请求：

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "eval.read",
  "params": { "target": "g_state.speed", "count": 1, "width": 4 }
}
```

成功响应（`/api/rpc` 返回 `200 OK`）：

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": { ... }
}
```

错误响应：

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

标准错误码（`crates/server/src/rpc.rs` / `http.rs`）：
- `-32700`：JSON 请求体语法错误
- `-32601`：未知方法
- `-32602`：参数无效
- `-32000`：服务端 / 目标板 / 结构化诊断错误（包含通过 HTTP 调用 `timeline.query` 的拒绝提示）

---

## JSON-RPC 方法清单

### 会话、工程发现与诊断
- `session.status` `{}` — 返回后端状态（`connected`、`nowNs`、`recordingInfo`、`lastRecordingPath`、`rolling`、`currentSource`、`playback`，以及当前是否有活跃 DAP `controller` 持有运行控制权）。
- `session.stats` `{ "includeCalls"?: bool }` — 返回采样吞吐率、HSS 带宽占比及可选的详细探针调用统计。
- `session.fault` `{}` — 通过活跃控制器读取 Cortex-M 异常寄存器（`CFSR`、`HFSR`、`MMFAR`、`BFAR`、`AFSR` 与异常压栈帧）。
- `project.discover` `{ "dir"?: string, "workspace"?: string }` — 从 `.haltd/project.yaml` + `.haltd/local.yaml`（并回退探测 CMake / Makefile / `.ioc`，完全解耦 `.vscode/`）解析 `device`、`family`、`interface`、`speedKhz`、`probeKind`、`probeSelector`、`serial`（`string | null`）、`dll`、`elf`、`elfMtimeMs`、`buildCommand`、`projectYaml`、`localYaml`、`configSource`、`flash`、`runToMain`、`maskInterruptsOnStep`、`vectorCatch`、`freezeOnHalt`、`activePreset`、`discoveredElfs` 与逐字段 `provenance`。
- `project.patch` `{ "dir"?: string, "workspace"?: string, "project"?: object, "local"?: object }` — 保注释局部修改 `.haltd/project.yaml` 与 `.haltd/local.yaml`（返回修改前后文件路径与变更摘要，供 Info 面板与 `haltd project set` 复用）。
- `svd.resolve` `{ "device": string, "configured"?: string, "manufacturer"?: string, "mirror"?: string }` — 按配置路径 → 本地缓存 `<cache_root>/svd/files/` → 本机 ST/Ozone 目录顺序解析 SVD，并返回官方候选下载地址列表。
- `svd.fetch` `{ "device": string, "manufacturer"?: string, "mirror"?: string, "force"?: bool }` — 从官方仓库下载、校验 XML 并缓存 CMSIS-SVD 文件。
- `paths.info` `{}` — 返回主机缓存路径信息（`{ cacheRoot, serveLog, recordingsDir }`）。
- `probe.list` `{ "includeLan"?: bool, "timeoutMs"?: number }` — 被动枚举可用探针，返回 `{ probes, warnings? }`。默认 `includeLan: false`（零局域网流量）；显式传入 `includeLan: true` 时通过 mDNS 扫描 XR-DAP，`timeoutMs` 范围 `200..=5000`（默认 `1500`）。
- `probe.select` `{ "dir"?: string, "workspace"?: string, "kind": "auto"|"jlink"|"probe-rs"|"xrdap", "selector"?: string, "dryRun"?: bool, "expectedHash"?: string }` — 校验探针类型与选择器（含 XR-DAP `usb:`/`serial:`/`mdns:`/`tcp:` 校验）并保注释写入 `.haltd/local.yaml`（支持 `dryRun` 预览与 `expectedHash` 乐观锁）。
- `devices.list` `{ "filter"?: string, "dll"?: string }` — 无需连接探针。合并 probe-rs 内置描述与可用的 J-Link DLL 目录，按不区分大小写的型号名去重。返回 `{ devices: [{ name, core, manufacturer, flashSize, ramSize, family, sources, matchedPackage? }] }`。同名时保留 DLL 拼写，容量来自 Registry。`sources` 表示目录来源，不代表调试或烧录能力。按包型命中时 `matchedPackage` 为匹配的包型模板。
- `target.describe` `{ "device": string, "family"?: string }` — 无需连接探针。严格解析单个器件，返回 `{ ok, name, familyName, manufacturer, core, source, flashSize, ramSize, memoryRegions, flashAlgorithms, overlay }`（含 `postConnect` 与 `freeze` 外设寄存器地址/位）。

### 符号表（在线目标或离线 ELF）
- `symbols.complete` `{ "query"?: string, "limit"?: number, "elf"?: string, "workspace"?: string }` — 前缀补全 ELF 全局符号（`{ items: [{ name, type, address }] }`）；传入 `elf` 或 `workspace` 时可通过磁盘缓存 `SymbolDb` 离线使用。
- `symbols.resolve` `{ "candidates": string[], "elf"?: string, "workspace"?: string }` — 按候选列表优先级解析第一个命中符号，返回 `{ resolved, matched, address, type }`（支持离线 ELF）。
- `symbols.inspect` `{ "expr": string, "depth"?: number, "maxChildren"?: number, "visualizers"?: string[], "elf"?: string, "workspace"?: string }` — 使用内置与工程级 Lua 美化规则离线展开类型树与可绘制叶子信号（`{ ok, elf, node, leaves }`）。
- `symbols.list` `{ "filter"?: string, "limit"?: number, "elf"?: string, "workspace"?: string }` — 列举 ELF 全局与静态符号（`{ ok, elf, items }`）。
- `symbols.sizes` `{ "top"?: number, "elf"?: string, "workspace"?: string }` — 统计 Flash / RAM 占用及最大的全局变量与函数（`{ ok, elf, flashBytes, ramBytes, sections, largestGlobals, largestFunctions }`）。
- `symbols.memoryMap` `{ "elf"?: string, "workspace"?: string, "device"?: string, "maxSymbols"?: number }` — 基于 ELF `PT_LOAD`（`.data` 同时计入 Flash LMA 与 RAM VMA）与 DWARF 编译单元返回 `{ ok, elf, device, flashBytes, ramBytes, regions, sections, symbols }`。

### Live Watch
- `watch.list` `{}` — 列出当前全部监视条目。
- `watch.add` `{ "expr": string, "rateHz"?: number }` — 添加监视根表达式（返回 `WatchInfo`）。
- `watch.modify` `{ "id": number, "expr": string }` — 原位修改监视表达式。
- `watch.remove` `{ "id": number }` — 移除监视条目。
- `watch.expand` `{ "id": number }` / `watch.collapse` `{ "id": number }` — 展开/折叠结构体或数组子节点。
- `watch.setRate` `{ "id": number, "rateHz": number }` — 设置单节点轮询频率（`0–20` Hz）。
- `watch.write` `{ "id": number, "value": string }` — 向目标板内存写入标量监视值。

### 直接内存与表达式求值
- `eval.read` `{ "target": string, "count"?: number, "width"?: 1|2|4 }` — 直接读取并求值 ELF 表达式、指针强转（`*(T*)0x...`）或十六进制地址，不修改 Live Watch。
- `eval.readBatch` `{ "items": [{ "target": string, "count"?: number, "width"?: 1|2|4 }] }` — 批量读取 1..=256 个目标；纯十六进制地址条目合并进单次探针 Actor 任务读取（`{ items }`）。
- `eval.write` `{ "target": string, "value": string, "width"?: 1|2|4 }` — 向 ELF 表达式或十六进制地址写入标量或十六进制整数。
- `eval.truthy` `{ "expr": string }` — 通过 `SymbolDb::evaluate_number_virtual` 对 C/C++ 条件表达式做布尔真值求值（`{ ok, expr, value }`）。
- `visualizers.reload` `{ "files"?: string[] }` — 热重载活跃 daemon 上的 `.haltd/visualizers.lua` 及额外指定的 Lua 文件（`{ reloaded }`）。

### Timeline、预设与录制
- `timeline.list` `{}` — 列举当前活动标量与 RTT 绘图通道（`{ source, series }`）；打开离线回放会话时自动透明读取 `PlaybackSession`。
- `timeline.add` `{ "expr": string, "mode"?: "auto"|"hss"|"hw"|"probe-timed"|"poll", "group"?: string, "color"?: string, "priority"?: number }`（其中 `actualMode` 可能返回 `"hss"`、`"probe-timed"`、`"poll"`、`"rtt"`、`"off"`、`"none"` 或 `"playback"`）或 `{ "rttSignal": string, "group"?: string }`。
- `timeline.remove` `{ "seriesId": number }` / `timeline.clear` `{}`。
- `timeline.update` `{ "seriesId": number, "group"?: string, "color"?: string }`。
- `timeline.applyBatch` `{ "replace"?: bool, "rateHz"?: number, "signals": [{ "kind": "expr"|"rtt", "expr": string, "mode"?: string, "group"?: string, "color"?: string }] }`。
- `timeline.rate` `{}` / `timeline.setRate` `{ "rateHz": number }`。
- `timeline.subscribe` `{ "seriesIds": number[], "replace"?: bool }` / `timeline.unsubscribe` `{ "seriesIds": number[] }` — 仅限 WebSocket：实时推送 `KIND_SAMPLES` 与 `KIND_EVENT` 二进制帧。
- `timeline.query` `{ "seriesIds": number[], "t0": i64, "t1": i64, "widthPx": number, "ifChangedSince"?: u32, "maxRawPoints"?: number }` — **仅限 WebSocket**（需传数字 `id`；返回二进制 `KIND_QUERY`、`KIND_QUERY_RAW` 或 `KIND_QUERY_UNCHANGED`）；打开离线回放时无缝服务 `PlaybackSession`。
- `timeline.stats` `{ "seriesIds": number[], "t0": i64, "t1": i64 }` — O(log N) 精确区间统计（`count`, `min`, `max`, `mean`, `rms`, `std`, `p2p`, `maxAbsDv`, `maxDtUs`, `hasNan`, `crossesHalt`, `nonuniformWarning`），实时与离线回放通用。
- `timeline.search` `{ "seriesId": number, "t0": i64, "t1": i64, "predicate": { "kind": "valueIn"|"valueOut"|"bitMask"|"absDeltaGt"|"gapGtUs", ... }, "direction"?: "forward"|"backward", "limit"?: number, "cursorNs"?: i64 }` — 基于 `.hlidx` 64 字节摘要块的 Zone Map 剪枝检索，支持游标分页与已扫比例进度汇报。
- `analysis.spectrum` `{ "seriesId": number, "t0": i64, "t1": i64, "n"?: number, "window"?: "hann"|"flattop"|"blackman-harris"|"rect", "average"?: bool, "format"?: "binary"|"json", "includeBins"?: bool }` — 后端实数 Radix-2 FFT + 均匀重采样 + Welch 平均 + 谐波与 THD 提取（WS 默认返回严格 8 字节对齐的 `KIND_SPECTRUM` 二进制帧，`format: "json"` 或 HTTP `/api/rpc` 返回 JSON）。
- `events.query` `{ "t0"?: i64, "t1"?: i64 }` — 查询停机/恢复/复位/重载/降频/Fault/断连事件（纳秒时间戳）；离线回放时透明返回回放录制内的事件。
- `timeline.presets.list` `{ "workspace"?: string }`、`timeline.presets.save` `{ "workspace"?: string, "preset": TimelinePreset, "overwriteName"?: string }`、`timeline.presets.delete` `{ "workspace"?: string, "name": string }`、`timeline.presets.rename` `{ "workspace"?: string, "from": string, "to": string }`、`timeline.presets.setActive` `{ "workspace"?: string, "name": string | null }`、`timeline.presets.appendSignals` `{ "workspace"?: string, "exprs": string[] }`、`timeline.presets.removeSignal` `{ "workspace"?: string, "expr": string }`。
- `record.status` `{ "workspace"?: string }`（含 `rolling`、`currentSource`、`playback`） / `record.start` `{ "workspace"?: string, "path"?: string, "preRollSecs"?: number }` / `record.stop` `{}` / `record.export` `{ "format": "csv", "seriesIds": number[], "t0"?: i64, "t1"?: i64, "zoh"?: bool, "relativeTime"?: bool, "fromRecording"?: bool, "hlrecPath"?: string, "seriesNames"?: string[], "path"?: string }` / `record.saveHlrec` `{ "path"?: string }`。
- `record.list` `{ "workspace"?: string }` — 列出当前工程的 `rolling` 滚动缓存与 `saved/*.hlrec` 录制列表（`{ dir, recordings }`）。
- `record.open` `{ "workspace"?: string, "target": string }` / `record.close` `{}` — 将指定 `.hlrec` 或 `rolling` 载入 `PlaybackSession` 进行离线回放（或关闭回放恢复 `live` 视图）。
- `record.saveRolling` `{ "workspace"?: string, "lastSecs"?: number, "t0"?: i64, "t1"?: i64, "path"?: string }` — 将 5 分钟滚动磁盘缓存（支持按最近秒数或时间区间切片）固化为独立 `.hlrec` 文件。
- `record.delete` `{ "workspace"?: string, "id": string }` — 删除 `"rolling"` 缓存或 `saved/` 下指定的 `.hlrec` 文件。

### RTT
- `rtt.status` `{}`、`rtt.channels` `{}`、`rtt.signals` `{}`。
- `rtt.subscribe` `{ "ch": number }` / `rtt.unsubscribe` `{ "ch": number }` — WebSocket 二进制 `KIND_RTT` 流式订阅。
- `rtt.read` `{ "ch": number, "cursor"?: u64, "fromTail"?: bool }` — 无状态增量拉取，返回 `{ data, base64, cursor }`。
- `rtt.write` `{ "ch": number, "data": string }` — 向目标下行通道 `ch` 发送 UTF-8 文本。

### 目标控制与断点快照
- `target.halt` `{}` — 暂停内核。
- `target.go` `{}` — 恢复运行。
- `target.reset` `{ "halt"?: bool }` — 复位目标（`halt: true` 停在复位入口，默认 `false` 复位后直接运行）。
- `target.tasks` `{ "halt"?: bool, "backtrace"?: bool }` — 读取 FreeRTOS 任务列表及可选每任务调用栈回溯（`{ ok, kernelTaskCount, tasks }`）。
- `target.breakAt` `{ "target": string, "timeoutMs"?: number, "locals"?: bool, "backtrace"?: bool, "resume"?: bool }` — 下发临时硬件断点（函数名或 `file:line`），等待最多 `timeoutMs`（超时返回 `E_TIMEOUT`）并采集寄存器、局部变量与调用栈。
- `flash.reload` `{ "elf"?: string, "halt"?: boolean }` — 通过活跃会话重新烧录并重载固件。 halt=true 时保持复位后停机，不先运行再暂停。

---

## WebSocket 二进制帧格式

所有多字节整数字段与浮点数均采用 **小端序（little-endian）**，`VERSION = 2`。

| `kind`（第 0 字节） | 名称 | 来源 | 负载布局（紧随 `[u8 kind, u8 ver=2]` 之后） |
|---|---|---|---|
| `1` | `KIND_SAMPLES` | `ws.rs` | `u16 blocks`, `u32 reserved (=0)`（帧头共 8 B 对齐）；每块：`u32 series_id`, `u32 count`, `i64 first_t_ns`, `u32 dt_or_0 (=0)`, `u32 reserved (=0)`（块头 24 B 对齐）, `i64 t_ns[count]`, `f64 values[count]` |
| `2` | `KIND_RTT` | `ws.rs` | `u8 count (=1)`, `u8 reserved (=0)`, `u8 channel`, `u32 len`, `u8 bytes[len]` |
| `3` | `KIND_EVENT` | `ws.rs` | `u16 count (=1)`, `i64 t_ns`, `u16 event_kind (1=Halted,2=Resumed,3=Reset,4=Reload,5=SamplingChanged,6=Fault,7=Disconnected)`, `u16 json_len`, `u8 detail_json[json_len]` |
| `4` | `KIND_QUERY` | `rpc.rs` | `u16 n_series`, `u32 request_id`, `u32 width`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`；每通道：`u32 id`, `u32 reserved`, `f64 min[width]`, `f64 max[width]` |
| `5` | `KIND_QUERY_RAW` | `rpc.rs` | `u16 n_series`, `u32 request_id`, `u32 n_pts`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`, `f64 times_sec[n_pts]`；每通道：`u32 id`, `u32 has_data (0\|1)`, `f64 values[has_data ? n_pts : 0]` |
| `6` | `KIND_QUERY_UNCHANGED` | `rpc.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 revision`, `u32 reserved (=0)` |
| `7` | `KIND_SPECTRUM` | `analysis.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 series_id`, `u32 bins`, `u32 flags`, `u16 n_harm`, `u16 n_avg`, `f64 df_hz`, `f64 fs_hz`, `f64 f0_hz`, `f32 f0_amp`, `f32 thd`（共 56 B 对齐）；`f64 harm_hz[n_harm]`, `f32 harm_amp[n_harm]`, `u16 harm_order[n_harm]`, 补 0..7 B 至 8 B 对齐, `f32 amp[bins]` |

除请求应答外，`/ws` 上的文本推送消息包括：
- `{"type":"watch","values":[...]}`：Live Watch 数值更新推送。
- `{"jsonrpc":"2.0","method":"record.stateChanged","params":{ active, path, startedNs, samples, dropped, lastRecordingPath }}`：录制启停状态变更推送。
- `{"jsonrpc":"2.0","method":"session.disconnected","params":{ reason, rolling }}`：探针意外断连并封存滚动缓存后推送。

---

## Python 标准库调用示例（`POST /api/rpc`）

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

---

## 其他 IDE / 编辑器接入指南

Haltd 的全部核心能力均收敛在守护进程、标准 DAP 与 CLI `--json` 中，不依赖 VS Code 私有接口。Neovim、CLion、Zed、Emacs 等任意编辑器可按以下最小步骤接入：

1. **工程配置**：复用 IDE 无关的 `.haltd/project.yaml`（团队共享）与 `.haltd/local.yaml`（个人探针），或运行 `haltd project init` 生成。
2. **启动标准 DAP**：将编辑器的 DAP 适配器配置为执行 `haltd dap`（标准 stdio 桥接本地 `47111` 端口，守护进程自动复用或拉起）。`launch` / `attach` 只需传入 `project`（或工作区路径），即可自动继承 `.haltd/project.yaml`。
3. **实时数据与离线检查**：
   - 通过 `ws://127.0.0.1:47110/ws` 或 `POST /api/rpc` 调用 `watch.*`、`eval.*`、`rtt.*`、`target.describe`、`symbols.memoryMap`；
   - 守护进程未启动时直接回落到 `haltd project --json`、`haltd devices --describe <DEV> --json`、`haltd symbols --map --json`、`haltd probe list --json`。
4. **零重写复用可视化 WebUI**：直接在浏览器或编辑器内置 WebView 打开 `http://127.0.0.1:47110/timeline?lang=zh-CN&theme=dark`、`/rtt`、`/watch` 与 `/info` 即可获得完整的时间轴（含 FFT 频谱）、多通道 RTT、Live Watch 与工程/内存 Map 视图。
