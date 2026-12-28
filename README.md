<p align="center">
  <img src="assets/logo.svg" alt="haltd" width="460" />
</p>

<p align="center">
  <strong>中文</strong> | <a href="README.en.md">English</a>
</p>

# Haltd

面向 STM32（ARM Cortex-M）的开源多探针调试后端（**J-Link / probe-rs / XR-DAP**）、VS Code 插件与命令行工具，采用「常驻后台进程 + DAP + WebSocket 数据通道」架构。

## 在 main 试用 v2

用 `HALTD_OFFLINE=1 bash scripts/build-release.sh --preview` 打包（需已缓存依赖），在独立 VS Code 配置文件中安装 `release/preview/` 下对应平台的 VSIX，打开工程按 F5。不要在同一配置文件中同时启用稳定版和预览版。默认发行通道仍为稳定版。

预览支持 J-Link、probe-rs（ST-Link / CMSIS-DAP v2）、XR-DAP（有线 / 1:1 无线 / TCP）。用 `haltd tool pack-matrix` 查看验证范围；采样和烧录以实际探针、芯片及链路能力为准。原生 RTT 下行从活动调试会话的 VS Code RTT 终端发送，网页仅观察。

使用同一版本的 CLI 连接预览端口：`haltd --port 47210 read 0x20000000` 读取获准的普通 RAM，也可把地址换成静态标量表达式。输出区分现场值与标时缓存。`haltd --port 47210 halt`、`go`、`reset` 提交单次请求，待批准不代表已执行。仅显式 Run 在调试断开后保活，回退前请先停录。

## 写在前面

这个项目是作为 **Ozone 的一种开源替代** 开发的，采用「常驻后台进程 + DAP + WebSocket 数据通道」架构，把大工程符号缓存、`-O2` 单步、HardFault 定位、FreeRTOS 感知、1 kHz 高速波形与 RTT 结构化解码统一放进 VS Code 与命令行工作流中，主要为了解决平时调试 STM32 时遇到的一些痛点：

- 工程开启 `-O2` 优化后，常规调试器经常单步乱跳、局部变量看不准或内联栈帧断掉；
- 调试控制算法/电机/实时系统时，既想打断点、看 HardFault 和 FreeRTOS 任务栈，又不想停机，希望能直接在 VS Code / 浏览器里一边跑一边看 Live Watch、1 kHz 高速波形（Timeline）和 RTT 日志；
- 大一点的 ELF 每次启动调试都要重新加载半天，来回改代码烧录（Build & Reload）很折磨；
- 在 Linux 和 Windows 两边切换开发时，希望能有一套一致、轻量、开源且可控的工具链。

目前日常高频使用的核心调试能力都已经打通，日常开发可以作为主力调试环境，也可以按需与 Ozone 搭配使用。项目以开源交流与分享为主（非商业软件）；受限于个人手头的硬件环境，没有的芯片和探针型号没办法逐一实测——欢迎有兴趣的朋友一起测试、反馈问题或提 PR 补充器件配置与支持！

---

## 硬件与平台验证现状

