# Haltd v2 插件与扩展开发指南

> **中文** | [English](plugins.en.md)

Haltd v2 提供一套**架构中立**（插件可声明支持的架构，当前调试引擎支持 Cortex-M）、**进程隔离**且**实时/离线同构**的插件与扩展体系。无需修改 Haltd 内核或前端代码，即可接入外部仿真/CAN/UART 实时数据源、编写实时+离线复用解码算子、封装受控硬件工具或热加载自定义芯片 Pack/Overlay。

使用[可选 Thumb 解码器](disassembly.md)可在工作台和原生 DAP 客户端查看反汇编。配对工作台还可在运行时指定地址，手动采集一次 Flash 快照，见 [WS 协议](ws-protocol.md)。

---

想看 FFT、反汇编和 Live Watch 的真实迁移、反例和测试，可读[内置功能扩展化案例](extension-cases.md)。

## 1. 五类插件角色与能力边界

每个插件目录包含一份统一的 `haltd-plugin.yaml` 清单（`schemaVersion: 1`），分为 5 类角色，由 `crates/operator/src/plugin.rs` 与 `PluginSupervisor` 在加载与运行期强制执行最小权限：

| 角色 (`role`) | 定位与典型场景 | 允许申请的权限 (`permissions`) | 能否停机 (`haltsTarget`) | 是否可写原始 `HLREC v3` |
|---|---|---|---|---|
| **`source`** | 无探针外部数据源（HIL 仿真器、CAN 盒、UART 串口、外部采集卡） | `read`, `push` | 否 | **是**（注册为 `role: "source"`，通过有界队列录波） |
| **`operator`** | 只读解码与分析算子（CAN/FOC/协议解码、异常标注、实时统计） | `read`, `subscribe`, `pushDerived` | 否 | **绝不**（仅写派生热环与 UI 叠加层，禁止污染原始证据） |
| **`tool`** | 受控有状态硬件工具（参数扫描、外置 Flash/Bootloader、校准序列） | 全部（含 `control`, `flash`, `lease`） | 可选 `true` | 通过 `ControlBroker` / `ToolTransaction` 受控审批执行 |
| **`decoder`** | 按需将有界代码快照解码为指令 | 无 | 否 | 否 |
| **`pack`** | 零代码声明式数据包（芯片内存表、外设冻结 Overlay、SVD、类型规则） | 无（被动数据，禁止 `entry`/`runtime`） | 否 | 不执行任何代码（`.FLM` 可执行文件一律拒绝） |

---

## 2. 60 秒快速上手（零硬件脚手架与自测闭环）

无需连接真实板卡，直接用内置 CLI 生成、发现并自测插件：

```bash
# 1. 生成脚手架（role 可选 source | operator | tool | pack；lang 可选 python | rust）
haltd plugin init .haltd/plugins/my_can_op --role operator --lang python --id com.acme.can-op

# 2. 扫描并校验用户与工作区插件清单及 blake3 信任摘要
haltd plugin list --json

# 3. 零硬件自测：校验 schema/权限、offline batchSize=1, 7, 4096 分批不变性、以及实时与离线夹具输出一致性
haltd plugin test .haltd/plugins/my_can_op --json

# 4. 也可以直接回放一段真实封存的 HLREC v3 Run 进行离线回归验证
haltd plugin test .haltd/plugins/my_can_op --run .haltd/runs/<run_id> --json
```

> **Python 命名注意**：避免将入口脚本命名为 `operator.py`（会遮蔽 Python 标准库 `operator` 模块）；`haltd plugin init` 默认生成 `main.py`。

---

## 3. 统一清单规范（`haltd-plugin.yaml`）与信任模型

### 3.1 完整字段示例

