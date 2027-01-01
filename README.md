<p align="center">
  <img src="assets/logo.svg" alt="haltd" width="460" />
</p>

<p align="center">
  <strong>中文</strong> | <a href="README.en.md">English</a>
</p>

# Haltd

面向 STM32（ARM Cortex-M）的开源多探针调试后端（**J-Link / probe-rs / XR-DAP**）、VS Code 插件与命令行工具，采用「常驻后台进程 + 单一硬件仲裁（ControlBroker）+ DAP + WebSocket 数据通道」v2 架构。

## 架构概览（v2）

- **单一 v2 通道与固定端口**：守护进程默认监听 HTTP/WS `127.0.0.1:47210`、DAP `127.0.0.1:47211`，扩展 ID 统一为 `WaterKeyqwq.haltd-embedded`，工作区目录统一为 `.haltd/`，缓存目录为 `~/.cache/haltd/`。使用 `bash scripts/build-release.sh`（或 Windows 下 `scripts\release-windows.ps1`）直接产出统一发布包。
- **单一硬件仲裁与零绕过**：所有运行控制（`control.request`）、受限调参（`param.request`/`param.write`）、受控工具事务（`tool.*`）与普通 RAM 读取（`read.ram`）均经 `ControlBroker` 仲裁并绑定 `sessionId` / `generation` / `firmwareDigest`。VS Code 和标准 DAP 编辑器共用[授权工作台](docs/webui.md)，支持 RTT 下行、不停机改参、运行控制和 SVD 外设树。
- **显式 HLREC v3 Run 与零 Lua**：录制落盘为 `.haltd/runs/` 下的不可变 HLREC v3 Run（`run_manifest.json` + `blake3` 封存分片）与离线 Bundle v1；C++ 类型美化完全采用零 Lua 声明式规则（`.haltd/visualizers.yaml`），不引入任何脚本运行时。
- **架构中立插件生态与无探针实时流**：通过统一清单 `haltd-plugin.yaml` 收敛 `source` / `operator` / `tool` / `pack` 四类扩展（不锁定 Cortex-M，64 位契约面向未来 RISC-V）；支持无探针实时数据注入（`source.*` / `timeline.push` / 8B 对齐二进制 WS 帧）、同一 Python/Rust 只读算子**实时 + 离线同构**（主 Timeline 直接承载 `Waveform`/`Span`/`Table`/`DiagnosticCard` 4 视图 + 受限 `sandbox` iframe 面板）、受信任插件可选前端样式/ES Module 扩展（`ui.styles` / `ui.extension` / `UiExtensionRegistry`）、工作区 `blake3` 信任钉扎与 `haltd plugin init / list / test` 闭环，以及外部目录芯片 Pack/Overlay 热加载。
- **探针矩阵诚实分层**：支持 J-Link、probe-rs（ST-Link / CMSIS-DAP v2）、XR-DAP（有线 / 1:1 无线 / TCP Preview），随时通过 `haltd tool pack-matrix` 查看各后端在 `identify` / `connect` / `uid` / `debug` / `flash` 五轴的实际验证状态。

## 写在前面

这个项目是作为 **Ozone 的一种开源替代** 开发的，把大工程符号缓存、`-O2` 单步、HardFault 定位、FreeRTOS 感知、1 kHz 高速波形、离线只读分析与 RTT 结构化解码统一放进 VS Code 与命令行工作流中，主要解决平时调试 STM32 时的核心痛点：

- 工程开启 `-O2` 优化后，常规调试器经常单步乱跳、局部变量看不准或内联栈帧断掉；
- 调试控制算法/电机/实时系统时，既想打断点、看 HardFault 和 FreeRTOS 任务栈，又不想停机，希望能直接在 VS Code / 浏览器里一边跑一边看 Live Watch、1 kHz 高速波形（Timeline）和 RTT 日志；
- 大一点的 ELF 每次启动调试都要重新加载半天，来回改代码烧录（Build & Reload）很折磨；
- 在 Linux 和 Windows 两边切换开发时，希望能有一套一致、轻量、开源且可控的工具链。

项目以开源交流与分享为主（非商业软件）；受限于个人手头的硬件环境，没有的芯片和探针型号没办法逐一实测——欢迎有兴趣的朋友一起测试、反馈问题或提 PR 补充器件配置与支持！

---

## 硬件与平台验证现状

实时按轴验证明细以 `haltd tool pack-matrix` 为准：

| 项目 | 当前状态 | 说明 |
|---|---|---|
| **操作系统** | Linux x64 / Windows x64 | Linux x64 完整实测；Windows x64 交叉编译与条件编译就绪，v2 实机交互验收持续推进中 |
| **J-Link 探针** | v2 核心路径已实测（V9） | 五轴全部真机验证；支持 1 kHz HSS、原生 RTT、FlashBP、30 分钟满载长稳压测与断电/拔线隔离恢复 |
| **`probe-rs`（ST-Link）** | 已接入 v2（部分轴实测） | ST-Link V2 + F103 已通过识别/连接/UID/单步/轮询与受保护重载冒烟，完整门禁持续补齐 |
| **`probe-rs`（CMSIS-DAP v2）** | 已接入 v2（待实机验证） | 不继承 J-Link 能力声明，待真机五轴验证 |
| **XR-DAP-S3（有线 / 1:1 无线）** | 已接入 v2（待 v2 实机复测） | 守护进程独占、硬件定时采样与同句柄差分烧录（UID 已映射 STM32 系列） |
| **XR-DAP Wi-Fi TCP（`tcp:` / `mdns:`）** | Preview（测试功能） | 速率较慢且受网络抖动影响较大，仅作测试功能提供；`HALTD_XRDAP_TCP_DEPTH` 默认 `1` |
| **STM32F1（F103C8）** | 已实测通过 | 调试、HSS、RTT、Fault、FreeRTOS、重载与长稳全流程验证 |
| **STM32G4 / STM32H72x-H73x** | 配置内置 | 内置 [devices/stm32g4.yaml](devices/stm32g4.yaml)、[devices/stm32h7.yaml](devices/stm32h7.yaml) |
| **STM32H74x / H75x** | 配置内置，待充分实测 | [devices/stm32h74.yaml](devices/stm32h74.yaml) |
| **其他 Cortex-M / STM32** | 可基础连接 | 可正常连探针与调试，暂未内置 `DBGMCU` 低功耗调试与 `freezeOnHalt` 外设冻结配置 |

> 如果你想验证自己手头的板子或探针，仓库里自带基准工具 `jlbench`（见 [J-Link 实测特性与注意事项](docs/jlink-notes.md)），也欢迎提 PR 补充 `devices/*.yaml`。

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
- **[Winc 嵌入式开发方案](docs/winc.md)** 包含 CMake 预设、clangd 和调试配置。Winc 0.4.0 插件可自动打开配对网页，用 Ctrl+Alt+G 添加到 Timeline，用 Ctrl+Alt+W 添加到 Live Watch。
- **[WebUI 导览（时间轴与 RTT）](docs/webui.md)**：时间轴示波器、显式 Run / 离线分析 / Bundle / 受控工具、多通道 RTT 面板与中英文切换。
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

绝大多数单元测试基于内置的 `probe-mock` 运行，无需连接真实硬件即可验证。