| 项目 | 当前状态 | 说明 |
|---|---|---|
| **操作系统** | Linux x64 / Windows x64 | 均已支持并实测；Linux 下继续保留零开销路径与 mmap，Windows 走独立条件编译适配 |
| **J-Link 探针** | 正式可用（V9 实测通过） | 其余型号理论上兼容，支持 HSS 1 kHz、原生 RTT、FlashBP 与 Ozone 并连 |
| **`probe-rs` 探针** | 正式可用（ST-Link / CMSIS-DAP v2） | 支持 SWD 调试、差分烧录、HostPoll 与无 RTT 空转 |
| **XR-DAP-S3（有线 / 1:1 无线）** | 正式可用 | 守护进程独占、无线 1:1 体验良好，支持硬件高速采样、USB 4 深度流水线与同句柄差分烧录（UID 已映射 STM32 系列） |
| **XR-DAP Wi-Fi TCP（`tcp:` / `mdns:`）** | 测试功能（Preview） | 速率较慢且受网络抖动影响较大，仅作测试功能提供；`HALTD_XRDAP_TCP_DEPTH` 默认 `1` |
| **RMLINK-S3 / Wi-Fi 配网写入** | 暂未适配 | 尚未暴露多槽位管理/扫描/配对/切槽，暂不提供 Wi-Fi 配网写入 |
| **STM32F1（F103C8）** | 已实测通过 | 调试、HSS、RTT、Fault、FreeRTOS 全流程验证 |
| **STM32G4 系列** | 已实测通过 | 内置 [devices/stm32g4.yaml](devices/stm32g4.yaml) |
| **STM32H72x / H73x（H723）** | 已实测通过 | 内置 [devices/stm32h7.yaml](devices/stm32h7.yaml) |
| **STM32H74x / H75x** | 配置已内置，待充分实测 | 已根据手册编写 [devices/stm32h74.yaml](devices/stm32h74.yaml)，缺少对应实机全面验证 |
| **其他 Cortex-M / STM32** | 可基础连接 | 可正常连探针与调试，暂未内置 `DBGMCU` 低功耗调试与 `freezeOnHalt` 外设冻结配置 |

> 如果你想验证自己手头的板子或探针，仓库里自带基准工具 `jlbench`（见 [J-Link 实测特性与注意事项](docs/jlink-notes.md)），也欢迎提 PR 补充 `devices/*.yaml`。

---

## 核心功能

- **源码级调试（DAP）**：针对 `-O2` 优化代码做了专门的单步与内联虚拟栈帧处理；支持条件断点、命中次数、日志点、DWT 硬件数据断点，以及 `F6` 一键 Build & Reload（仅擦写变化扇区并自动重绑断点）。
- **HardFault 自动拦截与译码**：发生异常时在入口第一时间暂停，自动解析 `CFSR` / `HFSR` / `MMFAR` / `BFAR` / `AFSR`，并在调用栈中跨过 `<exception N>` 直接定位到出错代码行。
- **FreeRTOS 感知**：直接从 DWARF 信息读取 TCB 与任务链表布局（支持 CM3 / CM4F），无需硬编码偏移，可查看任务状态、优先级、剩余栈高水位及各任务独立调用栈。
- **不停机变量与波形采样**：
  - **Live Watch**：默认停靠底部 Panel（支持标题栏 **Pop out** 弹出为独立编辑区标签页并与源码分栏），采用 Ozone 风格多列树表分列展示变量名、当前值（紧跟可点击的 `auto`/`dec`/`hex` 格式字样）、类型、地址与速率；断点停机时自动在顶部显示 **`Locals — #k func()`** 当前栈帧变量分组（支持 Pin、改值与运行态 `stale` 对照）；**未调试时也能自动解析 `.haltd/project.yaml` 中的 ELF 离线展开结构体/数组布局（显示 `—`）**；支持变动高亮、ELF 自动补全、动态指针/算术表达式、DWT 硬件观察点，以及调试期源码免框选 **`Ctrl+W`** 加入 Live Watch、**`Ctrl+G`** 加入 Timeline。
  - **Timeline（HSS / 轮询 / RTT + 5 分钟滚动保留 + 离线回放）**：最高 1 kHz 高速采样（超出探针 HSS 带宽预算的信号自动降级为轮询），采用仿 Ozone Timeline / Data Graph 的多轨道同步示波器 UI；连接探针即自动将采样流式分段落盘至 **`.haltd/recordings/rolling/`**（默认保留最近 5 分钟，意外拔线/断连自动封存保底，支持一键固化与在 WebUI / `Haltd: Open Timeline` 离线回放）；并支持鼠标缩放/游标、拖拽分组、工作区**预设组**（`.haltd/timeline-presets.json`，支持**未调试时先在 C/C++ 编辑器或 Live Watch 右键加入并在开调后自动加载**）、深浅色主题、`.hlrec` 流式录制与智能 CSV/PNG 导出。
