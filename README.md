<p align="center">
  <img src="assets/logo.svg" alt="haltd" width="460" />
</p>

<p align="center">
  <strong>中文</strong> | <a href="README.en.md">English</a>
</p>

# Haltd

Haltd 是面向嵌入式系统的开源通用调试内核，追求低开销、轻量、高性能和深度调试。当前调试引擎支持 ARM Cortex-M，主要用于 STM32。通过 VS Code、标准 DAP 编辑器、Web 工作台和 CLI，可以在同一工作流里调试固件、观察运行状态、独立采集和离线回放。

- **深度调试**。支持 `-O2` 源码级单步、断点与调用栈、HardFault 定位、FreeRTOS 感知和受保护的增量 Build & Reload。
- **低开销观测**。大型 ELF 使用索引缓存与惰性解析。Live Watch 按可见变量组批读取，Timeline 支持硬件定时采样、RTT 和按需频谱分析。采样速率取决于探针、信号布局和链路预算。
- **独立采集与离线分析**。显式 Run 可跨调试器断开继续采集，封存为 HLREC v3。回放、导出和只读算子可脱离探针。外部数据源可直接接入 Timeline。
- **可扩展内核**。一个守护进程仲裁硬件访问。探针后端、芯片配置、数据源、解码器和工作台扩展各有独立接口。参见[架构设计](docs/DESIGN.md)、[扩展案例](docs/extension-cases.md)和[性能测试](docs/performance.md)。

## 硬件与试用

可用探针后端包括 J-Link、`probe-rs`（ST-Link / CMSIS-DAP v2）和 XR-DAP（有线、1:1 无线，Wi-Fi TCP 为预览）。原生 RTT、HSS 和 FlashBP 等能力随探针而异。可以用手头的板卡按[快速上手](docs/quickstart.md)试用，或查阅[硬件与平台验证记录](docs/verification.md)。

本项目由个人维护。遇到问题，欢迎提交 Issue，附 Haltd 版本、系统、探针、芯片型号和报错。需要新增或修正芯片适配时，欢迎有实板的贡献者提交 PR，并说明验证过哪些操作。

---

## 核心功能

- **源码级调试（DAP）**：针对 `-O2` 优化代码做了专门的单步与内联虚拟栈帧处理；支持条件断点、命中次数、日志点、保留外部 FPB/DWT 比较器，以及 `F6` 一键受保护 Build & Reload（仅擦写变化扇区、校验 UID、失败自动锁定防错刷）。
- **HardFault 自动拦截与译码**：发生异常时在入口第一时间暂停，自动解析 `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`，并在调用栈中跨过 `<exception N>` 直接定位到出错代码行。
- **FreeRTOS 感知**：直接从 DWARF 信息读取 TCB 与任务链表布局（支持 CM3 / CM4F），无需硬编码偏移，可查看任务状态、优先级、剩余栈高水位及各任务独立调用栈。
- **不停机变量、统一 SPA 工作台与离线分析**：
  - **统一单页工作台（Preact + 60fps Canvas2D）与薄宿主扩展**：Timeline、RTT/串口控制台、Live Watch 与工程信息共享同一单页 SPA 与单一 WebSocket 传输；VS Code 侧栏与编辑器页签通过 **Host Bridge v1** 直接托管守护进程页面（无双份前端包）。顶栏收敛为 38px 单行，内置 `Ctrl+K` 命令面板、`◫` 分屏（Timeline + 控制台/监视）、框选浮动测量胶囊（区间统计 / 一键缩放 / 原生 FFT / 标记 / CSV）与零 iframe 原生 FFT 频谱抽屉。
  - **Live Watch**：默认停靠底部 Panel（支持 **Pop out** 弹出），多列树表展示变量名、值（行内可点击 `auto`/`dec`/`hex`）、类型、地址与速率；通过 `read.ram` 读取，配对后用 `param.tune` 提交单次改参；断点停机时自动展示 **`Locals — #k func()`**，离线时可静态展开 `.haltd/project.yaml` 指向的 ELF 布局。
  - **Timeline（HSS / ProbeTimed / 轮询 / RTT / 外部 Source + 显式 HLREC v3 Run）**：最高 1 kHz 高速采样（内存保留 2 分钟热环），采用多轨道同步示波器 UI，支持游标、拖拽分组、工作区预设组（`.haltd/timeline-presets.json`）、深浅色主题、无探针外部实时流注入（仿真器/CAN/UART）、显式录制为不可变 **HLREC v3 Run**（`.haltd/runs/`，调试断开后仅显式 Run 保活）、历史 Run 直接进主时间轴按 `viewId` 无损 LOD/Raw 回放、实时/离线算子 4 视图双向联动（`Waveform`/`Span`/`Table`/`DiagnosticCard`）、离线 Bundle 导出（`bundle.*`）、受控工具事务（`tool.*`）及 CSV/PNG 导出。
