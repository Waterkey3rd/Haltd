# Haltd v2 数据通道协议（`WS` + `HTTP /api/rpc`）

> **中文** | [English](ws-protocol.en.md)

Haltd v2 守护进程默认监听 `127.0.0.1:47210`（可通过 `--port` 修改，DAP 默认监听 `47211 = port + 1`），同时暴露低延迟 WebSocket 实时数据通道、身份探测接口与无状态 HTTP JSON-RPC 接口，供 IDE 面板、CLI 透明转发与自动化脚本调用。

所有二进制协议区分码、CLI 退出码映射与共享 JSON-RPC DTO 均以 [`crates/protocol`](../crates/protocol/src/lib.rs)（`haltd-protocol`）作为唯一真相源（SSOT），TypeScript 协议定义集中在 [`webui/src/protocol.ts`](../webui/src/protocol.ts) 并由 [`vscode-ext/src/shared/protocol.ts`](../vscode-ext/src/shared/protocol.ts) 重导出。

## 端点与 Origin 校验策略

| 端点 | 传输方式 | 用途 |
|---|---|---|
| `http://127.0.0.1:47210/api/identity` | HTTP `GET` | 守护进程身份与就绪握手（`product: "haltd"`, `channel: "v2"`, `protocolVersion: 2`, `buildId`, `pid`, `httpPort`, `dapPort`, `ready`, `activity`） |
| `ws://127.0.0.1:47210/ws` | WebSocket | JSON-RPC 2.0 请求 + 服务端推送的采样/RTT/事件二进制帧 + `timeline.query` / `analysis.spectrum` 二进制响应 |
| `http://127.0.0.1:47210/api/rpc` | HTTP `POST` | 无状态 JSON-RPC 2.0 分发（非法 JSON 返回 `400 Bad Request`；纯二进制响应方法在此返回 `-32000`） |
| `http://127.0.0.1:47210/api/export.csv` | HTTP `GET` | 从热内存 TSDB 窗口或指定 HLREC v3 Run 目录导出 CSV |
| `http://127.0.0.1:47210/timeline`、`/rtt`、`/watch`、`/info` | HTTP `GET` | 守护进程内嵌 Web UI 页面（时间轴、RTT、Live Watch、工程/Pack/内存信息） |
| `http://127.0.0.1:47210/plugins/<id>/ui/*` | HTTP `GET` | 插件受限静态 UI 逃生舱（强制 `CSP: ... connect-src 'none'`、`X-Content-Type-Options: nosniff` 与路径穿越阻断） |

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
  "method": "read.ram",
  "params": {
    "symbol": "g_state.speed",
    "sessionId": "session_1",
    "generation": 1,
    "firmwareDigest": "..."
  }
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

标准错误码（`crates/server/src/rpc/mod.rs` / `http.rs`）：
- `-32700`：JSON 请求体语法错误
- `-32601`：未知方法
- `-32602`：参数无效
- `-32000`：服务端 / 仲裁拒绝 / 目标板 / 结构化诊断错误（含已退役无仲裁 RPC 的审计拒绝 `E_UNSUPPORTED`）

> **安全边界**：数据通道调用方永远不能自称 `ClientRole::Dap`（`_clientRole: "dap"` 会自动降级为 `webui`）；已退役的直接硬件写入/控制 RPC（`eval.*`、`watch.*`、`target.*`、`flash.reload`、`rtt.write`）一律被入口闸门拒绝并写入 `ControlBroker` 审计日志。

---

## JSON-RPC 方法清单

