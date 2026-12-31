# Haltd

<p align="center">
  <img src="resources/logo.png" alt="haltd" width="380" />
</p>

<p align="center">
  <strong>中文</strong> | <a href="#english">English</a>
</p>

面向 STM32（ARM Cortex-M）的多探针调试后端（**J-Link / probe-rs / XR-DAP**）、VS Code 扩展与自动化 CLI 工具，采用「常驻守护进程 + 单一硬件仲裁（ControlBroker）+ DAP + WebSocket/HTTP」v2 架构——将大工程 ELF 快速符号缓存、`-O2` 流畅单步、HardFault 译码、FreeRTOS 任务感知、高速波形录制与离线分析、AI Skill 闭环硬件在环工作流以及 RTT 结构化解码统一集成至 VS Code 与 CLI 自动化。

> **前置依赖**：仅在使用 J-Link 后端时需要安装 **SEGGER J-Link 驱动软件包**（Linux 为 `libjlinkarm.so` / Windows 为 `JLink_x64.dll`）；`probe-rs`（ST-Link / CMSIS-DAP v2）与 `XR-DAP-S3`（有线 / 1:1 无线）无需 J-Link DLL。对应平台扩展包（`linux-x64` / `win32-x64`）已内置 `haltd` 后端可执行文件（默认 HTTP/WS `47210`、DAP `47211`）。

## 核心功能

- **源码级调试（对 `-O2` 友好）**：基于 DWARF 5 与 `blake3` 缓存的符号加载、内联虚拟栈帧展开、`<optimized out>` 提示、条件断点/命中次数/日志点、保留外部 FPB/DWT 比较器，以及 **`F6` 一键受保护 Build & Reload**（UID 校验 + 增量扇区烧录 + 失败隔离锁定）。
- **HardFault 自动拦截与译码**：通过 `DEMCR` 异常向量捕获在 Fault 入口停机，自动解码 `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`，并从 `<exception N>` 栈帧直接定位到出错源码行。
- **FreeRTOS 任务感知**：直接从 DWARF 读取 TCB 与任务链表布局（支持 CM3 / CM4F / CM7，无需硬编码偏移），展示任务状态、优先级、剩余栈高水位及各任务独立调用栈。
- **Live Watch（Panel + 弹出编辑区标签页 + 断点栈内变量 + 离线符号）**：经由 `read.ram` 与配对后的 `param.tune` 执行带版本戳的实时监视与安全调参；断点停机时自动在顶部显示 **`Locals — #k func()`** 分组；未连探针时可静态解析 `.haltd/project.yaml` 指定的 ELF 结构体/数组/位域布局。
- **Timeline 示波器与显式 HLREC v3 Run**：最高 1 kHz 高速采样（内存保留 2 分钟热环），多轨道同步示波器统一渲染 HSS / ProbeTimed / Poll / RTT 信号，支持 `S` / `A` / `B` 游标、拖拽分组、工作区 `.haltd/timeline-presets.json` 预设、VS Code 同步深浅色主题、显式录制为不可变 **HLREC v3 Run**（`.haltd/runs/`）、离线只读视图与算子分析/对比、离线 Bundle v1 导出、受控工具事务及 CSV/PNG 智能导出。
- **CLI 自动化与 AI Skill 闭环工作流（`skills/haltd/`）**：全量支持 `--json` 输出的工程感知 CLI（`project`、`probe`、`devices`、`symbols`、`flash`、`read`、`write --yes`、`halt`/`go`/`reset`、`break-at`、`wait-for`、`assert`、`capture`、`export`、`analyze`、`tool`、`compat`、`rtt`、`rpc`、`info`），并支持 `haltd skill install|check|update`。
- **Haltd 信息面板（配置、Pack 矩阵与内存 Map）**：离线可用的独立侧边栏，提供探针/ELF 选择、`freezeOnHalt` 外设勾选、6 后端 × 5 轴 Pack 验证矩阵与离线校验，以及基于 ELF `PT_LOAD` 与 DWARF 的存储区进度条和可钻取 Treemap。
- **RTT 多通道终端与 WebUI**：支持 QuickPick 选择任意 RTT 上行通道、可选 `haltd.rtt.localEcho` 以及与 WebUI 共用的 `stream.send` 下行发送。WebUI 提供多通道环形缓存、虚拟滚动、ANSI 彩色渲染与结构体 / `key=value` 自动解码入图。
- **原生快速上手与中英本地化**：内置 VS Code 原生 Walkthrough 引导与中英双语界面。
- **官方 `.haltd/` SSOT 与 CMSIS-SVD**：运行 **`Haltd: Configure Project`** 写入 `.haltd/project.yaml`（含 `.haltd/.gitignore`、个人本机覆盖 `.haltd/local.yaml` 与极简 `.vscode/launch.json` 入口）；自动从 `Open-CMSIS-Pack` / `cmsis-svd-data` 拉取缓存 CMSIS-SVD 文件供外设寄存器视图使用。
- **零 Lua 声明式 C++ 类型美化器**：内置 `units`、`Eigen`、`std::array` / `tuple` / `optional` / `variant` / `span` / `string_view` 与 `etl` 规则，并支持 `.haltd/visualizers.yaml` 纯声明式自定义规则。