- **CLI 自动化与 AI 闭环 Skill（零 MCP）**：全量支持 `--json` 输出、统一退出码与 `POST /api/rpc` 守护进程透明转发；在 `.haltd/project.yaml` 配置后支持**零参数自动继承** `device`/`elf`/`interface`/`speed`/`serial`/`dll`（`haltd project init`、`project`、`probe list|udev|xrdap`、`devices --describe`、`symbols --inspect|--sizes|--map`、`flash`、`read`、`write --yes`、`halt`/`go`/`reset`、`break-at --locals`、`wait-for`、`assert`、流式落盘 `capture --allow-partial`、`record list|save|export|prune`、`export`、`rtt`、`rpc`、`info --fault`），并通过 `haltd skill install|check|update` 支持主流 Agent 与自定义路径安装及版本同步校验。
- **Haltd 信息面板（配置与内存 Map 可视化）**：位于左侧活动栏的独立侧边栏（不依赖调试会话），提供自动枚举/刷新的探针与 ELF 选择栏、符号表式 `freezeOnHalt` 外设选择器，以及基于 ELF `PT_LOAD`（LMA/VMA 双计）与 DWARF 编译单元的存储区进度条与可钻取 Treemap。
- **RTT 终端与多通道 WebUI**：VS Code 端支持多通道选择与可选 `haltd.rtt.localEcho`；WebUI 提供每通道 50k 行客户端环形缓存（切换不丢历史）、虚拟滚动、ANSI 彩色渲染、级别/正则过滤与 `.log` 导出；同时支持按通道名自动匹配 ELF 结构体与文本 `key=value` 数值入图。
- **官方 `.haltd/` 数据目录与一键工程配置**：`.haltd/` 作为跨 CLI / Daemon / WebUI / VS Code 的唯一配置与数据真相源（`project.yaml` 团队共享，`local.yaml` 存放个人 `serial`/`dll` 并与 `recordings/`、`runs/`、`state.json` 一并自动列入 `.haltd/.gitignore`）；运行 `Haltd: Configure Project` 生成 `.haltd/project.yaml` 与极简 `.vscode/launch.json` 入口，并在 `.haltd/project.yaml` 与 `launch.json` 中均提供器件补全、悬停提示、未知型号警告及 `Haltd: Select Device`。
- **CMSIS-SVD 自动拉取缓存与外设视图**：未手工配置 `svd` 时自动从 `Open-CMSIS-Pack` / `cmsis-svd-data` 官方仓库拉取并本地缓存复用（同时兼容本机 Ozone / ST 工具链 SVD），自动屏蔽带读副作用的寄存器（如 `DR` / `RDR` / `RXDR`），并支持按位段读改写。
- **C++ 类型美化（Visualizer）**：内置支持 `units`、`Eigen::Matrix` / `Quaternion`、`std::array` / `std::tuple` / `std::optional` / `std::variant` / `std::span` / `std::string_view` 等类型，支持通过 Lua 自定义项目规则。

---

## 快速安装与使用

### 方式一：直接使用发布包（推荐）

从 Release 获取对应平台的包：
- **Linux x64**：`haltd-<版本>-linux-x64.vsix` + `haltd` 二进制
- **Windows x64**：`haltd-<版本>-win32-x64.vsix` + `haltd.exe` 二进制

前置只需 **VS Code（≥ 1.90）**（使用 J-Link 后端时另需安装 **SEGGER J-Link 驱动**；`probe-rs` / `XR-DAP` 无需 J-Link DLL），在 VS Code 中安装 `.vsix`（插件已内置后端可执行文件），无需本机装 Rust 或 Node.js。

详细配置、快捷键、`.haltd/project.yaml` / `local.yaml`、`launch.json`、5 分钟滚动录制与 CLI 说明见 **[使用手册](docs/usage.md)**。

### 方式二：从源码构建