### 1. 会话、工程发现、器件与符号表
- `session.status` `{}` — 返回连接状态、目标/探针信息、`broker: { sessionId, generation, firmwareDigest }`、`nowNs` 以及当前是否有活跃 DAP `controller`。
- `session.stats` `{}` — 返回采样吞吐率与 HSS 统计（`includeCalls: true` 已退役并由入口闸门拒绝）。
- `project.discover` `{ "dir"?: string, "workspace"?: string }` — 从 `.haltd/project.yaml` + `.haltd/local.yaml`（及 CMake / Makefile / `.ioc` 回退）解析配置与逐字段 `provenance`。
- `project.patch` `{ "dir"?: string, "workspace"?: string, "project"?: object, "local"?: object }` — 保注释局部修改 `.haltd/project.yaml` 与 `.haltd/local.yaml`。
- `svd.resolve` `{ "device": string, "configured"?: string, "manufacturer"?: string, "mirrorPrefix"?: string }` / `svd.fetch` `{ "device": string, "manufacturer"?: string, "mirrorPrefix"?: string, "forceRefresh"?: bool }` — 解析或下载缓存 CMSIS-SVD 文件。
- `paths.info` `{}` — 返回主机路径信息（`{ cacheRoot, serveLog, recordingsDir }`，其中 `recordingsDir` 指向 `.haltd/runs` 或缓存 `runs`）。
- `probe.list` `{ "includeLan"?: bool, "timeoutMs"?: number }` — 被动枚举可用探针；显式 `includeLan: true` 时执行 mDNS 扫描（`timeoutMs` 范围 `200..=5000`）。
- `probe.select` `{ "dir"?: string, "workspace"?: string, "kind": "auto"|"jlink"|"probe-rs"|"xrdap", "selector"?: string, "dryRun"?: bool, "expectedHash"?: string }` — 校验探针选择器并保注释写入 `.haltd/local.yaml`。
- `devices.list` `{ "filter"?: string, "dll"?: string, "source"?: "all"|"jlink"|"probe-rs" }` — 离线枚举合并目录。
- `target.describe` `{ "device": string, "family"?: string, "workspace"?: string }` — 严格解析单器件的 `memoryRegions`、`flashAlgorithms`、`externalFlashAlgorithms`（来源与 `blake3` 摘要）与 `overlay`（`postConnect` / `freeze`）。
- `target.confirmFlashAlgorithm` `{ "device": string, "blake3Hex": string, "workspace"?: string }` — 为当前守护进程显式确认已核对的外部芯片包 Flash 算法 `blake3` 摘要（未确认前外部算法仅允许 attach/调试并会被自动剥离，禁止烧录）。
- `symbols.complete` / `symbols.resolve` / `symbols.inspect` / `symbols.list` / `symbols.sizes` / `symbols.memoryMap` — 支持在线与离线 ELF；`symbols.inspect` 使用零 Lua 声明式规则展开类型树与可绘制叶子。
- `visualizers.reload` `{ "files"?: string[] }` — 重载 `.haltd/visualizers.yaml` 与额外指定的 YAML/JSON 声明式美化规则。

<a id="live-inspect"></a>

**实时 `symbols.inspect`**
```json
{"method":"symbols.inspect","params":{"live":true,"_clientId":"panel-1",
 "sessionId":"<sessionId>","generation":7,"firmwareDigest":"<firmwareDigest>",
 "items":[{"expr":"motor","path":["encoder","speed"]},{"expr":"gain"}],
 "depth":0,"valuesOnly":true}}
```

使用 `broker.status` 提供的绑定和固定客户端 ID。每批 1–128 项，每条路径最多 32 段。`depth: 1` 返回子节点，每项默认 128 个、最多 256 个，请求的子节点上限合计不能超过 1024。响应 `items` 与请求同序，每项为 `{node}` 或 `{error}`。深度 0 时可用 `valuesOnly` 让固定地址的非指针标量返回 `[value, rawHex]`，其余项仍返回完整描述。批次 `feedback` 汇总来源、最早采集时间和最大年龄。Broker 拒绝整批时返回 `outcome`。收到响应后等候 `minIntervalMs` 再发起下一次实时读。每批最多 16 个读取阶段、4096 字节，包含合并间隙。离线查询仍使用单个 `expr`。

