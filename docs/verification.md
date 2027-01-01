# Haltd 硬件与平台验证

本页记录代表性证据，方便对照自己的环境。可以直接用手头的硬件按[快速上手](quickstart.md)试用。探针可用能力以实际后端及连接时的能力查询为准。

## 探针与传输

`haltd tool pack-matrix --json` 输出识别（`identify`）、连接（`connect`）、UID（`uid`）、调试（`debug`）和烧写（`flash`）五轴的验收状态。同一份[代码数据](../crates/catalog/src/pack.rs)也用于 RPC 和信息面板。发布版命令反映该构建携带的状态。

| 探针路径 | 选型时需要知道的能力 | 代表性证据 |
|---|---|---|
| J-Link | 原生 RTT、HSS、FlashBP 取决于型号和库能力。 | [V2-HIL-01](#v2-hil-01)、[J-Link 实测笔记](jlink-notes.md) |
| `probe-rs`，ST-Link / CMSIS-DAP v2 | 内置后端，支持主机轮询。各探针各自记录五轴结果。 | [V2-HIL-02](#v2-hil-02) 为 ST-Link 组合 |
| XR-DAP，有线 / 1:1 无线 | 由守护进程持有探针，支持 ProbeTimed 路径。 | [XR-DAP 实测笔记](xrdap-notes.md)记录各传输的行为和测量条件。 |
| XR-DAP，Wi-Fi TCP | 预览路径，速率和延迟受链路影响。 | 单独记录 TCP 条件。 |

## MCU 与板卡

| 芯片或配置 | 范围 | 证据 |
|---|---|---|
| STM32F103C8 | 在 F103 测试板上完成源码调试、采集、RTT、重载和长稳等场景。ST-Link V2 另有单步、轮询和重载烟测。 | [V2-HIL-01](#v2-hil-01)、[V2-HIL-02](#v2-hil-02) |
| STM32G4、STM32H72x/H73x | [G4](../devices/stm32g4.yaml)、[H7](../devices/stm32h7.yaml) 内置配置。J-Link 笔记另列 G4、H723 上的历史观测。 | [J-Link 实测笔记](jlink-notes.md) |
| STM32H74x/H75x | [内置器件配置](../devices/stm32h74.yaml)。 | 配置覆盖，完整功能验收按芯片与板卡记录。 |

## 平台和客户端

| 环境 | 已记录的检查 | 证据 |
|---|---|---|
| Linux x64 | Rust、WebUI 和 VS Code 扩展自动化检查，另有 J-Link 与 ST-Link 真机记录。 | [CI](../.github/workflows/ci.yml)、[V2-HIL-01](#v2-hil-01)、[V2-HIL-02](#v2-hil-02) |
| Windows x64 | Rust 与扩展都有原生 Windows CI。桌面安装、USB 驱动和实板工作流按具体 VSIX 另记。 | [CI](../.github/workflows/ci.yml) |
| Winc 0.4.0，Linux | 验证 Attach，以及向配对 WebUI 的 Live Watch 和 Timeline 添加表达式。 | [V2-IDE-01](#v2-ide-01) |

## 证据摘要

以下历史记录的适用范围为各自测试所用的构建与硬件。性能测量和本仓库可复跑的入口见[性能与回归](performance.md)。

### V2-HIL-01

2026-12-28，Linux x64，J-Link V9，SWD，STM32F103C8，`screen` 工程的 `O2Debug` / `O2ReloadAlt`。v2 切换前的历史集成构建记录了优化单步、硬件与 Flash 断点、受控 Reload、运行态拔线和烧写中途拔线或断电后的恢复。实板换目标是单独场景。

30 分钟长稳使用预览构建 `f258d09`、4 MHz、10 路 HSS、RTT 和多客户端。记录约 1,804 万点，`recorderDropped=0`，J-Link FIFO 报告 `hssLost=118`。探针层与记录层分别计数。该行是历史交接摘要，原始录波和当时的专用脚本是本地试验产物。

### V2-HIL-02

2026-12-28，Linux x64，ST-Link V2 / `probe-rs`，1.8 MHz SWD，STM32F103C8，`O2Debug` / `O2ReloadAlt`。用 `f258d09` 做切换前桥接对照，识别、连接和 UID 有实板证据，另跑过硬件断点、`-O2` 单步、4 路 100 Hz 轮询、受保护重载和原片逐字节恢复的烟测。当前五轴仍由 `pack-matrix` 按范围给出。

### V2-IDE-01

2027-01-01，Winc 0.4.0 配合包含工作台配对改动的 Haltd 开发构建，Linux，J-Link + STM32F103C8T6。使用仓库的[示例配置](../winc-ext/examples/run.json)验证 Attach 和表达式发送。

## 贡献新证据

Issue 适合记录使用问题，附版本或构建、系统、探针及传输、芯片/板卡、复现步骤和报错即可。小众芯片适配欢迎由有实板的贡献者提 PR。说明采用何种器件配置或 Chip Pack、实际验证了哪些操作、固件构建与探针设置。维护者分配一个证据 ID 供探针、MCU 和平台记录共用。公开摘要省略探针序列号、设备 UID 和私有路径。