## 快速开始

1. 使用 DWARF 调试信息编译固件（`-g`，兼容 `-O2` 优化）。
2. 打开命令面板（`Ctrl+Shift+P`）运行 **`Haltd: Configure Project`**，选择目标 MCU 与 `.elf`，Haltd 将生成 `.haltd/project.yaml` 与极简 `.vscode/launch.json` 入口。
3. 受信任工作区默认自动配对原生终端、外设树与内嵌工作台。可在 launch 或 attach 中设置 `"webControl": false` 关闭。
4. 连接调试探针并按 **`F5`** 开始调试（按 **`F6`** 执行 Build & Reload，源码光标所在变量按 **`Ctrl+W`** / **`Ctrl+G`** 可直接加入 Live Watch / Timeline）。

## 文档与源码

- [GitHub 仓库](https://github.com/Waterkey3rd/Haltd)
- [5 分钟快速上手](https://github.com/Waterkey3rd/Haltd/blob/main/docs/quickstart.md)
- [Haltd 信息面板说明](https://github.com/Waterkey3rd/Haltd/blob/main/docs/info-panel.md)
- [WebUI 导览（时间轴与 RTT）](https://github.com/Waterkey3rd/Haltd/blob/main/docs/webui.md)
- [常见问题与排障](https://github.com/Waterkey3rd/Haltd/blob/main/docs/troubleshooting.md)
- [用户使用手册](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.md)
- [架构与设计文档](https://github.com/Waterkey3rd/Haltd/blob/main/docs/DESIGN.md)
- [WebSocket / HTTP JSON-RPC 协议规范](https://github.com/Waterkey3rd/Haltd/blob/main/docs/ws-protocol.md)
- [HLREC v3 与离线 Bundle 规范](https://github.com/Waterkey3rd/Haltd/blob/main/docs/hlrec-format.md)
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

An STM32 (ARM Cortex-M) multi-probe debug backend (**J-Link / probe-rs / XR-DAP**), VS Code extension, and CLI tool built around a unified v2 resident daemon + single-authority `ControlBroker` + DAP + WebSocket/HTTP architecture.

> **Requirements**: Install **SEGGER J-Link Software** only when using the J-Link backend (`libjlinkarm.so` on Linux / `JLink_x64.dll` on Windows). `probe-rs` (ST-Link / CMSIS-DAP v2) and `XR-DAP-S3` (wired / 1:1 radio) do not require the J-Link DLL. The `haltd` backend binary is bundled inside each platform-specific extension package (`linux-x64` / `win32-x64`; default HTTP/WS `47210`, DAP `47211`).

### Key Features

- **Source-Level Debugging (`-O2` Friendly)**: DWARF 5 `blake3`-cached symbol loading, inline virtual stack frames, `<optimized out>` reporting, conditional/hit-count breakpoints, logpoints, foreign FPB/DWT preservation, and one-key **`F6` guarded Build & Reload**.
- **HardFault Interception & Decoding**: halts on fault entry via `DEMCR` vector catch, decodes `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`, and unwinds past `<exception N>` directly to the offending source line.
- **FreeRTOS Task Awareness**: reads TCB and task list layouts directly from DWARF (CM3 / CM4F / CM7) with no hardcoded offsets.
- **Live Watch (Panel + Pop out + Stack Locals + Offline Symbols)**: stamped `read.ram` polling and paired `param.tune` edits, top **`Locals — #k func()`** group on breakpoint pause, and offline static ELF layout inspection from `.haltd/project.yaml`.
- **Timeline Oscilloscope & Explicit HLREC v3 Runs**: up to 1 kHz sampling (2-minute hot RAM ring) unifying HSS / ProbeTimed / Poll / RTT signals, `S` / `A` / `B` cursors, drag-and-drop grouping, `.haltd/timeline-presets.json`, VS Code-synced themes, explicit immutable **HLREC v3 Runs** (`.haltd/runs/`), isolated offline Views & operator analysis/diff, offline Bundle v1 export, controlled Tool transactions, and CSV/PNG export.
- **CLI Automation & AI Skill Workflow (`skills/haltd/`)**: project-aware `--json` CLI (`project`, `probe`, `devices`, `symbols`, `flash`, `read`, `write --yes`, `halt`/`go`/`reset`, `break-at`, `wait-for`, `assert`, `capture`, `export`, `analyze`, `tool`, `compat`, `rtt`, `rpc`, `info`) plus `haltd skill install|check|update`.
- **Haltd Info Panel (Configuration, Pack Matrix & Memory Map)**: offline Activity Bar sidebar with probe/ELF selectors, symbol-table `freezeOnHalt` picker, 6×5 Pack verification matrix & validator, and ELF `PT_LOAD` / DWARF Memory Map treemap.
- **Multi-Channel RTT Terminal & WebUI**: pick any active RTT up-channel with optional `haltd.rtt.localEcho` and the same `stream.send` downlink as WebUI, or inspect cached channels, ANSI colors, regex filters, `.log` export, and `struct:Type` / `key=value` Timeline plotting in WebUI.
- **Zero-Lua Declarative C++ Type Visualizers**: built-in rules for `units`, `Eigen`, `std::array` / `tuple` / `optional` / `variant` / `span` / `string_view`, and `etl`, plus pure declarative `.haltd/visualizers.yaml` rules.

### Quick Start

1. Compile your firmware with DWARF debug info (`-g`, works with `-O2`).
2. Run **`Haltd: Configure Project`** from the Command Palette (`Ctrl+Shift+P`) to generate `.haltd/project.yaml` and thin `.vscode/launch.json` entrypoints.
3. Trusted workspaces automatically pair the terminal, peripheral tree and embedded workbench. Set `"webControl": false` in launch or attach to opt out.
4. Connect your debug probe and press **`F5`** to start debugging (**`F6`** for Build & Reload, **`Ctrl+W`** / **`Ctrl+G`** on any source variable to send it to Live Watch / Timeline).

### Documentation & Source

- [GitHub Repository](https://github.com/Waterkey3rd/Haltd)
- [5-Minute Quick Start](https://github.com/Waterkey3rd/Haltd/blob/main/docs/quickstart.en.md)
- [Haltd Info Panel Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/info-panel.en.md)
- [WebUI Guide (Timeline & RTT)](https://github.com/Waterkey3rd/Haltd/blob/main/docs/webui.en.md)
- [Troubleshooting](https://github.com/Waterkey3rd/Haltd/blob/main/docs/troubleshooting.en.md)
- [User Guide](https://github.com/Waterkey3rd/Haltd/blob/main/docs/usage.en.md)
- [Architecture & Design](https://github.com/Waterkey3rd/Haltd/blob/main/docs/DESIGN.en.md)
- [WebSocket / HTTP RPC Protocol](https://github.com/Waterkey3rd/Haltd/blob/main/docs/ws-protocol.en.md)
- [HLREC v3 & Offline Bundle Format](https://github.com/Waterkey3rd/Haltd/blob/main/docs/hlrec-format.en.md)
- [J-Link Notes & Measured Behaviors](https://github.com/Waterkey3rd/Haltd/blob/main/docs/jlink-notes.en.md)
- [XR-DAP Notes & Measured Behaviors](https://github.com/Waterkey3rd/Haltd/blob/main/docs/xrdap-notes.en.md)
- [Changelog](https://github.com/Waterkey3rd/Haltd/blob/main/CHANGELOG.md)

### License

Apache-2.0 License for Haltd. At runtime, Haltd dynamically loads the user-installed SEGGER J-Link library, whose use remains subject to SEGGER's own license terms.