### 2. 硬件仲裁、参数调节与受控读取（`ControlBroker`）
- `broker.status` `{}` — 返回通道信息、`supportedBackends`、`sessionId`、`generation`、`owner`、`phase` / `phaseDetail`、`target`、`activeGrants`、`pendingParams`、`pendingActions`、`pendingApprovals`、`pendingToolApprovals`、`activeTool`、`syncNotifications`、`explicitRun` 与 `openViews`。
- `broker.messages` `{ "sinceSeq"?: number, "limit"?: number, "includeReads"?: bool }` — 返回有界审批/控制审计消息历史（默认跳过高频 `read.*`）。
- `action.request` / `action.status` — 提交或轮询待审批动作工单（`flash`、`break_at`、`read.fault`、`read.tasks`、`read.stackDump`；直接调用 `read.fault`/`read.tasks`/`read.stackDump` 也会自动进入同一工单队列，批准走配对 WS `approval.decideAction`）。
- `control.claim` / `control.handoff` / `control.release` — 控制权显式认领、移交与释放。
- `control.request` `{ "intent": "halt"|"go"|"reset", "halt"?: bool, "sessionId"?: string, "generation"?: number, "ttlNs"?: number, "reason"?: string }` — 提交单次运行控制请求；当 DAP 持有主控时返回 `pending_approval`（`executed: false`），由主控经配对 WS `approval.decideControl` 批准。
- `control.decide` `{ "approvalId": number, "approve": bool, "reason"?: string }` — 非 DAP 持有控制权时的控制审批决定。
- `param.request` `{ "symbol": string, "value": number, "sessionId": string, "generation": number, "firmwareDigest": string }` — 为目标标量发起调参授权工单（返回 `{ ticket, kind: "pending_approval", executed: false }`，不直接写入）。
- `param.grant` `{ "granteeId": string, "granteeRole"?: string, "symbol": string, "typeName"?: string, "addr": number|string, "sizeBytes": number, "minValue": number, "maxValue": number, "minIntervalNs"?: number, "ttlNs"?: number }` — 授予受限调参范围（DAP 持有控制权时通过配对 WS `approval.grantParam` 授予）。
- `param.write` `{ "grantId": number, "expectedVersion": number, "value": number, "sessionId"?: string, "generation"?: number, "reason"?: string }` — 在有效授权范围、速率限制与版本戳内写入固定普通 RAM 标量。
- `read.published` `{ "symbol": string }` — 读取已发布缓存值（带 `capturedAtNs`、`ageNs`、`stale`）。
- `read.ram` `{ "symbol"?: string, "addr"?: number|string, "len"?: number, "preferCache"?: bool, "sessionId"?: string, "generation"?: number, "firmwareDigest"?: string }` — 按长度与频率预算读取目标普通 RAM、外设/SCS 寄存器或静态标量表达式（普通 RAM 走新鲜度缓存，寄存器每次实时直读且不跨间隙合并），明确区分现场值（`live_ram`）与标时缓存（`ram_cache` / `staleRead`）。
- `read.truthy` `{ "expr": string, "sessionId": string, "generation": number, "firmwareDigest": string }` — 基于受限 `read.ram` 评估 C/C++ 条件表达式（供 `wait-for` / `assert` / 触发条件复用）。

