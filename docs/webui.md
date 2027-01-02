# Haltd WebUI 使用指南（统一 SPA 工作台：时间轴、RTT、Live Watch 与工程信息）

> **中文** | [English](webui.en.md)

Haltd v2 守护进程启动后，在本地 HTTP 端口（默认 `http://127.0.0.1:47210`）内嵌提供一套基于 **Preact + Signals + 共享设计令牌 + 自研 60fps Canvas2D 引擎** 的**单页工作台（SPA）**，四大核心界面共享同一个前端包与**唯一一条 WebSocket 连接**，可直接在 VS Code 内嵌面板或任意浏览器中使用：

- **时间轴示波器与频谱**：`http://127.0.0.1:47210/timeline`（或 `/?surface=timeline`）
- **RTT / 外部字节流控制台**：`http://127.0.0.1:47210/rtt`（或 `/?surface=console`）
- **Live Watch 实时监视**：`http://127.0.0.1:47210/watch`（或 `/?surface=watch`）
- **工程配置与内存 Map**：`http://127.0.0.1:47210/info`（或 `/?surface=info`）

全工作台共享 38px 单行顶栏、**`Ctrl+K` / `⌘K` 全局命令面板**、**`◫` 分屏模式**（Timeline + Console 或 Live Watch 同屏联动）、语言切换（**中文 / EN**，VS Code 内通过 `?lang=` 自动跟随宿主语言）与多主题支持（深色 / 浅色 / 高对比度，自动跟随 VS Code 主题）。VS Code 侧栏的 **Live Watch** 与 **Haltd Info** 通过 **Host Bridge v1** 以 `?chrome=minimal` 极简模式直接挂载同一守护进程视图，无需维护第二套前端包。

---

## Winc 和其他标准 DAP 编辑器

Winc 0.4.0 可从仓库加载[Winc 插件](../winc-ext/)，以便复用共享解析器。示例已启用 `workbenchActions` 并传入 `workspaceFolder`。配对后，在本地 C/C++ 文件中选中表达式或把光标放在符号上，按 **Ctrl+Alt+G** 加入 Timeline，按 **Ctrl+Alt+W** 加入 Live Watch。两个命令需要 Winc 能从 PATH 找到 Node.js 24，同一会话内无需重复配对。

将调试适配器命令设为 `haltd dap`，或连接已运行的守护进程 DAP 端口 `127.0.0.1:47211`。工程已有 `.haltd/project.yaml` 时，先用标准 `attach` 验证，省去烧写。下面是请求的 arguments，具体配置文件格式由编辑器决定。

```json
{
  "workspaceFolder": "/absolute/path/to/project",
  "webControl": true
}
```

需要自动打开时，在 launch 或 attach 参数里同时传 `"webControl": true` 和 `"openWebUI": true`。Winc 示例默认开启这两项。Haltd 在守护进程所在机器上启动一次默认浏览器。远程调试或其他用户可查看进程参数的共享主机建议关闭自动打开。嵌入宿主自带配对密钥时不会启动浏览器。

1. 编辑器完成 `configurationDone` 后，若未自动打开，从调试控制台打开 Haltd WebUI 私密链接。链接有效期 120 秒，只能用一次。不要分享链接或把它放进日志、仓库或工单。
2. 状态栏显示“网页控制已启用”后，在同一页切换 Timeline、RTT 和 Live Watch。点击左上角目标菜单即可暂停、继续或复位。编辑可写变量后直接提交，提交期间无需停机。复位仍需确认。
3. 打开 Timeline 底部的 **SVD**，筛选并选择外设，展开寄存器查看位域与枚举。按需刷新。只写项跳过，可能清标志或消耗 FIFO 的项须确认后才能读取一次。外设写入仍由 VS Code 原生视图提供。

普通浏览器地址不会自动授权。刷新页面或连接中断会丢失授权，需要重新 attach 获取链接。成功重载固件后使用控制台的新链接。VS Code 受信任工作区自动配对，设置 `"webControl": false` 可关闭。控制台没有链接时，先核对编辑器是否透传参数并显示 DAP `output` 事件。详见[协议与宿主接入](ws-protocol.md)。

## 1. 时间轴示波器（`/timeline`）

