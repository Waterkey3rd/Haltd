# Haltd

<p align="center">
  <img src="resources/logo.png" alt="haltd" width="380" />
</p>

<p align="center">
  <strong>中文</strong> | <a href="#english">English</a>
</p>

面向 STM32（ARM Cortex-M）的多探针调试后端（**J-Link / probe-rs / XR-DAP**）、VS Code 扩展与自动化 CLI 工具，采用「常驻守护进程 + DAP + WebSocket/HTTP」架构——将大工程 ELF 快速符号缓存、`-O2` 流畅单步、HardFault 译码、FreeRTOS 任务感知、高速波形绘制、离线 ELF 检查、AI Skill 闭环硬件在环工作流以及 RTT 结构化解码统一集成至 VS Code 与 CLI 自动化。

> **前置依赖**：仅在使用 J-Link 后端时需要安装 **SEGGER J-Link 驱动软件包**（Linux 为 `libjlinkarm.so` / Windows 为 `JLink_x64.dll`）；`probe-rs`（ST-Link / CMSIS-DAP v2）与 `XR-DAP-S3`（有线 / 1:1 无线）无需 J-Link DLL。对应平台扩展包（`linux-x64` / `win32-x64`）已内置 `haltd` 后端可执行文件。
>
> **0.10.1 预发布说明**：XR-DAP 无线 1:1 桥体验良好；Wi-Fi TCP（`tcp:` / `mdns:`）当前较慢且受网络抖动影响较大，仅作测试功能提供；`RMLINK-S3`（1 拖 8 / 多槽位）与 Wi-Fi 配网写入暂未适配。

## 核心功能

- **源码级调试（对 `-O2` 友好）**：基于 DWARF 5 与 `blake3` 缓存的符号加载、内联虚拟栈帧展开、`<optimized out>` 提示、条件断点/命中次数/日志点、DWT 直写硬件数据观察点，以及 **`F6` 一键 Build & Reload**（增量扇区烧录 + 自动重绑断点与观察点）。
- **HardFault 自动拦截与译码**：通过 `DEMCR` 异常向量捕获在 Fault 入口停机，自动解码 `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`，并从 `<exception N>` 栈帧直接定位到出错源码行。
- **FreeRTOS 任务感知**：直接从 DWARF 读取 TCB 与任务链表布局（支持 CM3 / CM4F / CM7，无需硬编码偏移），展示任务状态、优先级、剩余栈高水位及各任务独立调用栈。
- **Live Watch（0–20 Hz，Panel + 弹出编辑区标签页 + 断点栈内变量 + 离线符号）**：默认停靠底部 Panel，支持标题栏 **Pop out** 弹出至独立编辑区标签页并与源码分栏；仿 Ozone 多列树表展示 `Expression`、`Value`（含行内可点击 `auto`/`dec`/`hex` 格式标记）及可配 `Type`/`Address`/`Rate` 列，支持数值变动高亮、ELF 自动补全与动态表达式；断点停机时自动在顶部显示与当前 Call Stack 栈帧同步的 **`Locals — #k func()`** 分组（支持 `Pin to Live Watch`、切换格式、`setVariable` 原位改值及运行态 `stale` 置灰对照）；未连探针时可静态解析 `.haltd/project.yaml` 指定的 ELF 结构体/数组/位域布局。
- **Timeline 示波器（HSS / 轮询 / RTT + 5 分钟滚动保留 + 离线回放）**：最高 1 kHz HSS 高速采样（超探针带宽预算时自动降级为轮询），仿 Ozone 多轨道同步示波器统一渲染 HSS 与 RTT 信号，支持 `S` / `A` / `B` 游标、拖拽分组、工作区 `.haltd/timeline-presets.json` 预设（可在未调试的 C/C++ 编辑器右键离线加入并在开调后自动加载）、VS Code 同步深浅色主题、连接即自动分段流式写盘保留近 5 分钟波形（`.haltd/recordings/rolling/`，探针断连自动封存保底）、通过 `Haltd: Open Timeline` / WebUI 数据源切换进行离线回放、`.hlrec` 实时录制及 CSV/PNG 智能导出。
- **CLI 自动化与 AI Skill 闭环工作流（`skills/haltd/`）**：全量支持 `--json` 输出的零参数工程感知 CLI，自动继承 `.haltd/project.yaml` 与 `.haltd/local.yaml`（`project init`、`project`、`symbols --inspect|--sizes`、`flash`、`read`、`write --yes`、`halt`、`go`、`reset`、`break-at --locals`、`wait-for`、`assert`、流式采集 `capture --allow-partial`、`record list|save|export|prune`、`export`、`rtt`、`rpc`、`info --fault`），可透明转发给活跃 IDE / daemon 会话（`POST /api/rpc`），支持 `haltd skill install --target claude|agents` 一键安装 Agent 闭环技能包。
- **Haltd 信息面板（配置与内存 Map 可视化）**：位于底部面板独立标签页（与实时监视并列，离线可用），提供自动枚举/刷新的探针与 ELF 选择器、符号表式 `freezeOnHalt` 外设勾选、芯片硬件与配置溯源，以及基于 ELF `PT_LOAD` 与 DWARF 的存储区进度条和可钻取 Treemap。
- **RTT 多通道终端与 WebUI**：支持 QuickPick 选择任意 RTT 上行通道、可选 `haltd.rtt.localEcho`；WebUI 提供每通道环形缓存（切换不丢历史）、虚拟滚动、ANSI 彩色渲染与过滤导出，同时支持 ELF 结构体与 `key=value` 自动解码入图。
- **原生快速上手与中英本地化**：内置 VS Code 原生 Walkthrough 引导与中英双语界面（命令、设置、空态引导与 WebUI 一致跟随宿主语言）。
- **官方 `.haltd/` SSOT、旧配置自动同步与 CMSIS-SVD**：运行 **`Haltd: Configure Project`** 写入 `.haltd/project.yaml`（含 `.haltd/.gitignore` 与极简 `.vscode/launch.json` 入口）；升级打开 0.8.x `.vscode/launch.json` 工程时自动同步迁移至 `.haltd/project.yaml`（并将个人 `serial` / `dll` 写入自动忽略的 `.haltd/local.yaml`）；未配置 `svd` 时自动从 `Open-CMSIS-Pack` / `cmsis-svd-data` 拉取缓存 CMSIS-SVD 文件供外设寄存器视图使用（自动保护 `DR`/`RDR`/`RXDR` 等带读副作用寄存器）。
- **多探针选型与器件辅助**：提供 **`Haltd: Select Debug Probe`** 命令（支持本地 Auto、USB、按需 `--lan` 扫描与手动输入），并在 `.haltd/project.yaml` 与 `.vscode/launch.json` 中提供 `device` 自动补全、核心/Flash/RAM 与内置 Profile 悬停提示、未知型号告警及 `Haltd: Select Device` 命令（通用探针与 XR-DAP 要求精确型号或唯一封装别名）。
- **C++ 类型美化器（Visualizer）**：内置支持 `units`、`Eigen`、`std::array` / `tuple` / `optional` / `variant` / `span` / `string_view` 与 `etl`，并支持 `.haltd/visualizers.lua` 自定义项目规则。