### 3. 采样计划、显式 HLREC v3 Run 与独立历史视图
- `plan.admit` `{ "signals": [{ "expr": string, "mode"?: string }], "rateHz"?: number, "device"?: string, "probeKind"?: string }` — 离线/在线准入检查，返回各通道实际采样模式、带宽预算与告警。
- `plan.apply` `{ "resolvedPlan"?: object, "rateHz"?: number, "clear"?: bool }` — 将已准入计划下发到活跃 `Sampler`（或暂停 `rateHz: 0` / 清空 `clear: true`）。
- `run.start` `{ "workspace"?: string, "outputDir"?: string, "resolvedPlan"?: object, "sources"?: [...], "rateHz"?: number }` — 启动显式 HLREC v3 Run（调试断开后仅显式 Run 保活探针）。
- `run.append` / `run.appendRtt` / `run.reanchorClock` / `run.recordFault` — 向活跃 Run 写入样本批次、RTT 文本帧、时钟重锚或故障记录。
- `run.pin` `{ "runId"?: string, "t0Ns": i64, "t1Ns": i64, "label"?: string }` — 固定标记感兴趣的时间窗口。
- `run.stop` `{ "runId"?: string, "stopSampling"?: bool }` — 停止并封存 Run（写入 `blake3` 校验和与 `run_manifest.json`）。
- `run.status` `{}` / `run.list` `{ "workspace"?: string }` / `run.summary` `{ "dir": string }` — 查询活跃 Run、枚举工作区 `.haltd/runs/` 中的 Run、或只读读取任意 Run 摘要（缺失索引自动只读回退扫描）。
- `view.open` `{ "dir": string }` / `view.snapshot` `{ "viewId": number, "maxPoints"?: number }` / `view.close` `{ "viewId": number }` — 在完全不触碰探针与实时采样的独立只读视图中打开历史 Run。打开后可将 `viewId` 作为可选参数传入 `timeline.query`、`timeline.stats`、`timeline.search`、`analysis.spectrum` 与 `events.query`，直接复用主时间轴二进制 LOD/Raw/统计/频谱链路回放离线 Run。

### 4. Timeline 实时查询、预设、RTT 与导出
- `timeline.list` `{}` / `timeline.rate` `{}` / `timeline.update` `{ "seriesId": number, "group"?: string, "color"?: string }`
- `timeline.subscribe` / `timeline.unsubscribe` — 仅限 WebSocket：实时推送 `KIND_SAMPLES` 与 `KIND_EVENT` 二进制帧。
- `timeline.query` `{ "seriesIds": number[], "t0": i64, "t1": i64, "widthPx": number, "ifChangedSince"?: u32, "maxRawPoints"?: number, "viewId"?: number }` — **仅限 WebSocket**，返回二进制 `KIND_QUERY`、`KIND_QUERY_RAW` 或 `KIND_QUERY_UNCHANGED`（传入 `viewId` 时查询对应离线 `RunView`）。
- `timeline.stats` / `timeline.search` / `analysis.spectrum` / `events.query` — 实时热环或指定 `viewId` 离线 Run 上的 O(log N) 区间统计、Zone Map 检索、后端实数 FFT 与生命周期事件查询。
- `timeline.presets.{list,save,delete,rename,setActive,appendSignals,removeSignal}` — 工作区 `.haltd/timeline-presets.json` 预设管理。
- `rtt.status` / `rtt.channels` / `rtt.signals` / `rtt.subscribe` / `rtt.unsubscribe` / `rtt.read` / `rtt.plot` / `rtt.unplot` — RTT 上行观察与绘图（配对连接另可使用 `stream.send`）。
- `export.csv` `{ "seriesIds": number[], "t0"?: i64, "t1"?: i64, "zoh"?: bool, "relativeTime"?: bool, "runDir"?: string, "seriesNames"?: string[], "path"?: string }` — 从实时热环或指定 HLREC v3 Run 导出 CSV。

### 5. 离线 Bundle、只读算子、受控工具与 Pack 矩阵
- `bundle.export` `{ "sourceRunDir": string, "outputDir"?: string, "previewOnly"?: bool, "elfAvailable"?: bool }` / `bundle.inspect` `{ "dir": string }` — 导出或只读校验便携离线 Bundle v1（`executesCode: false`）。
- `analyze.operator` `{ "artifactDir": string, "operator": string, "params"?: object, "cacheDir"?: string }` / `analyze.diff` `{ "baseDir": string, "targetDir": string, "source"?: string }` — 离线只读算子计算与双 Run 差异分析（不修改原始 Run）。
- `tool.manifest` / `tool.request` / `tool.decide` / `tool.step` / `tool.cancel` / `tool.finish` / `tool.processExit` — 受控工具事务完整生命周期（DAP 持有控制权时审批走配对 WS `approval.decideTool`，终止走 `haltd/toolCancel` / `haltd/toolFinish`）。
- `pack.matrix` `{}` / `pack.validate` `{ "manifestPath": string, "packRoot"?: string }` — 返回 6 后端 × 5 轴验证矩阵或离线校验声明式 Chip Pack（拒绝 `.FLM` 可执行文件）。