- **统一插件生态与外部芯片包热加载**：提供 `haltd-plugin.yaml`（`source`/`operator`/`tool`/`pack`）、`haltd plugin init|list|test` 离线脚手架与自测、Python 零拷贝 `memoryview` 帧 SDK（`sdk/python/`）以及 `.haltd/devices` / `.haltd/packs` 外置芯片定义与 Overlay 热加载（详见 [插件与扩展开发指南](docs/plugins.md)）。
- **CLI 自动化与 AI 闭环 Skill（零 MCP）**：全量支持 `--json` 输出与统一退出码；配置 `.haltd/project.yaml` 后自动继承目标与探针配置，提供 `project`、`probe`、`devices`、`symbols`、`flash`、`read`、`write --yes`、`halt`/`go`/`reset`、`break-at`、`wait-for`、`assert`、`capture`、`export`、`analyze`、`plugin`、`tool`、`compat`、`rtt`、`rpc`、`info`，并通过 `haltd skill install|check|update` 管理内嵌 AI 工作流与插件开发技能包。
- **Haltd 信息面板（配置、Pack 矩阵与内存 Map）**：离线可用的独立侧边栏，提供探针/ELF 选择、符号表式 `freezeOnHalt` 外设选择器、6 后端 × 5 轴 Pack 验证矩阵与离线 Pack 校验，以及基于 ELF `PT_LOAD` 与 DWARF 的存储区进度条和可钻取 Treemap。
- **RTT 终端与多通道 WebUI**：VS Code 端支持多通道选择、可选本地回显与 WebUI 共用的 `stream.send` 下行发送；WebUI 提供每通道 50k 行客户端环形缓存、虚拟滚动、ANSI 彩色渲染、过滤导出与零配置结构体 / `key=value` 波形入图。
- **官方 `.haltd/` 数据目录与 CMSIS-SVD**：`project.yaml` 团队共享，`local.yaml`、`runs/` 与 `state.json` 自动列入 `.haltd/.gitignore`；未配置 `svd` 时自动从 `Open-CMSIS-Pack` / `cmsis-svd-data` 拉取缓存（兼容本机 Ozone / ST SVD），屏蔽带读副作用的寄存器。
- **零 Lua 声明式 C++ 类型美化**：内置 `units`、`Eigen::Matrix` / `Quaternion`、`std::array` / `std::tuple` / `std::optional` / `std::variant` / `std::span` / `std::string_view` 等规则，并支持 `.haltd/visualizers.yaml` 纯声明式自定义规则。

---

## 快速安装与使用

### 方式一：直接使用发布包（推荐）

从 Release 获取对应平台的包（或本地运行 `bash scripts/build-release.sh`）：
- **Linux x64**：`haltd-<版本>-linux-x64.vsix` + `haltd` 二进制
- **Windows x64**：`haltd-<版本>-win32-x64.vsix` + `haltd.exe` 二进制