```yaml
schemaVersion: 1
id: com.acme.can-decoder
name: ACME CAN-over-RTT Decoder
version: 0.1.0
role: operator
archs: ["any"]               # 架构中立；若针对特定架构可填 ["arm-cortex-m", "riscv32", "riscv64"]
description: Decode CAN frames into torque waveform, table, anomaly spans and diagnostic card.
entry: main.py               # .py 自动推断为 PythonSubprocess，其余推断为 CommandSubprocess
permissions:
  - read
  - subscribe
  - pushDerived
haltsTarget: false
inputs:
  - kind: byteStream         # 通用字节流（不写 channel 时由 plugin.attachLive 动态绑定到 RTT 0..15 或外部 UART/CAN 16+）
  - kind: rawRtt
    channel: 20              # 或静态绑定特定通道号（0..15 为硬件 RTT；>= 16 为外部字节通道）
  - kind: scalarTrack
    name: sim.iq
outputs:
  - kind: waveform
    id: can.torque_nm
  - kind: table
    id: can.frames
  - kind: span
    id: can.anomalies
  - kind: diagnosticCard
    id: can.summary
knowledgeVersion: v1
ui:                          # 可选：自定义 UI 面板、主题样式与前端 ES Module 扩展
  title: CAN Bus Inspector
  entry: ui                  # 相对目录（服务 /plugins/<id>/ui/index.html）或单个 HTML 文件（仅提供 extension/styles 时可省略）
  slot: drawer               # dialog（默认弹窗）| drawer（停靠主 Timeline 底部抽屉 Tab）| panel
  extension: ext.mjs         # 可选（需已信任）：主窗口动态 import() 加载的前端 ES Module（UiExtensionRegistry 扩展点）
  styles:                    # 可选（需已信任）：注入主工作台的 CSS 样式表（自定义主题/壁纸/字体等）
    - theme.css
  allowedRpcs:
    - timeline.list
    - timeline.query
    - analysis.spectrum
    - source.list
    - source.derivedOverlays
```

向下兼容：历史 `.manifest.json`（旧 `OperatorManifest`）仍可被 `PluginManifest::load` 自动升级加载。

### 3.2 发现路径与工作区信任钉扎

`PluginSupervisor` 按以下目录自动发现 `<root>/<plugin>/haltd-plugin.yaml`（或直接位于 `<root>/haltd-plugin.yaml`）：
1. **用户目录**（`origin: "user"`，默认信任）：`~/.config/haltd/plugins/`（Windows 为 `%USERPROFILE%\.config\haltd\plugins\`）
2. **工作区目录**（`origin: "workspace"`，**默认不信任**）：`<workspace>/.haltd/plugins/`
3. **显式目录**（`origin: "explicit"`）：通过 `plugin.list` / `plugin.enable` 的 `dir` 参数或 `haltd plugin list --dir` 指定

**安全规则**：
- 随 Git 仓库检出的工作区插件（`origin: "workspace"`）**不会自动执行**，也不会暴露可执行 `uiUrl`；首次启用必须显式传 `trust: true`（`plugin.enable`），宿主会将信任钉扎到「清单 + 入口文件 + 递归 `ui` 目录」的 `blake3` 摘要（`trustDigest`）。一旦文件被篡改，摘要变化后会自动失效并拒绝启动或访问 UI。
- 常驻子进程（`source` / `tool`）由宿主注入环境变量并剥离敏感变量（移除 `HALTD_DLL`、`HALTD_ALLOW_WRITE`）：
  - `HALTD_DAEMON_URL`（如 `http://127.0.0.1:47210`）
  - `HALTD_PLUGIN_TOKEN`（每插件独立随机 Bearer Token，所有受限 JSON-RPC 与 WS 二进制上行均强制绑定该插件身份与 `ownerId`）
  - `HALTD_PLUGIN_ID`、`HALTD_PLUGIN_ROLE`、`PYTHONDONTWRITEBYTECODE=1`
- 心跳监督、崩溃隔离与自动清理：插件可定期调用 `plugin.heartbeat` 上报活跃状态（可配置 `heartbeatTimeoutMs` 或在首次心跳传 `timeoutMs` 开启超时看门狗，任何已鉴权 RPC 也会刷新活跃时间）。子进程异常退出时最多指数退避重启 3 次，每次退出自动注销其名下全部外部系列/字节通道与 UI 叠加层；`ControlBroker` 事务与 `tool` 进程实例 ID 绑定，仅该事务所属进程退出或停用时才会清理并按变更状态触发 `RecoveryRequired`，避免误伤其他并发插件。

---

## 4. 编写 `source` 插件（无探针实时数据注入）

`source` 插件无需任何硬件探针即可把仿真器、CAN 盒、UART 串口或 HIL 发生器的数据送入 Haltd 主示波器、FFT 与 `HLREC v3` 录制链路。