## 快速开始

1. 使用 DWARF 调试信息编译固件（`-g`，兼容 `-O2` 优化）。
2. 打开命令面板（`Ctrl+Shift+P`）运行 **`Haltd: Configure Project`**，选择目标 MCU 与 `.elf`（若存在多个），Haltd 将生成官方配置 `.haltd/project.yaml` 与极简 `.vscode/launch.json` 入口（旧版 `.vscode/launch.json` 会在扩展激活或启动调试时自动同步）。
3. 连接 J-Link 探针并按 **`F5`** 开始调试（按 **`F6`** 执行 Build & Reload，源码选中/光标所在变量按 **`Ctrl+W`** / **`Ctrl+G`** 可直接加入 Live Watch / Timeline）。

## 文档与源码

- [GitHub 仓库](https://github.com/Waterkey3rd/Haltd)
- [5 分钟快速上手](https://github.com/Waterkey3rd/Haltd/blob/main/docs/quickstart.md)
- [Haltd 信息面板说明](https://github.com/Waterkey3rd/Haltd/blob/main/docs/info-panel.md)
- [WebUI 导览（时间轴与 RTT）](https://github.com/Waterkey3rd/Haltd/blob/main/docs/webui.md)
- [常见问题与排障](https://github.com/Waterkey3rd/Haltd/blob/main/docs/troubleshooting.md)
- [用户使用手册](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
- [架构与设计文档](https://github.com/Waterkey3rd/Haltd/blob/main/docs/DESIGN.md)
- [WebSocket / HTTP JSON-RPC 协议规范](https://github.com/Waterkey3rd/Haltd/blob/main/docs/ws-protocol.md)
- [J-Link 实测特性与注意事项](https://github.com/Waterkey3rd/Haltd/blob/main/docs/jlink-notes.md)
- [XR-DAP 实测特性与注意事项](https://github.com/Waterkey3rd/Haltd/blob/main/docs/xrdap-notes.md)
- [变更日志 CHANGELOG](https://github.com/Waterkey3rd/Haltd/blob/main/CHANGELOG.md)

## 开源许可

Haltd 采用 Apache-2.0 License。运行时动态加载用户本机安装的 SEGGER J-Link 驱动库，使用 J-Link 驱动须遵守 SEGGER 对应的许可条款。

---

## English

<p align="center">
  <a href="#haltd">中文</a> | <strong>English</strong>
</p>

An STM32 (ARM Cortex-M) multi-probe debug backend (**J-Link / probe-rs / XR-DAP**), VS Code extension, and CLI tool built around a resident daemon + DAP + WebSocket/HTTP architecture—bringing fast large-ELF symbol caching, smooth `-O2` stepping, HardFault decoding, FreeRTOS awareness, live waveform plotting, offline ELF inspection, AI Skill-driven HIL workflows, and structured RTT decoding directly into VS Code and CLI automation.

> **Requirements**: Install **SEGGER J-Link Software** only when using the J-Link backend (`libjlinkarm.so` on Linux / `JLink_x64.dll` on Windows). `probe-rs` (ST-Link / CMSIS-DAP v2) and `XR-DAP-S3` (wired / 1:1 radio) do not require the J-Link DLL. The `haltd` backend binary is bundled inside each platform-specific extension package (`linux-x64` / `win32-x64`).
>
> **0.10.1 Pre-release note**: XR-DAP 1:1 radio bridge works well; Wi-Fi TCP (`tcp:` / `mdns:`) is experimental, slow, and heavily affected by network jitter; `RMLINK-S3` (1-to-8 / multi-slot) and Wi-Fi provisioning writes are not yet supported.

### Key Features

- **Source-Level Debugging (`-O2` Friendly)**: DWARF 5 `blake3`-cached symbol loading, inline virtual stack frames, `<optimized out>` reporting, conditional/hit-count breakpoints, logpoints, direct-DWT hardware watchpoints, and one-key **`F6` Build & Reload** (incremental sector flashing + automatic breakpoint/watch rebinding).
- **HardFault Interception & Decoding**: halts on fault entry via `DEMCR` vector catch, decodes `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`, and unwinds past `<exception N>` directly to the offending source line.
- **FreeRTOS Task Awareness**: reads TCB and task list layouts directly from DWARF (CM3 / CM4F / CM7) with no hardcoded offsets; displays task states, priorities, stack high-water marks, and per-task call stacks.
- **Live Watch (0–20 Hz, Panel + Pop out + Stack Locals + Offline Symbols)**: docked in the bottom Panel with a titlebar **Pop out** editor tab button; multi-column Ozone-style tree-table with `Expression`, `Value` (plus inline clickable `auto`/`dec`/`hex` format tag), configurable `Type`, `Address`, and `Rate` columns, freshness/stop-change highlights, ELF autocomplete, and dynamic expressions. On breakpoint pause, automatically displays a top **`Locals — #k func()`** group synced with the active Call Stack frame (`Pin to Live Watch`, format switching, `setVariable` editing, and dimmed `stale` preservation while running); when disconnected, statically inspects ELF struct/array/bitfield layouts from `.haltd/project.yaml`.
- **Timeline Oscilloscope (HSS / Polling / RTT + 5-Min Rolling Retention & Offline Playback)**: up to 1 kHz HSS sampling (overflow falls back to polling) rendered in an Ozone-inspired multi-track oscilloscope panel unifying HSS and RTT signals, with `S` / `A` / `B` cursors, drag-and-drop track grouping, workspace `.haltd/timeline-presets.json` presets (queued offline from C/C++ editors and auto-applied on debug start), VS Code-synced themes, automatic 5-minute streaming-to-disk rolling retention (`.haltd/recordings/rolling/` sealed automatically on probe disconnect), offline playback via `Haltd: Open Timeline` / WebUI source selector, `.hlrec` live recording, and smart CSV/PNG export.
- **CLI Automation & AI Skill Workflow (`skills/haltd/`)**: zero-arg project-aware `--json` CLI inheriting `.haltd/project.yaml` & `.haltd/local.yaml` (`project init`, `project`, `symbols --inspect|--sizes`, `flash`, `read`, `write --yes`, `halt`, `go`, `reset`, `break-at --locals`, `wait-for`, `assert`, streaming `capture --allow-partial`, `record list|save|export|prune`, `export`, `rtt`, `rpc`, `info --fault`) with transparent forwarding to any active IDE/daemon session (`POST /api/rpc`) and one-command agent skill installation (`haltd skill install --target claude|agents`).
- **Haltd Info Panel (Configuration & Memory Map)**: dedicated bottom panel (beside Live Watch, offline-capable) with instant USB/LAN probe & ELF selectors, symbol-table `freezeOnHalt` peripheral picker, config provenance, and ELF `PT_LOAD` / DWARF Memory Map treemap.
- **Multi-Channel RTT Terminal & WebUI**: pick any active RTT up-channel with optional `haltd.rtt.localEcho`, or open the multi-channel cached WebUI RTT viewer with virtual scrolling, ANSI colors, level/regex filters, `.log` export, and zero-config `struct:Type` / `key=value` Timeline plotting.
- **Native Walkthrough & Localization**: built-in VS Code Get Started walkthrough and full English / Simplified Chinese localization across commands, settings, views, and WebUI.
- **Official `.haltd/` SSOT, Legacy Auto-Sync & CMSIS-SVD**: run `Haltd: Configure Project` to write `.haltd/project.yaml` (plus `.haltd/.gitignore` and thin `.vscode/launch.json` entrypoints); existing 0.8.x `.vscode/launch.json` projects are automatically synced into `.haltd/project.yaml` (and gitignored `.haltd/local.yaml` for personal `serial`/`dll`); automatically fetches and caches official CMSIS-SVD files from `Open-CMSIS-Pack` / `cmsis-svd-data` for the Peripherals view (protecting read-sensitive `DR`/`RDR`/`RXDR` registers).
- **Multi-Probe & Device Selection Assist**: **`Haltd: Select Debug Probe`** (local Auto, USB, opt-in LAN scan, or manual endpoint) plus `device` autocomplete, core/Flash/RAM + profile hover info, unknown-device warnings in both `.haltd/project.yaml` and `.vscode/launch.json`, and `Haltd: Select Device` (generic and XR-DAP probes require exact part names or unique package aliases).
- **C++ Type Visualizers**: built-in Lua rules for `units`, `Eigen`, `std::array` / `tuple` / `optional` / `variant` / `span` / `string_view`, and `etl`, plus custom `.haltd/visualizers.lua`.

### Quick Start

1. Compile your firmware with DWARF debug info (`-g`, works with `-O2`).
2. Run **`Haltd: Configure Project`** from the Command Palette (`Ctrl+Shift+P`), select your MCU and `.elf` (if multiple exist), and Haltd will write `.haltd/project.yaml` (official client-agnostic config) alongside thin `Haltd: Build & Debug` / `Haltd: Attach` entries in `.vscode/launch.json` (legacy `.vscode/launch.json` configs sync automatically on activation/launch).
3. Connect your J-Link probe and press **`F5`** to start debugging (press **`F6`** to Build & Reload, **`Ctrl+W`** / **`Ctrl+G`** on any source variable to send it straight to Live Watch / Timeline).

### Documentation & Source

- [GitHub Repository](https://github.com/Waterkey3rd/Haltd)
- [5-Minute Quick Start](https://github.com/Waterkey3rd/Haltd/blob/main/docs/quickstart.en.md)
- [Haltd Info Panel Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/info-panel.en.md)
- [WebUI Guide (Timeline & RTT)](https://github.com/Waterkey3rd/Haltd/blob/main/docs/webui.en.md)
- [Troubleshooting](https://github.com/Waterkey3rd/Haltd/blob/main/docs/troubleshooting.en.md)
- [User Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.en.md)
- [Architecture & Design](https://github.com/Waterkey3rd/Haltd/blob/main/docs/DESIGN.en.md)
- [WebSocket / HTTP RPC Protocol](https://github.com/Waterkey3rd/Haltd/blob/main/docs/ws-protocol.en.md)
- [J-Link Notes & Measured Behaviors](https://github.com/Waterkey3rd/Haltd/blob/main/docs/jlink-notes.en.md)
- [XR-DAP Notes & Measured Behaviors](https://github.com/Waterkey3rd/Haltd/blob/main/docs/xrdap-notes.en.md)
- [Changelog](https://github.com/Waterkey3rd/Haltd/blob/main/CHANGELOG.md)

### License

Apache-2.0 License for Haltd. At runtime, Haltd dynamically loads the user-installed SEGGER J-Link library, whose use remains subject to SEGGER's own license terms.