### 6. 无探针实时数据源与统一插件宿主（`source.*` / `timeline.push` / `plugin.*`）
- `source.register` `{ "kind"?: "scalar"|"bytes", "name": string, "role"?: "source"|"derived", "channel"?: u32, "sourceGroup"?: string, "nodeId"?: string, "group"?: string, "color"?: string, "unit"?: string, "timeQuality"?: object, "ownerId"?: string }` — 无硬件探针动态注册标量序列或外部原始字节通道（通道号 `>= 16`，省略时从 `100` 起自动分配）。
- `source.unregister` `{ "seriesId"?: u32, "channel"?: u32, "ownerId"?: string }` / `source.list` `{}` — 注销或查询外部序列、外部字节通道与独立的 `seriesRevision` / `overlayRevision` 修订号。
- `timeline.push` `{ "seriesId"?: u32, "name"?: string, "role"?: "source"|"derived", "timeMode"?: "relative"|"hostNs", "samples"?: [[tNs, val|null|"missing"]] | [{tNs, value}], "tNs"?: i64[], "values"?: (f64|null)[], "sourceSeqStart"?: u64 }` — 向外部序列注入实时样本（`role: "source"` 双路扇出至 `Tsdb` + 活跃 `HLREC v3` Run；`role: "derived"` 永不进入原始 `HLREC v3`）。
- `source.pushBytes` 写入外部字节，`byteOffset`、`hostCaptureNs` 允许整数或十进制字符串，`clockEpoch` 限 u32。`source.readBytes` 可读 RTT 或外部通道，传 `channel` 和可选 `limit`，续页将上次 `nextOffset` 作为 `sinceOffset`，一并带回 `streamGeneration`。返回的偏移、块时间戳、外部流代次均为十进制字符串。遇到 `reset: true`、重注册后的首个 RESET 帧或偏移缺口时清空解析残片。
- 用 `run.start` 设置 `attachLive: true` 后，只有原始源进入录波队列。派生数据留在热环。JSON 推送（`timeline.push`、`source.pushBytes`）以 `recording` 取代 `runPersisted`，取值为 `inactive`、`queued` 或 `dropped`。不要重发已接受的数据。停止后核对 `run.stop` 摘要的 `bytesPersisted`、`bytesDropped` 和 `byteGaps`。通过 `stream` 的 `origin`、`physicalChannel`、`generation` 关联物理来源。
- `source.subscribeBytes` / `source.unsubscribeBytes` — **仅限 WebSocket**：订阅 RTT 或外部字节通道并以 `KIND_BYTES (8)` 二进制帧实时推送。

二进制上行前，先在同一 WebSocket 上发送带 `_pluginToken` 的 `source.register`，等待成功响应后再写入自有系列或通道。连接绑定该插件身份，切换身份需要重新连接。