### 4.1 JSON-RPC 接入流程（低中频 / 脚本快速接入）

1. 注册标量序列或原始字节通道（可选带 `sourceGroup` / `nodeId` 作为多节点逻辑分组标签——仅用于命名空间展示，不隐含跨板时钟同步）：
   ```json
   {
     "method": "source.register",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "kind": "scalar",
       "name": "sim.iq",
       "role": "source",
       "sourceGroup": "motor-bench",
       "unit": "A",
       "timeQuality": "hostCaptureOnly"
     }
   }
   ```
   注册原始字节通道（通道号 `>= 16`，省略 `channel` 时自动从 `100` 起分配）：
   ```json
   {
     "method": "source.register",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "kind": "bytes",
       "channel": 20,
       "name": "can0.raw",
       "role": "source",
       "sourceGroup": "can0"
     }
   }
   ```
2. 推送标量样本（`timeline.push`，支持 `[tNs, value]` 数组、`{tNs, value}` 对象或平行 `tNs`/`values` 数组；`value` 为 `null`/`"missing"` 显式标记缺失）：
   ```json
   {
     "method": "timeline.push",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "seriesId": 1,
       "timeMode": "relative",
       "samples": [[10000000, 1.25], [20000000, null], [30000000, 2.5]]
     }
   }
   ```
3. 推送原始字节块（`source.pushBytes`，支持 `bytes` 整数数组或 `bytesBase64`）：
   ```json
   {
     "method": "source.pushBytes",
     "params": {
       "_pluginToken": "<HALTD_PLUGIN_TOKEN>",
       "channel": 20,
       "bytesBase64": "qlUBAgAAAAIEZwAAAADr",
       "timeMode": "relative",
       "hostCaptureNs": 21000000,
       "readBoundary": true
     }
   }
   ```

### 4.2 高吞吐 8B 对齐二进制 WebSocket 帧（零 JSON / base64 瓶颈）

每个标量系列每秒最多接收 1,000,000 个样本，每个字节通道每秒最多接收 16 MiB；同时按所属插件/客户端（`ownerId`）施加持续配额与速率上限（单 `owner` 最多 64 条标量系列、8 个字节通道，总速率上限 2,000,000 样本/秒与 32 MiB/秒），均允许一秒突发量。超量请求整批拒绝，不推进序号或偏移量。

二进制上行前，先在同一 WebSocket 上发送带 `_pluginToken` 的 `source.register`，等待成功响应后再写入自有系列或通道。连接绑定该插件身份，切换身份需要重新连接。

高频数据源可直接通过 `ws://127.0.0.1:47210/ws` 上行发送与 Rust 侧字节级一致的 8B 对齐二进制帧（`KIND_SAMPLES = 1` / `KIND_BYTES = 8`），详见 [ws-protocol.md](ws-protocol.md)。Python 侧可直接复用零第三方依赖的 `memoryview` 编解码器 [`sdk/python/haltd_operator/wire.py`](../sdk/python/haltd_operator/wire.py)：

```python
from haltd_operator.wire import (
    BYTES_FLAG_READ_BOUNDARY,
    encode_bytes_frame,
    encode_samples_frame,
    decode_samples_frame,
)

# 构造 8B 对齐标量帧并经 WS Binary Frame 上行
pkt = encode_samples_frame(
    seq=1,
    blocks=[(series_id, [10_000_000, 11_000_000], [1.25, 1.50], 0, 0)],
)

# 构造 32B 对齐头的原始字节帧
raw_pkt = encode_bytes_frame(
    channel=20,
    byte_offset=0,
    t_ns=12_000_000,
    payload=b"\xAA\x55\x01\x02",
    flags=BYTES_FLAG_READ_BOUNDARY,
)

# 零拷贝解包（memoryview 可直接喂给 np.asarray(block.values)）
decoded = decode_samples_frame(pkt)
```

> 用 `run.start` 设置 `attachLive: true` 后，只有原始源进入录波队列。派生数据留在热环。JSON 推送（`timeline.push`、`source.pushBytes`）以 `recording` 取代 `runPersisted`，取值为 `inactive`、`queued` 或 `dropped`。不要重发已接受的数据。停止后核对 `run.stop` 摘要的 `bytesPersisted`、`bytesDropped` 和 `byteGaps`。通过 `stream` 的 `origin`、`physicalChannel`、`generation` 关联物理来源。