构建依赖：Rust 工具链（`rust-version = 1.89`）、Node.js / npm（`webui/` 内嵌前端与 `vscode-ext/` 需要），运行夹具单元测试还需 `arm-none-eabi-gcc`（没有时相关测试自动跳过）。

**Linux x64**：

```bash
# 1. 先构建 Web UI（server 会在编译期把 webui/dist 内嵌进二进制）
cd webui && npm ci && npm run build && cd ..

# 2. 构建并安装 haltd 到 ~/.cargo/bin
cargo install --path bins/haltd --locked

# 3. 构建 VS Code 扩展（可选）
cd vscode-ext && npm ci && npm run build && cd ..
```

**Windows x64（PowerShell）**：

```powershell
# 需要 Rust (MSVC) 与 Node.js，一键打包到 release/
powershell -ExecutionPolicy Bypass -File scripts\release-windows.ps1
```

---

## 文档索引

- **[5 分钟快速上手](docs/quickstart.md)**：按 J-Link / probe-rs（ST-Link、DAPLink）/ XR-DAP 三条路径快速跑通安装、配置与调试。
- **[Haltd 信息面板说明](docs/info-panel.md)**：探针/芯片/ELF 即时选择器、`freezeOnHalt` 符号表式外设选择与 `PT_LOAD` 内存 Map 可视化。
- **[WebUI 导览（时间轴与 RTT）](docs/webui.md)**：时间轴示波器快捷键、多通道缓存 RTT 面板与中英文切换。
- **[常见问题与故障排查](docs/troubleshooting.md)**：按现象定位驱动、连接、断点、SVD 与 RTT 问题。
- **[使用手册（全量参考）](docs/usage.md)**：完整配置项、`.haltd/project.yaml` / `local.yaml`、Lua 美化器、CLI、AI 闭环 Skill 与实战案例。
- **[架构设计文档](docs/DESIGN.md)**：总体架构、核心模块设计（符号索引、`-O2` 单步、HSS 调度与时钟同步、RTT 解码、TSDB）、DAP / WebSocket 协议与配置文件规范。
- **[WebSocket / HTTP JSON-RPC 协议规范](docs/ws-protocol.md)**：`ws://127.0.0.1:47110/ws`、`POST /api/rpc`、全量 RPC 方法、二进制帧格式、Python 示例与第三方 IDE 接入指南。
- **[HLREC v2 / HLIDX v2 录制格式规范](docs/hlrec-format.md)**：`.hlrec` v2 帧编码（Raw SoA / Delta-of-Delta + Gorilla）、`.hlidx` 64 字节摘要金字塔、`manifest.json` 分片清单与零拷贝 Python 读取脚本（[`scripts/hlrec_reader.py`](scripts/hlrec_reader.py)）。
- **[J-Link 实测特性与注意事项](docs/jlink-notes.md)**：开发过程中实测出来的 J-Link 行为与坑（SWD 分频、HSS 超预算降频、`JLINKARM_SetWP` 清空 `DEMCR`、RTT 复位残留、Windows 代码页等），以及 `jlbench` 实测方法。
- **[XR-DAP 实测特性与注意事项](docs/xrdap-notes.md)**：XR-DAP-S3 有线/无线 1:1 实测现象与根因（无线 20 dBm 发射在弱 Type-A 供电下触发 `ESP_RST_BROWNOUT` 欠压重启与雷电口/双线对照、STM32H7 复位默认 `PA13 = Very High` 飞线振铃失步 A/B/A 实测、角色切换与 `0xFF` 退窗保护）。
- **[变更日志](CHANGELOG.md)**：各版本新增能力、迁移说明与已知限制。
- **[开源许可证](LICENSE)**：项目本身采用 Apache-2.0 License；运行时通过动态加载调用用户本机安装的 SEGGER J-Link 驱动库（`libjlinkarm.so` / `JLink_x64.dll`），使用 J-Link 驱动需遵守 SEGGER 对应的许可协议。

---

## 开发与测试

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

绝大多数单元测试基于内置的 `probe-mock` 运行，无需连接真实硬件即可验证。