- `source.derivedOverlays` `{ "operatorId"?: string, "sinceSeq"?: u64 }` — 返回实时算子产出的有界 `Span`/`Table`/`DiagnosticCard` 叠加层（带 `revision`、`seriesRevision`、`originNs`、相对时间 `tRelNs`/`startRelNs`/`endRelNs`、`tentative`、`lateArrivals`、`subscriberSkipped`）。
- `plugin.list` `{ "workspace"?: string, "dir"?: string }` / `plugin.status` `{ "workspace"?: string }` — 发现并汇总 `haltd-plugin.yaml` 插件（含 `trustDigest`、`trusted`、`runState`、`heartbeatCount`、`lastHeartbeatAgeMs`、`liveOperator`、`uiUrl`、`uiAllowedRpcs`、以及已信任前端扩展的 `uiExtensionUrl` / `uiStyleUrls`）。
- `plugin.heartbeat` `{ "_pluginToken": string, "timeoutMs"?: u64 }` — 由运行中插件上报心跳并刷新活跃时间（可选通过 `timeoutMs` 为当前插件开启超时看门狗）。
- `plugin.enable` `{ "id": string, "workspace"?: string, "dir"?: string, "trust"?: bool, "daemonUrl"?: string, ... }` / `plugin.disable` `{ "id": string }` — 按 `blake3` 信任钉扎启停常驻 `source`/`tool` 子进程或实时 `operator`。
- `plugin.attachLive` `{ "builtin"?: string, "manifestPath"?: string, "operatorId"?: string, "config"?: object, "fromStart"?: bool, "timeoutMs"?: u64, "alignSignal"?: string, "decodedWaveform"?: string, "toleranceNs"?: i64, "watermarkNs"?: i64, "threshold"?: f64 }` / `plugin.detachLive` `{ "operatorId": string }` — 将内置 Rust 或可信本地算子挂接/卸载到实时流（支持固定两级水印 + 后向 AsOf 对齐）。

> **插件与 UI 鉴权闸门**：携带 `"_pluginToken"` 的请求强制绑定插件身份、角色权限（`read` / `subscribe` / `push` / `pushDerived` / `control` / `flash` / `lease`）与 `ownerId`（覆盖参数中的任意伪造值）；沙箱 iframe 发出的 `"_uiPluginId"` 请求在服务端独立校验启用状态、工作区信任摘要与「宿主只读白名单 ∩ `ui.allowedRpcs`」交集。详见 **[plugins.md](plugins.md)**。

---

## 已配对工作台（仅 WebSocket）

普通编辑器按[工作台指南](webui.md)传入 `webControl: true`，通过标准 DAP `output` 获得一次性链接。浏览器取出片段中的 `operator` 值后立即清除片段。嵌入式宿主也可以给每次 launch/attach 随机生成 32 字节，以 64 位十六进制字符串作为 `webControl` 参数。该密钥允许多个自有视图配对，仅保存在宿主内存中，须从配置诊断中脱敏，仅传给目标来源已核验的工作台。不要将字符串密钥写入工程。

连接 `/ws` 后先发送 `operator.pair`，参数为 `{ "key": "<临时凭据>" }`。响应的 `sessionId`、`generation`、`firmwareDigest` 三个字段原样放入同一连接的每条操作请求。下表只列额外参数。切换控制器或重载会撤销旧连接的授权。HTTP、插件身份和仅复制版本戳的连接均不能执行这些操作。

| 方法 | 参数 | 行为 |
|---|---|---|
| `debug.status` | 可选 `knownStopId` | 返回字符串 `stopId`、十六进制 `pc`（运行时均为 null）和 `decoder`。序号未变时只返回 `unchanged: true` |
| `debug.step` | `stopId`、`kind` 为 `into`、`over` 或 `out` | 发起一次指令级操作。查询状态确认停止，超时禁止重放 |
| `disassembly.window` | `source` 为 `elf` 或 `target`，`memoryReference`、`instructionCount`（1–256），可选字节 `offset` 和指令 `instructionOffset` | 需启用 decoder。目标读取须传当前暂停的 `stopId`。返回 `source`、`stopId` 和 DAP 格式的 `instructions` |
| `disassembly.window` | `source: "snapshot"`、偶数 Flash 地址 `memoryReference`、`instructionCount` 1–64，省略 `stopId` 和 `instructionOffset` | 运行中手动读取最多 256 B，要求探针支持不停机读取且已启用 decoder。返回 `instructions`、十进制字符串 `snapshotId`、`capturedNs`、`durationNs` 和 `atomic: false` |
| `stream.send` | `source: "rtt"`、`channel`、`bytes` 或 `bytesBase64` | 仅配对连接可写 RTT 下行。字节数组或标准 Base64 二选一，解码后 1–4096 字节。返回实际写入数 `written`，短写不自动重试 |
| `param.tune` | `symbol`、`value` | 由服务器解析当前 ELF 中的固定 RAM 标量。一次提交一次授权，操作后清理。只以 `param_confirmed` 判断写入成功，实际值看下次读取 |
| `control.execute` | `intent` 为 `halt`、`go` 或 `reset`，复位可选 `halt` | 经主控仲裁直接执行，成功为 `control_executed`。不能批准其他客户端的工单 |
| `svd.list` | 无 | 返回当前设备的外设目录，不读寄存器 |
| `svd.read` | `peripheral`、可选 `force` 寄存器名 | 按外设读取，返回寄存器与位域。默认跳过副作用项，宿主仅在用户确认后传入指定名称 |