---

## 5. 编写 `operator` 插件（实时 + 离线同构）

同一个继承自 `ReadOnlyOperator` 的 Python 插件（参考 [`sdk/python/examples/can_decoder.py`](../sdk/python/examples/can_decoder.py)）**写一次即可同时在两条路径运行**：
- **离线批处理**：`haltd analyze run-operator` / `analyze.operator` RPC（读取封存的 `HLREC v3` Run / Bundle，自动命中 `blake3` 侧车缓存 `SidecarCache`）；
- **实时流处理**：`plugin.enable` / `plugin.attachLive` RPC（宿主以非阻塞游标订阅 `Tsdb`、`Rtt` 与外部字节通道，按批喂给 `StreamingOperatorSession`，等待 `batchDone` 屏障后将派生波形回写 `Tsdb`、`Span`/`Table`/`DiagnosticCard` 写入有界内存叠加层）。

### 5.1 最小 Python Operator 示例

```python
#!/usr/bin/env python3
from typing import Sequence
from haltd_operator import (
    BytesEvent, DerivedSink, GapEvent, InitContext, InputEvent,
    ReadOnlyOperator, SampleEvent, TIME_QUALITY_HOST_ONLY, run_operator,
)

class TorqueThresholdOp(ReadOnlyOperator):
    def __init__(self) -> None:
        self._limit = 10.0

    def on_init(self, ctx: InitContext) -> None:
        self._limit = float(ctx.config.get("limit", 10.0))

    def process_batch(self, events: Sequence[InputEvent], sink: DerivedSink) -> None:
        for ev in events:
            if isinstance(ev, SampleEvent) and ev.value is not None:
                sink.emit_point("derived.abs_val", "Abs Value", "A", ev.host_capture_ns, abs(ev.value), ev.clock_epoch)
                if abs(ev.value) > self._limit:
                    sink.emit_span(
                        span_id=f"over.{ev.source_seq}",
                        track="derived.alerts",
                        start_ns=ev.host_capture_ns,
                        end_ns=ev.host_capture_ns + 1_000_000,
                        label=f"Over {self._limit}",
                        severity="error",
                        time_quality=TIME_QUALITY_HOST_ONLY,
                        detail=f"value={ev.value:.2f}",
                    )
            elif isinstance(ev, GapEvent):
                # 收到缺口必须重置跨字节/跨帧状态机，禁止跨越 Gap 拼接残帧
                pass

    def on_finish(self, sink: DerivedSink) -> None:
        sink.emit_diagnostic(
            card_id="summary",
            title="Threshold Monitor",
            severity="info",
            summary=f"Threshold={self._limit}",
            note="Read-only diagnostic summary",
        )

if __name__ == "__main__":
    run_operator(TorqueThresholdOp())
```

### 5.2 实时挂载、动态通道绑定与 ELF 上下文注入

调用 `plugin.attachLive` 将算子挂到实时流上（支持通过 `pluginId` + `channel` 动态绑定同一解析插件到任意 RTT `0..15` 或外部 UART/CAN `16+` 通道，并自动向 `init.context` 注入当前会话的 `elfPath`、`firmwareDigest` 与 `workspace`，供 `defmt` 等需符号表的解码器直接使用；也支持可选固定两级多信号对齐）：

```json
{
  "method": "plugin.attachLive",
  "params": {
    "pluginId": "haltd.parser.printf",
    "channel": 100,
    "fromStart": true
  }
}
```

