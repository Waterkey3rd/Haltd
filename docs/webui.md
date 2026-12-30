# Haltd WebUI 使用指南（统一 SPA 工作台：时间轴、RTT、Live Watch 与工程信息）

> **中文** | [English](webui.en.md)

Haltd v2 守护进程启动后，在本地 HTTP 端口（默认 `http://127.0.0.1:47210`）内嵌提供一套基于 **Preact + Signals + 共享设计令牌 + 自研 60fps Canvas2D 引擎** 的**单页工作台（SPA）**，四大核心界面共享同一个前端包与**唯一一条 WebSocket 连接**，可直接在 VS Code 内嵌面板或任意浏览器中使用：

- **时间轴示波器与频谱**：`http://127.0.0.1:47210/timeline`（或 `/?surface=timeline`）
- **RTT / 外部字节流控制台**：`http://127.0.0.1:47210/rtt`（或 `/?surface=console`）
- **Live Watch 实时监视**：`http://127.0.0.1:47210/watch`（或 `/?surface=watch`）
- **工程配置与内存 Map**：`http://127.0.0.1:47210/info`（或 `/?surface=info`）

全工作台共享 38px 单行顶栏、**`Ctrl+K` / `⌘K` 全局命令面板**、**`◫` 分屏模式**（Timeline + Console 或 Live Watch 同屏联动）、语言切换（**中文 / EN**，VS Code 内通过 `?lang=` 自动跟随宿主语言）与多主题支持（深色 / 浅色 / 高对比度，自动跟随 VS Code 主题）。VS Code 侧栏的 **Live Watch** 与 **Haltd Info** 通过 **Host Bridge v1** 以 `?chrome=minimal` 极简模式直接挂载同一守护进程视图，无需维护第二套前端包。

---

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
  - **Cursors / RTT / 插件面板**：支持 `S / A / B` 光标明细表、RTT 解码信号拖入轨道，以及受限 `<iframe sandbox="allow-scripts">` 或受信任 ES Module 扩展注入的自定义抽屉/页面（详见 [plugins.md](plugins.md)）。
- **工具菜单（`…`）与空态引导**：整合预设（`.haltd/timeline-presets.json`）、离线分析（支持选择已发现的算子插件与 Run 字节通道）、Bundle / 兼容、受控 Tool、插件管理器、CSV/PNG 导出与语言/主题设置；空态直接提供近期录波一键回放和工作区预设入口。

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
- **只读观察原则**：WebUI 控制台保持只读；原生 RTT 下行写入须经活动调试会话中的 VS Code RTT 终端（`haltd/rttWrite`）。

---

## 3. Live Watch（`/watch`）与工程信息（`/info`）

浏览器端与 VS Code 侧栏完全共用同一份 Preact 视图与共享 UI Kit：

- **`/watch`**：不停机实时读取/写回结构体与标量变量，支持独立轮询频率、显示格式切换（Dec/Hex/Bin/Char）、地址拷贝、离线 ELF 静态展开与一键加入 Timeline。
- **`/info`**：离线查看与保注释修改 `.haltd/project.yaml` / `.haltd/local.yaml`、查看 6×5 后端验证矩阵、`DBGMCU` 停机外设冻结映射，以及 `PT_LOAD` 矩形存储区占用条与可钻取 DWARF 内存 Map Treemap（详见 [info-panel.md](info-panel.md)）。