遇到忙碌、断线、超时或部分写入时，不自动重放操作。运行中写入不会阻止固件并发更新，尤其不要假设 32 位目标上的 64 位写入具有原子性。CLI 和未配对客户端沿用原有审批流程。

## DAP 自定义请求（仅限已认证主控会话）

以下请求仅通过 DAP 通道（`127.0.0.1:47211` / `haltd dap`）受理，数据通道无法伪造：
- `haltd/brokerStatus`（通知事件：`haltd/controlSynced`；审批仅走配对 WS `approval.decideControl` / `approval.grantParam` / `approval.decideTool` / `approval.decideAction` 或 CLI 主控 `control.decide` / `param.grant` / `tool.decide`，`flash`/`break_at`/`read.fault`/`read.tasks`/`read.stackDump` 统一走 `action.request` / `action.status` 审批工单，消息历史走 `broker.messages`）
- `haltd/runStart`、`haltd/runPin`、`haltd/runStop`
- `haltd/toolCancel`、`haltd/toolFinish`
- 常规调试扩展：`haltd/reload`、`haltd/faultInfo`、`haltd/rtosTasks`、`haltd/cycleCounter`、`haltd/peripherals`、`haltd/peripheralRead`、`haltd/peripheralWrite`、`haltd/reloadSvd`、`haltd/watchpoint`

---

## WebSocket 二进制帧格式

所有多字节整数字段与浮点数均采用 **小端序（little-endian）**，`VERSION = 2`。

| `kind`（第 0 字节） | 名称 | 来源 | 负载布局（紧随 `[u8 kind, u8 ver=2]` 之后） |
|---|---|---|---|
| `1` | `KIND_SAMPLES` | `frames.rs` / `ws.rs` | `u16 blocks`, `u32 seq`（帧头 8 B 对齐）；每块：`u32 series_id`, `u32 count`, `i64 first_t_ns`, `u32 dropped`, `u32 flags`（`bit0=ABSOLUTE_TIME`, `bit1=DERIVED`；块头 24 B 对齐）, `i64 t_ns[count]`, `f64 values[count]`；**双向支持**（服务端下行推送 + 客户端 WS 二进制帧上行注入） |
| `2` | `KIND_RTT` | `ws.rs` | `u8 count (=1)`, `u8 reserved (=0)`, `u8 channel`, `u32 len`, `u8 bytes[len]` |
| `3` | `KIND_EVENT` | `ws.rs` | `u16 count (=1)`, `i64 t_ns`, `u16 event_kind (1=Halted,2=Resumed,3=Reset,4=Reload,5=SamplingChanged,6=Fault,7=Disconnected)`, `u16 json_len`, `u8 detail_json[json_len]` |
| `4` | `KIND_QUERY` | `wire.rs` | `u16 n_series`, `u32 request_id`, `u32 width`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`；每通道：`u32 id`, `u32 reserved`, `f64 min[width]`, `f64 max[width]` |
| `5` | `KIND_QUERY_RAW` | `wire.rs` | `u16 n_series`, `u32 request_id`, `u32 n_pts`, `u32 revision`, `i64 t0_ns`, `i64 t1_ns`, `f64 times_sec[n_pts]`；每通道：`u32 id`, `u32 has_data (0\|1)`, `f64 values[has_data ? n_pts : 0]` |
| `6` | `KIND_QUERY_UNCHANGED` | `wire.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 revision`, `u32 reserved (=0)` |
| `7` | `KIND_SPECTRUM` | `analysis.rs` | `u16 reserved (=0)`, `u32 request_id`, `u32 series_id`, `u32 bins`, `u32 flags`, `u16 n_harm`, `u16 n_avg`, `f64 df_hz`, `f64 fs_hz`, `f64 f0_hz`, `f32 f0_amp`, `f32 thd`（56 B 对齐）；`f64 harm_hz[n_harm]`, `f32 harm_amp[n_harm]`, `u16 harm_order[n_harm]`, 补 0..7 B 至 8 B 对齐, `f32 amp[bins]` |
| `8` | `KIND_BYTES` | `frames.rs` / `ws.rs` | `u16 flags`（`bit0=ABSOLUTE_TIME`, `bit1=READ_BOUNDARY`, `bit2=RESET`）, `u32 channel`, `u64 byte_offset`, `i64 t_ns`, `u32 clock_epoch`, `u32 len`（帧头 32 B 对齐）, `u8 payload[len]`；**双向支持**（外部字节流 WS 二进制上行注入 + `source.subscribeBytes` 下行推送；Python 零拷贝编解码见 `sdk/python/haltd_operator/wire.py`） |

除请求应答外，`/ws` 上的文本推送消息包括：
- `{"jsonrpc":"2.0","method":"session.disconnected","params":{ "reason": string }}`：探针意外断连并触发硬件隔离后推送。

---

## Python 标准库调用示例（`POST /api/rpc`）

```python
import json
import urllib.request