### 单行顶栏、命令面板与核心交互
- **数据源与目标胶囊（左上）**：一键切换实时流或历史 **HLREC v3 Run** 离线回放，浮层内整合目标 MCU 暂停/继续/复位（复位带二次确认）与自适应采样率选择。
- **万能输入框 & `Ctrl+K` 命令面板**：按 `/` 聚焦添加 C/C++ 全局符号表达式（带 ELF 自动补全），或按 `Ctrl+K` / `⌘K` 一键检索信号、直接加载历史 Run 回放、切换视图或触发插件注册命令。
- **时基与分屏**：支持 `100 µs` 到 `30 s` 每格缩放、`Space` 切换实时跟随、`Ctrl+0` 全览历史；点击右上角 **`◫`** 在单屏、**Timeline + RTT/串口控制台**、**Timeline + Live Watch** 之间即时切换。
- **框选浮动测量胶囊（SelectionCapsule）**：在画布上拖拽框选或放置 `A` / `B` 游标后自动浮现紧凑胶囊，实时展示 `Δt`、`1/Δt`、`Min`/`Max`/`RMS`/`P-P`（由后端 `timeline.stats` 精确计算），并提供一键 **Zoom**、**FFT**、**Pin**、**CSV** 以及插件注册的扩展区间操作。
- **历史 HLREC v3 Run 主画布回放**：显式录制的不可变 Run（`.haltd/runs/`）直接通过 `view.open` + `viewId` 挂载到主时间轴，复用同一条二进制 LOD / Raw / 统计 / 频谱查询链，不触碰实时采集与探针。
- **底部可展开 Inspector 停靠区**：
  - **FFT（零 iframe 原生 Preact 面板）**：直接与主画布共享光标 A..B 与视口范围，由 Rust 后端 `analysis.spectrum` 按需计算实数 FFT（支持 Hann / Flat-Top / Blackman-Harris / Rect 窗、线性/对数频率轴、dB/线性幅值、峰值保持、主频/谐波标注与 THD 读数）；仍可在插件管理器中通过 `haltd.builtin.fft` 开关或用自定义插件扩展。
  - **Derived（派生 4 视图双向联动）**：实时或离线算子产出的 `Waveform` 直接上主轨道，`Span` 绘制为高亮区间与标签，`Table` 与只读 `DiagnosticCard` 呈现在 `Derived` 抽屉并与全局采样光标双向同步，实时视图如实显示 `LIVE` / `LIVE · TENTATIVE` 与迟到/跳过计数。
  - **Approvals（审批与消息队列）**：集中审批来自 CLI / Agent / 未配对客户端的控制、调参、受控工具与诊断/烧录工单（`flash`、`break_at`、`read.fault`、`read.tasks`、`read.stackDump`），并记录去重后的有界审批历史（也可从右上角 `…` 菜单打开）。
  - **Cursors / RTT / 插件面板**：支持 `S / A / B` 光标明细表、RTT 解码信号拖入轨道，以及受限 `<iframe sandbox="allow-scripts">` 或受信任 ES Module 扩展注入的自定义抽屉/页面（随包附带 `image-export` 图片/GIF 导出与 `thumb` 反汇编插件，详见 [plugins.md](plugins.md)）。
- **工具菜单（`…`）与空态引导**：整合预设（`.haltd/timeline-presets.json`）、离线分析（支持选择已发现的算子插件与 Run 字节通道）、Bundle / 兼容、审批面板、插件管理器、CSV/PNG/图片导出与语言/主题设置；空态直接提供近期录波一键回放和工作区预设入口。

### 常用鼠标与键盘快捷键
| 操作 | 作用 |
|---|---|
| `Ctrl + K` / `⌘K` | 打开全局命令面板（信号 / 历史 Run / 命令 / 插件） |
| `滚轮` | 沿时间轴左右滚动 |
| `Ctrl + 滚轮` / `+` `-` | 缩放时间轴（调整每格时基） |
| `Shift + 滚轮` | 缩放当前轨道 Y 轴 |
| `拖拽` | 平移时间轴 / Y 轴 |
| `Ctrl + 拖拽` | 框选区间缩放并唤起浮动测量胶囊 |
| `单击` / `A` / `B` | 放置采样光标 `S` 与测量光标 `A` / `B` |
| `Space` | 暂停 / 恢复实时跟随 |
| `/` | 聚焦表达式输入框 |
| `?` | 打开完整快捷键帮助弹窗 |

---

## 2. RTT 与外部字节流控制台（`/rtt`）

统一控制台采用与时间轴一致的设计语言（「左侧通道 / 外部流 / 解码信号栏 + 右侧虚拟滚动日志视口」）：

- **硬件 RTT + 外部 UART/CAN 统一管理**：同时列出原生 RTT 通道（`0..15`）与外部字节流通道（`16+`，如 `uart-serial`），每条通道均可在顶栏热切换挂载 `printf` / `defmt` / 自定义协议解析插件。
- **多通道 50k 行客户端环形缓存**：切换通道不清空历史，断线重连自动去重拼接；区分「守护进程未连接目标板」与「已连板但固件无 `_SEGGER_RTT` / `.haltd/rtt.yaml`」。
- **高吞吐虚拟滚动、ANSI 着色与精确日志过滤**：固定行高虚拟滚动 + `requestAnimationFrame` 批量刷新；支持**全部 / 仅 Err / 仅 Warn / 仅 Info / 仅 Dbg** 精确级别分段筛选、正则搜索（`.*`）与上下匹配跳转、主机时间戳开关、复制可见行与导出 `.log`。
- **原生 RTT 下行**。配对后在控制台底部指定下行通道和行尾，按 Enter 发送。下行通道独立于当前查看的上行或外部流。回执显示实际写入的 UTF-8 字节数，部分写入不会自动补发。仅支持具备原生 RTT 的探针。

---

## 3. Live Watch（`/watch`）与工程信息（`/info`）

浏览器端与 VS Code 侧栏完全共用同一份 Preact 视图与共享 UI Kit：

- **`/watch`**：不停机读取标量、展开结构体，配对后可编辑当前 ELF 中地址固定且对齐的 RAM 浮点标量（含字段），支持独立轮询频率、显示格式切换（Dec/Hex/Bin/Char）、地址拷贝、离线 ELF 静态展开与一键加入 Timeline。
- **`/info`**：离线查看与保注释修改 `.haltd/project.yaml` / `.haltd/local.yaml`、查看 6×5 后端验证矩阵、`DBGMCU` 停机外设冻结映射，以及 `PT_LOAD` 矩形存储区占用条与可钻取 DWARF 内存 Map Treemap（详见 [info-panel.md](info-panel.md)）。