- **RTT 原始字节旁路**。在 `.haltd/rtt.yaml` 使用 `type: raw` 可跳过内置解码。所有上行通道均先分配偏移，录波队列与插件读取的热环独立，各自按偏移检测丢失。
- **增量日志拉取**：`source.derivedOverlays` 支持 `sinceSeq` 参数，仅返回自上次游标后新增的 `Table` 行，供 `/rtt` 统一字节流控制台（同时列举 RTT 通道与外部 UART/CAN 字节流，支持通道级一键热切换挂载解析插件）高帧率消费。
- **内置参考插件套件（[`plugins/`](../plugins/)）**：
  - `plugins/uart-serial`（`haltd.source.uart-serial`，`role: source`）：零依赖 Linux `termios` 串口源插件，可将 J-Link VCOM `/dev/ttyACM0` 等非调试串口以 `KIND_BYTES` 注入外部通道。
  - `plugins/printf-parser`（`haltd.parser.printf`，`role: operator`）：原始 `printf`/ANSI 日志解析 + 级别提取 + 可选 `key=value` 数值波形提取。
  - `plugins/defmt-parser`（`haltd.parser.defmt`，`role: operator`）：支持 `rzCOBS` 分帧、自动读取注入的 `elfPath` 调用 `defmt-print` 或配置静态表解码。
  - `plugins/custom-proto-parser`（`haltd.parser.custom-proto`，`role: operator`）：自定义二进制帧模板（`0xAA 0x55 | type | seq | len | payload | crc8`），示范单次解码同时输出日志表（`/rtt`）、数值波形与异常区间（`/timeline`）。

> **在线与离线语义诚实区分**：实时流输出按实际质量动态计算 `tentative`（仅当存在迟到 `lateArrivals`、慢订阅跳过 `subscriberSkipped`、源重启缺口或未收口水位线时为 `true`，完整无缺口时为 `false`）；对封存后的 `HLREC v3` Run 离线重算则得到精确可复现的 `Recompute` 结果。任何算子试图输出非法控制消息（如 `writeMem`）或超时/超出输出放大比限制，宿主都会立即终止并隔离该子进程，绝不影响 `ProbeActor`、采样或正在录制的 Run。

### 5.3 零前端代码挂上主 Timeline（4 种原生视图）

`Operator` 产出的 4 种通用视图会自动直接呈现在 WebUI 主时间轴（`/timeline`）上，无需写任何前端代码：
1. **`Waveform`**：直接作为派生曲线进入主 `CanvasPlot` 轨道（支持缩放、游标、FFT、自由分组）。
2. **`Span`**：按严重级别（`info`/`warn`/`error`）绘制为时间轴半透明高亮区间与顶部标签。
3. **`Table`**：呈现在底部 **`Derived`** 抽屉，移动全局采样光标自动高亮最近时间戳行，点击行直接跳转主时间轴。
4. **`DiagnosticCard`**：在底部 `Derived` 抽屉中严格只读展示来源、缓存命中/试探状态、指标与告警。

---

## 6. 编写零代码 `pack`（外部芯片定义与 Overlay 热加载）

无需修改或重新编译 Haltd，将外部芯片定义与外设冻结配置放入以下任一目录，`target.describe` 与 `TargetRegistry::for_workspace` 即可自动热加载（外置同族 Overlay 优先覆盖内置，按最长前缀 `matchPrefixes` 自动匹配）：

- 环境变量 `HALTD_PACKS_DIR`
- 用户目录：`~/.config/haltd/devices/` 或 `~/.config/haltd/packs/<pack-name>/`
- 工作区目录：`<workspace>/.haltd/devices/` 或 `<workspace>/.haltd/packs/<pack-name>/`

目录结构示例（可同时包含 `targets/*.yaml` 芯片内存/Flash 描述与 `overlays/*.yaml` 调试辅助配置）：

```text
.haltd/packs/gd32e23x/
  haltd-plugin.yaml          # role: pack, archs: ["arm-cortex-m"]（可选，供 plugin.list 展示）
  targets/
    gd32e23x.yaml            # probe-rs ChipFamily YAML（含内存区与 Flash 算法元数据）
  overlays/
    gd32e23x.yaml            # TargetOverlay YAML
```

`overlays/gd32e23x.yaml` 示例（格式与内置 [`devices/stm32f1.yaml`](../devices/stm32f1.yaml) 完全统一）：

```yaml
family: gd32e23x
arch: arm-cortex-m
matchPrefixes:
  - GD32E230
  - GD32E231
postConnect:
  - { name: DBG_CTL0, addr: 0x40015804, set: 0x00000007 }
freeze:
  fwdgt: { addr: 0x40015808, bit: 12 }
  tim0:  { addr: 0x40015808, bit: 10 }
```