前置只需 **VS Code（≥ 1.90）**（使用 J-Link 后端时另需安装 **SEGGER J-Link 驱动**；`probe-rs` / `XR-DAP` 无需 J-Link DLL），在 VS Code 中安装 `.vsix`（已内置对应平台 `haltd` 可执行文件），无需本机装 Rust 或 Node.js。

详细配置、快捷键与 CLI 说明见 **[使用手册](docs/usage.md)**。

### 方式二：从源码构建

构建依赖：Rust 工具链（`rust-version = 1.89`）、Node.js / npm（`webui/` 与 `vscode-ext/`），运行夹具单元测试可选 `arm-none-eabi-gcc`。

**Linux x64**：

```bash
# 1. 先构建 Web UI（server 会在编译期把 webui/dist 内嵌进二进制）
cd webui && npm ci && npm run build && cd ..

# 2. 构建并安装 haltd 到 ~/.cargo/bin
cargo install --path bins/haltd --locked

# 3. 打包完整发布产物（或仅构建 VS Code 扩展）
bash scripts/build-release.sh --linux-only
```

**Windows x64（PowerShell）**：

```powershell
# 需要 Rust (MSVC) 与 Node.js，一键打包到 release/
powershell -ExecutionPolicy Bypass -File scripts\release-windows.ps1
```

---

## 文档索引

- **[5 分钟快速上手](docs/quickstart.md)**：按 J-Link / probe-rs（ST-Link、DAPLink）/ XR-DAP 三条路径快速跑通安装、配置与调试。
- **[Haltd 信息面板说明](docs/info-panel.md)**：探针/芯片/ELF 选择、`freezeOnHalt` 外设选择、Pack 验证矩阵与 `PT_LOAD` 内存 Map 可视化。
- **[WebUI 导览（时间轴与 RTT）](docs/webui.md)**：时间轴示波器、显式 Run / 离线分析 / Bundle / 审批面板、Live Watch 寄存器/符号观察、图片导出与多通道 RTT 面板。
- **[常见问题与故障排查](docs/troubleshooting.md)**：按现象定位驱动、连接、断点、SVD 与 RTT 问题。
- **[使用手册（全量参考）](docs/usage.md)**：完整配置项、`.haltd/project.yaml` / `local.yaml`、声明式美化器、CLI 与 AI 闭环 Skill。
- **[插件与扩展开发指南](docs/plugins.md)**：`haltd-plugin.yaml` 规范、无探针实时数据源（`source.*` / 8B 二进制 WS）、实时+离线同构算子、主时间轴 4 视图与受限 iframe UI、外置芯片 Pack/Overlay 热加载及 `haltd plugin init|list|test`。
- **[架构设计文档](docs/DESIGN.md)**：v2 总体架构、核心模块设计（`ControlBroker`、符号索引、`-O2` 单步、HSS 调度、HLREC v3、零 Lua Catalog、插件宿主）与协议规范。
- **[WebSocket / HTTP JSON-RPC 协议规范](docs/ws-protocol.md)**：`ws://127.0.0.1:47210/ws`、`POST /api/rpc`、全量 v2 RPC 方法、二进制帧格式与第三方 IDE 接入指南。
- **[HLREC v3 与离线 Bundle v1 格式规范](docs/hlrec-format.md)**：不可变 HLREC v3 分片格式、`run_manifest.json`、离线 Bundle v1 及 `haltd compat` / `haltd export` / `haltd analyze` 工具链。
- **[J-Link 实测特性与注意事项](docs/jlink-notes.md)**：J-Link 实测行为与 `jlbench` 基准方法。
- **[XR-DAP 实测特性与注意事项](docs/xrdap-notes.md)**：XR-DAP-S3 有线/无线 1:1 实测现象与根因。
- **[变更日志](CHANGELOG.md)** & **[开源许可证](LICENSE)**（Apache-2.0；运行时动态加载本机 SEGGER J-Link 库需遵守 SEGGER 对应许可）。

---

## 开发与测试

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

绝大多数单元测试基于内置的 `probe-mock` 运行，无需连接真实硬件。测试场景与自动归档见[性能与回归](docs/performance.md)。