def rpc(method: str, params: dict | None = None, port: int = 47210) -> dict:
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
    status = rpc("session.status")
    binding = status["broker"]
    print(json.dumps(rpc("read.ram", {**binding, "symbol": "uwTick"}), indent=2))
```

---

## 其他 IDE / 编辑器接入指南

Haltd 的全部核心能力均收敛在守护进程、标准 DAP 与 CLI `--json` 中，不依赖 VS Code 私有接口：

1. **工程配置**：复用 IDE 无关的 `.haltd/project.yaml`（团队共享）与 `.haltd/local.yaml`（个人探针），或运行 `haltd project init` 生成。
2. **启动标准 DAP**：将编辑器的 DAP 适配器配置为执行 `haltd dap`（标准 stdio 桥接本地 `47211` 端口，守护进程自动复用或拉起）。`launch` / `attach` 传入工作区路径即可自动继承 `.haltd/project.yaml`。
3. **实时数据与离线检查**：通过 `ws://127.0.0.1:47210/ws` 或 `POST /api/rpc` 调用 `broker.status`、`read.ram`、`plan.*`、`run.*`、`rtt.*`、`target.describe`、`symbols.memoryMap`；守护进程未启动时直接调用 `haltd project --json`、`haltd devices --describe`、`haltd symbols --map --json`、`haltd analyze`、`haltd compat`。
4. **复用内置 WebUI**：直接在浏览器或内置 WebView 打开 `http://127.0.0.1:47210/timeline?lang=zh-CN&theme=dark`、`/rtt`、`/watch` 与 `/info`。

### `workbench.add`

可选的本机编辑器入口。DAP 启动参数需包含 `workspaceFolder`、`webControl: true`、`workbenchActions: true`。浏览器配对成功后，守护进程在 `paths.info` 返回的用户缓存目录创建 `workbench-<httpPort>.json`。先确认文件中的 `workspace` 与编辑器工程相同。临时 `ticket` 仅用于添加表达式，不能配对或控制目标。不要把它写入命令参数或日志。

向本机 HTTP RPC 发送 `workbench.add`，参数为 `ticket`、`view`（`watch` 或 `timeline`）和已提取的 `expr`（1–4096 字节 UTF-8）。已配对的 WS 连接收到同名通知，参数仅含 `binding`、`view` 和 `expr`。`queued: true` 表示通知已排队，实际添加结果以工作台为准。断开、重载或重新附加都会使旧凭据失效。