验证是否生效：`haltd devices --describe GD32E230C8 --json`（或对声明式 Chip Pack 清单运行 `haltd tool validate-pack <manifest.json> --json`，自动校验 `blake3` 并拦截 `.FLM` 二进制）。若外部 `targets/*.yaml` 包含 `flash_algorithms`，仅 attach/调试路径会自动剥离未确认算法（零代码直连可用）；执行烧录前需先核对 `target.describe` 返回的 `externalFlashAlgorithms` 来源与 `blake3` 摘要，并通过 `target.confirmFlashAlgorithm` 显式确认。

---

## 7. 编写 `tool` 插件与受限自定义 UI 逃生舱

### 7.1 `tool` 插件（受控硬件事务）

`tool` 插件用于需要修改目标板状态的场景（参数扫频、校准流程等）。所有硬件操作必须通过 `ControlBroker` 事务接口（`tool.request` → 配对 WebUI 审批 `approval.decideTool` → `tool.step` → `tool.finish` / `tool.cancel`），严禁绕过仲裁。进程异常退出会自动触发 `on_tool_process_exit` 并进入 `RecoveryRequired` 安全隔离态。

### 7.2 受限自定义 UI（`sandbox` iframe 与 Bridge v2）

内置 FFT 频谱分析器（`haltd.builtin.fft`）在统一 SPA 工作台中已原生运行于零 iframe 的 Preact 底部停靠面板（仍可在插件管理器中启停，也可通过自定义插件扩展或并存）。第三方插件可按需声明 `ui.entry` 挂载受限沙箱 iframe 面板：

- 守护进程在 `GET /plugins/<id>/ui/*` 下只读托管插件静态资源，强加严格响应头：
  - `Content-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'none'; img-src 'self' data:; frame-ancestors 'self' http://127.0.0.1:* http://localhost:* vscode-file: vscode-webview: https://*.vscode-cdn.net https://*.vscode-webview.net`
  - `X-Content-Type-Options: nosniff`
  - 严格路径规范化校验，阻断 `..` 路径穿越。
- WebUI 以 `<iframe sandbox="allow-scripts">`（**绝不授予 `allow-same-origin`**）挂载面板；iframe 内部无法直接 `fetch`/`WebSocket` 访问守护进程，通过 `postMessage`（Bridge v2）与宿主双向通信：
  - **初始化握手**：iframe 发送 `{ type: "haltd:ready" }`，宿主立即推送 `{ type: "haltd:context", locale, themeKind, canvasTheme, cssVars, series, selectedSeriesId, viewRange, cursors, reason }`，并在视图缩放、光标 A/B 移动、主题切换和实时采集节拍时持续推送更新。
  - **声明式贡献（Bridge v2）**：iframe 可发送 `{ type: "haltd:contribute", ... }` 向主工作台注册命令面板项、浮动胶囊动作、右键菜单项、60fps 画布声明式标注（`hline`/`vline`/`region`/`span`）与信号图例装饰，由宿主 `sanitizePluginContribution` 过滤校验。
  - **受控 RPC**：iframe 发送 `{ id, method, params }`，前端桥接层与服务端（通过 `_uiPluginId` 独立校验）共同强制执行「宿主只读白名单 ∩ 清单 `ui.allowedRpcs`」交集，并核验插件启用与工作区信任摘要；未信任工作区插件与任何非只读 RPC 均会被直接拒绝。
  - **反向跳转**：iframe 可发送 `{ type: "haltd:action", action: "jumpToTime", tSec }` 或 `{ type: "haltd:action", action: "focusSpan", startSec, endSec }` 联动主时间轴。

### 7.3 受信任前端扩展（`ui.styles` 与 `ui.extension`）

[图片导出](../optional-plugins/image-export/README.md)（发行版已随 `bin/plugins/image-export` 一并打包，也可独立安装）通过只读 `ctx.ui.capturePlot` 获取 Timeline 或 FFT 已完成的绘制帧，以 `ctx.ui.saveImage` 保存预览过的 PNG 或 GIF。预览、照片水印及编码都随插件提供。启停操作在工作台的插件管理器中完成。

**内置 SVD 扩展示例**。参考 [svd.tsx](../webui/src/timeline/extensions/svd.tsx) 的独立注册与卸载。它随工作台构建，复用宿主连接。外置插件可复用 Inspector 扩展点，不能通过插件 RPC 获取配对凭据或调用硬件接口。插件角色 `operator` 只表示数据算子。


对于**用户已信任**（`origin: "user"` 或经 `trust: true` 钉扎 `trustDigest` 的工作区插件），可在 `haltd-plugin.yaml` 的 `ui` 中额外声明：

- **`ui.styles`**（字符串数组，如 `["theme.css"]`）：由宿主自动注入 `<link rel="stylesheet">` 到主工作台，可直接覆盖 `--bg`/`--panel`/`--accent` 等设计令牌、定制壁纸或排版。
- **`ui.extension`**（相对 ES Module 路径，如 `ext.mjs`）：由宿主按 `trustDigest` 缓存版本动态 `import()` 并调用 `export function activate(ctx)`（支持返回清理函数或导出 `deactivate()`），无需打包工具即可复用宿主注入的 `ctx.preact`（`h`/`Fragment`/`hooks`/`signal`）、`ctx.theme`（`setCssVars`/`setCanvasThemePatch`/`reset`）、`ctx.ui`、`ctx.rpc` 与 `ctx.registerExtension(...)`（支持 `inspectorTabs`、`surfaces`、`commands`、`capsuleActions`、`contextMenuItems`、`toolbarActions`、`statusItems`、`canvasOverlays`、`annotations`、`signalDecorations` 共 10 类扩展点，也可通过 `window.__HALTD_UI__` 检查已注册扩展）。插件停用或文件变更导致 `trustDigest` 变化时，样式、画布补丁与扩展点会自动卸载清理。

### 7.4 高性能内置 UI 扩展示例 · Live Watch

从 [注册入口](../webui/src/timeline/extensions/liveWatch.tsx) 开始读。扩展向 `UiExtensionRegistry` 注册一个 surface，复用工作台连接。面板卸载时释放观察器、订阅与定时器。外置扩展仍受插件 RPC 白名单约束，内置扩展的权限不会随示例代码一起授予。

1. **先缩小工作集。** [WatchStore](../webui/src/views/liveWatch/watchStore.ts) 用一个 `IntersectionObserver` 维护视口内的行。[WatchClient](../webui/src/watchClient.ts) 按行的截止时间组批，跳过已展开的静态父节点，面板隐藏时暂停轮询。
2. **让交互和轮询共享一个调度器。** 使用稳定的客户端 ID，上一批返回后遵守 `minIntervalMs`。新增、展开、恢复和周期刷新都使用 [实时批量符号接口](ws-protocol.md#live-inspect)。树结构、刷新率和变化检测由扩展维护。
3. **把地址解析和批量读取交给宿主。** [Catalog](../crates/catalog/src/pretty/live.rs) 先解析公共路径，再用预取的数据格式化。固定位置可跨批复用，指针目标只在当前批次复用。[Broker](../crates/session/src/broker/reads.rs) 校验每段及合并区间，按实际字节计费，每个依赖阶段通过一次 P3 调用读取。运行中的目标可能在两次读取之间变化。
4. **合并发布变化。** 返回后核对会话、固件、节点身份与修订号。移除、折叠或写入之前发出的迟到结果不能覆盖新状态。相同值和显示状态无需重新渲染。

用 [前端测试](../webui/src/watchClient.test.ts) 检查交互时序与批次数，用 [ARM ELF + MockProbe 集成测试](../crates/server/tests/p0_07_reload.rs) 检查实际读取。测试把 30 个指针下的元素、40 个静态标量和一个无效表达式放在同一批中。两次 P3 调用分别读取指针和两个数据块，下一批更换指针后值随之改变。探针库仍可将 scatter 拆成多个 USB 包。

---

## 8. 自测与安全检查清单

- [ ] 运行 `haltd plugin test <plugin_dir> --json` 返回 `ok: true`（含 `batchSize=1, 7, 4096` 摘要一致与实时与离线夹具输出一致性通过）。
- [ ] 状态机解码器在收到 `GapEvent` / `ResetEvent` / `ClockReanchorEvent` / `BuildChangedEvent` 时清空半包缓存。
- [ ] `operator` 仅申请 `read`/`subscribe`/`pushDerived`，绝不尝试写硬件或向 `HLREC v3` 注入派生轨。
- [ ] 保持清单架构中立（`archs: ["any"]` 或显式多架构列表），不硬编码 32 位地址截断或 Cortex-M 专有寄存器结构。
- [ ] 工作区插件文档中提示团队成员核对 `trustDigest` 后再授权启用。
