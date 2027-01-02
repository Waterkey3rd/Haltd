# Haltd 架构与设计文档

> **中文** | [English](DESIGN.en.md)
>
> 代码注释中的 `DESIGN §x` 引用均指向本文档对应章节。

---

## 目录

1. [定位与目标](#1-定位与目标)
2. [设计输入与目标工程假设](#2-设计输入与目标工程假设)
3. [功能范围](#3-功能范围)
4. [总体架构](#4-总体架构)
5. [模块详细设计](#5-模块详细设计)
6. [对外协议](#6-对外协议)
7. [配置文件](#7-配置文件)
8. [VS Code 扩展](#8-vs-code-扩展)
9. [其他编辑器集成](#9-其他编辑器集成)
10. [固件侧约定](#10-固件侧约定)
11. [性能目标与预算](#11-性能目标与预算)
12. [仓库结构](#12-仓库结构)
13. [测试策略](#13-测试策略)
14. [附录](#14-附录)

---

## 1. 定位与目标

**Haltd 是开源通用嵌入式调试内核**，以常驻守护进程提供标准 DAP 和 HTTP/WebSocket 数据通道。设计目标是低 CPU 与内存开销、轻量部署、高性能控制与分析，以及深度固件调试。当前调试引擎支持 Cortex-M，STM32 是主要使用场景。数据和扩展契约保留架构中立的边界，各硬件组合的证据见[验证记录](verification.md)。

### 1.1 解决的核心痛点

| 痛点 | 根因 |
|---|---|
| 编辑器与调试器割裂 | 改代码编译后需在外部 GUI 调试器中重新加载 ELF 与配置 |
| 大型 C++ 固件加载缓慢 | 百 MB 级 DWARF（模板密集）每次启动都会全量解析 |
| `-O2` 构建单步与变量体验差 | 行内多地址、大量内联函数、无帧指针与局部变量寄存器化 |
| 实时观测与调试难兼顾 | 希望在不暂停控制循环的前提下同时看变量、波形与结构化 RTT |

### 1.2 核心目标

- **G1**：在 VS Code 及兼容 DAP 的编辑器中完成源码级调试（断点、条件/数据断点、`-O2` 单步、调用栈、局部变量、寄存器、SVD 外设寄存器、HardFault 诊断、FreeRTOS 任务感知）。
- **G2**：提供 **Live Watch**（经 `ControlBroker` 仲裁的带版本戳读取与受限调参，含停机栈帧变量 `Locals — #k func()` 与离线 ELF 布局检查）与 **Timeline**（HSS / ProbeTimed 1 kHz 采样 / 自动轮询降级 / RTT 解码统一时间轴，2 分钟热内存环 + 显式不可变 **HLREC v3 Run**、离线只读视图与算子分析）。
- **G3**：支持 Build & Reload（`F6`）增量烧录并热重载符号，不重连探针、自动重绑断点与观测项。
- **G4**：在 **RelWithDebInfo（`-O2 -g`）** 优化构建下保持完整可用的调试与表达式求值体验。

[字节流与跨架构调试复审](streams-and-targets.md)记录当前 RTT 数据完整性风险、共享流接口和未来 RISC-V 接入边界。

[指令步进与反汇编](disassembly.md)复用会话控制器和引擎，独立插件按需解码快照。

### 1.3 不做的部分

- ETM 指令跟踪、代码覆盖与功耗曲线（硬件依赖 J-Trace / 专有探针）。
- SWO（ITM / PC 采样）：目标板 SWO 引脚可能被外设复用，`probe-api` 仅预留 `SwoApi` 扩展接口。

---

## 2. 设计输入与目标工程假设

架构设计基于以下典型嵌入式工程特征：

| 维度 | 假设与特征 | 对架构的影响 |
|---|---|---|
| MCU / 内核 | ARM Cortex-M3 / M4F / M7（如 STM32F1 / G4 / H7，540 MHz 主频下 32 位 `DWT_CYCCNT` 约 7.95 s 回绕） | 默认按典型 8 个 FPB 断点比较器、4 个 DWT 比较器规划资源；时间同步与周期计数必须处理 32 位回绕 |
| 构建与优化 | C/C++ RelWithDebInfo（`-O2 -g`、`-ffunction-sections`、常见 `-fno-rtti -fno-exceptions`） | 需专门处理行内多地址、内联虚拟栈帧、无帧指针与 `<optimized out>`（§5.4、§5.5.3） |
| 调试信息规模 | DWARF 5（含 `.debug_loclists`、`.debug_rnglists`、`.debug_line_str`、`.debug_frame`），ELF 体积可达百 MB 级且可能无 `.debug_names` | 符号引擎必须采用 `mmap` + 内容哈希落盘缓存 + `rayon` 并行建索引 + 按需懒解析（§5.3） |
| RTOS | 裸机或 FreeRTOS（`ARM_CM3` / `ARM_CM4F` / `ARM_CM7` port），无需额外改写固件源码 | 任务状态与寄存器上下文布局全部由 DWARF 结构体信息动态推导（§5.5.6） |
| SWO 引脚 | 假设首块目标板无可用 SWO 引脚（如被 SPI 复用） | 不依赖 SWO 进行数据采样，实时数据统一走 AHB-AP / HSS 与 RTT |
| 调试探针 | J-Link、`probe-rs` 或 XR-DAP | 探针接口暴露各后端自己的能力，由 Actor 串行调用当前探针，具体组合见[验证记录](verification.md)。 |

---

## 3. 功能范围

| # | 能力 | Haltd 的实现方式 | 所在模块 |
|---|---|---|---|
| F1 | 源码断点、函数断点 | DAP `setBreakpoints` / `setFunctionBreakpoints`；优先使用 FPB，超出后按配置使用 Flash 断点 | `engine/breakpoints` |
| F2 | 运行控制、源码单步（over / into / out） | 适配 `-O2` 优化代码与内联调用的混合单步算法（§5.5.3） | `engine/step` |
| F3 | 调用栈（含异常帧与内联帧） | 基于 `.debug_frame` CFI 回溯，识别 `EXC_RETURN` 插入 `<exception N>` 帧并展开内联虚拟帧 | `symbols/unwind` |
| F4 | Local Data | DWARF location list 按当前 PC 求值，寄存器变量分配合成地址，不可求值时显示 `<optimized out>` | `symbols/loc` |
| F5 | Global / Watched Data（不停机刷新） | Live Watch：经 `ControlBroker` 仲裁的 `read.ram` 与主控授权 `param.write`；支持断点栈内变量与离线 ELF 静态检查 | `server/runtime`, `vscode-ext` |
| F6 | Data Sampling + Timeline | 优先 1 kHz HSS / ProbeTimed 分块采样，超预算自动降级轮询；WebUI 双 Canvas 多轨道示波器 + 后端实数 FFT 频谱 | `sampler`, `tsdb`, `analysis`, `webui` |
| F7 | Terminal（RTT） | J-Link RTT 引擎；上行观察在终端与 WebUI 共享，下行共用 `stream.send` | `rtt`, `server/dap` |
| F8 | 下载与 ELF 热重载 | 受保护 Build & Reload（`F6`）：UID 校验 + 增量擦写变化扇区，并行重建符号索引，失败锁定隔离 | `engine`, `server/dap` |
| F9 | RTT 数据解析入 Timeline | 支持零配置 ELF 结构体 / `key=value` 自动解码，以及 `rtt.yaml` 声明的 `text` / `text-regex` / `struct` / `systemview` | `rtt/decode` |
| F10 | 条件断点、命中计数、日志点 | 命中暂停后由后端浅层回溯快速求值，不满足条件则自动恢复运行 | `engine/conditions` |
| F11 | 数据断点（Watchpoint） | 直接写 CoreSight DWT 比较器，对应 DAP `dataBreakpoints` | `engine/breakpoints`, `probe-jlink` |
| F12 | CPU 寄存器（含 FPU） | Variables 视图提供 Registers 作用域（r0–r15、xPSR、MSP/PSP、PRIMASK/BASEPRI/FAULTMASK/CONTROL、FPSCR、s0–s31） | `engine/session`, `server/dap` |
| F13 | 外设寄存器（CMSIS-SVD） | `svd` crate 解析 SVD 文件（含继承、`derivedFrom`、`dim`、`cluster`），自动保护读副作用寄存器 | `svd`, `engine`, `vscode-ext` |
| F14 | Memory 窗口 | 实现 DAP `readMemory` / `writeMemory` | `server/dap`, `engine` |
| F15 | 故障分析（Fault） | `DEMCR` 向量捕获在入口暂停，译码 `CFSR`/`HFSR`/`MMFAR`/`BFAR`/`AFSR` 并跨异常帧定位源码行 | `engine/fault` |
| F16 | 周期计数 | 每次暂停读取 `DWT_CYCCNT` 差值并换算微秒（含 32 位回绕检测） | `engine/session` |
| F17 | RTOS 任务感知（FreeRTOS） | 识别任务状态、优先级、栈高水位（`0xA5` 扫描）与每任务独立调用栈 | `engine/rtos` |
| F18 | 表达式求值、零 Lua 类型美化 | 优先级爬升 C/C++ 表达式求值器 + 纯 Rust / YAML 声明式美化与 Chip Pack 校验 | `symbols/expr`, `catalog` |
| F19 | 显式 HLREC v3 Run、离线分析与导出 | 不可变 `.hlrec3` 分片（`blake3` 封存 + 原子 `run_manifest.json`）、离线 Bundle v1、独立只读 `view.*`、只读算子/差异分析（`operator`）、流式 CSV/JSONL 与 PNG 截图导出 | `run`, `operator`, `tsdb`, `server`, `haltd`, `webui` |
| F20 | 离线状态快照 | 暂未实现 | — |
| F21 | 类 `.jdebug` 自动化脚本 | 暂未实现；官方项目配置通过 `.haltd/project.yaml`（+ gitignored `.haltd/local.yaml`）声明，自动化通过零参数 `--json` CLI（`POST /api/rpc` 转发）与内嵌 AI Skill（`skills/haltd/`）完成 | `engine/project`, `haltd`, `skills/haltd` |
| F22 | 反汇编、指令级单步 | Cortex-M，解码器可选 | [可选插件与引擎设计](disassembly.md) |
| F23 | ETM 指令跟踪、代码覆盖 | 不做 | — |
| F24 | 功率曲线 | 不做 | — |
| F25 | SWO（ITM / DWT 跟踪） | 当前不做；`probe-api` 预留 `SwoApi` trait | `probe-api` |

---

## 4. 总体架构

```
┌────────────────── VS Code 扩展 (TS) ─────────────────┐    ┌──── CLI (`haltd`) / 其他 DAP / 浏览器 ────┐
│ DebugAdapterDescriptorFactory │ 编辑器原生交互薄壳    │    │ haltd --json (`POST /api/rpc` 或直连)     │
│ Peripherals & FreeRTOS Views  │ Device Assist        │    │ nvim-dap (stdio) │ 浏览器 /timeline,/rtt,  │
│ Webview 容器 (复用 webui Preact / CanvasPlot 视图)    │    │                  │        /watch,/info     │
└──────┬──────────────────────────────┬────────────────┘    └───────────┬──────────────────┬────────────┘
       │ DAP (`haltd dap` stdio↔TCP)  │ WebSocket / HTTP                │ DAP (stdio)    │ WS/HTTP
       ▼                              ▼                                 ▼                ▼
┌───────────────────────────────── haltd v2 后台常驻进程 (Rust) ──────────────────────────────┐
│  server:    DAP 服务 (TCP 47211) │ HTTP 静态页面 & WebSocket/HTTP JSON-RPC/二进制 (TCP 47210)│
│             V2Runtime + 入口闸门 (entry_gate) + RunService + 唯一 HardwareExecutor 缝隙      │
│  protocol:  唯一 wire/DTO 协议契约 (`haltd-protocol`) → webui/src/protocol.ts 唯一 TS 真源   │
│  contracts / session: 单一硬件仲裁 `ControlBroker`、受限调参、受控工具事务与强类型会话戳       │
│  ────────────────────────────────────────────────────────────────────────────────────────── │
│  engine:    会话状态机 │ 断点/DWT │ -O2 单步 │ Fault │ FreeRTOS │ SVD │ `.haltd/` SSOT 读写 │
│  sampler:   HSS/ProbeTimed 块规划与降级 │ 时钟同步 │ DisconnectTracker 断连检测              │
│  rtt:       RTT 发现与轮询 │ 解码器 (auto-struct / auto-text / text / regex / struct / sysview)│
│  tsdb:      2 分钟热环形缓冲 │ 64B 摘要金字塔 │ 流式 CSV/JSONL 水位线导出                    │
│  run / operator: 不可变 HLREC v3 Run │ 离线 Bundle v1 │ 跨版本兼容语料 │ 只读算子与 Diff     │
│  analysis:  RealFFT / RustFFT 实数 FFT     │ 窗函数 │ Welch 平均 │ 谐波与 THD 提取         │
│  symbols:   ELF mmap + blake3 缓存 │ 并行名字索引 │ DWARF 5 懒解析 │ CFI/EXC 回溯 │ 表达式   │
│  catalog:   零 Lua 声明式类型美化 (units/Eigen/std/etl + .haltd/visualizers.yaml) │ Pack 矩阵│
│  ────────────────────────────────────────────────────────────────────────────────────────── │
│  probe-api (ProbeActor P0..P4)  ←──  probe-jlink / probe-probers / probe-xrdap             │
│                                                  └──  probe-mock  (内存仿真 & 断连/回放测试)  │
└──────────────────────────────────────────────────┬──────────────────────────────────────────┘
                                                   │ libloading (libjlinkarm.so / JLink_x64.dll)
                                                   ▼
                                         J-Link 探针 ── SWD/JTAG ── Cortex-M MCU
```

### 4.1 关键设计决定

| 决定 | 理由 |
|---|---|
| 后端**常驻运行**，不随单次 DAP 会话启停 | 跨调试会话复用探针连接与已加载的 `SymbolDb`，Reload / 二次启动免重连与重解析 |
| **控制流走 DAP，高频数据流走 WebSocket** | 编辑器原生支持 DAP 做断点/单步/栈帧；1 kHz 波形、RTT 与实时 Watch 不受 DAP 请求-响应队列阻塞 |
| **WebUI 内嵌于二进制中**（`rust-embed` + `axum`） | VS Code Webview iframe 与外部浏览器共享同一份 `webui/` 构建产物 |
| **单线程 `ProbeActor` 独占探针调用** | J-Link DLL 未声明线程安全；集中在一个线程并通过 5 级优先队列调度可避免高频采样阻塞单步 |
| **ELF 索引按内容 `blake3` 哈希缓存** | 首次并行建索引后落盘缓存，后续加载跳过全量 DWARF 扫描 |
| **所有时序数据共享同一 `Tsdb` 时间原点** | HSS、轮询、RTT 遥测与 Halt/Resumed/Fault/Reload 事件统一采用自后端启动以来的纳秒时间戳，前端可直接对齐绘制 |
| **统一协议契约与共享核心层（SSOT）** | `crates/protocol` 定义全部 wire 常量、退出码与 DTO，`webui/src/protocol.ts` 作为唯一 TypeScript 源（`vscode-ext/src/shared/protocol.ts` 仅重导出）；工程配置（`engine::project`）与 HLREC v3 导出（`haltd_run::export`）在 CLI / Daemon 间单实现共享 |
| **无探针常驻 Daemon** | 守护进程可脱离探针启动（`haltd serve --ensure`），在未连硬件时提供工程发现、ELF 符号分析、器件目录、预设读写、Pack 矩阵与历史 Run 离线分析 |
| **本地回环与 Origin 隔离** | DAP（47211）与 HTTP/WS（47210）仅绑定 `127.0.0.1`；WS 握手校验 `Origin` 仅允许 `127.0.0.1` / `localhost` 或无 Origin 的本地原生客户端 |

### 4.2 进程与生命周期

- **`haltd serve`（与 `--ensure`）**（默认 HTTP/WS 端口 `47210`，DAP 端口 `47211 = DEFAULT_PORT + 1`）：后台守护进程，持有 `V2Runtime`（`ControlBroker` + `RunService`）、`Session`、`Sampler`、`Rtt`、`ControlBus` 与 `Tsdb`。**可脱离硬件探针独立拉起**（`haltd serve --ensure`），供 CLI / VS Code 离线调用 `project.discover`、`symbols.*`、`devices.list`、`timeline.presets.*`、`run.list / summary`、`view.*`、`analyze.*`、`pack.*` 等离线服务。
- **`haltd dap`**（`crates/server/src/bridge.rs`）：编辑器直接启动的轻量 stdio ↔ TCP 47211 转发桥。若连接 47211 失败，自动以脱离父进程的方式拉起 `haltd --log info serve --dap-port <port>` 并把日志写入缓存目录下的 `serve.log`，并在连接前通过 `/api/identity`（`channel: "v2"`, `protocolVersion: 2`, `buildId`）完成身份握手。
- **单一硬件仲裁与 CLI/Web 共存**：同一时刻仅允许一个主控（DAP）持有排他执行控制权；WebSocket/HTTP 客户端通过 `ControlBroker` 仲裁接口（`control.request`、`param.request`/`write`、`read.ram`、`plan.*`、`run.*`、`tool.*`）与主控协作，已退役的无仲裁直接读写/控制 RPC 一律在 `entry_gate` 被拦截并记录审计。
- **空闲生命周期（`IdleTracker`）**：默认 `--idle-exit-secs 30`（设为 `0` 可长期常驻）。DAP 控制端断开后仅当存在显式活跃 Run 时保活探针；普通调试断开后即释放探针并保留内存热环与离线视图服务。

### 4.3 微内核边界

[微内核契约](architecture.md)说明硬件所有权、Plan / Session / Run / View、过载边界和扩展职责。接入客户端、探针或分析功能时按这些边界设计。[扩展案例](extension-cases.md)沿 Git 历史追溯真实取舍和回归。

---

## 5. 模块详细设计

### 5.1 `probe-api`：探针抽象

定义与硬件探针厂商解耦的公共接口与目标特征类型（`crates/probe-api/src/lib.rs`）：

- **`Probe` trait**（`Send`）：
  - 连接与信息：`info() -> ProbeInfo`、`connect(&ConnectCfg) -> Result<TargetInfo>`、`disconnect()`
  - 运行控制：`halt()`、`resume()`、`step_instr()`、`reset(ResetKind::{Normal, Core, Pin}, halt_after)`、`is_halted()`
  - 寄存器与内存：`read_core_regs(&[Reg], &mut [u32])`、`write_core_reg(Reg, u32)`、`read_mem(addr, buf, AccessWidth)`、`write_mem(addr, data, AccessWidth)`
  - 断点：可选 `breakpoint_hook()`，否则使用 FPB；监视点使用 DWT。
  - 烧录：可选 `flash_backend()`。
  - 可选子能力：`hss() -> Option<&mut dyn HssApi>`、`rtt() -> Option<&mut dyn RttApi>`、`swo() -> Option<&mut dyn SwoApi>`
  - 扩展与诊断：`exec(cmd)`、`set_speed(khz)`、`call_stats() -> CallStats`
- **`ProbeExt`**：为所有 `Probe` 自动提供 `read_u32`、`write_u32`、`modify_u32` 读改写辅助。
- **`targets`**：`TargetRegistry` 提供器件、封装别名和内存图；`devices/*.yaml` 是可选的 `TargetOverlay`，只补充 `postConnect`、低功耗和 `freezeOnHalt` 等板级策略。没有 overlay 不影响连接，已命中的无效配置必须报错。

#### 5.1.1 目录、选型与会话所有权（0.10.1）

```sh
haltd devices --source probe-rs --filter STM32H743IIT6 --json
haltd probe list --json
haltd info --probe probe-rs --serial <selector> --device STM32H743II --json
```

1. **先查目录。** `devices.list` 和 `haltd devices` 共用搜索逻辑。默认 `all` 按型号合并来源，`jlink` 只查 DLL，`probe-rs` 不加载 DLL。`sources` 是元数据来源，不代表可连接或可烧录。`matchKind` 区分精确型号、封装、系列和模糊匹配。上例命中 `matchedPackage=STM32H743IITx`。VS Code 优先查守护进程，其次调用 CLI；内置快照不能推导封装别名。
2. **再选探针和目标。** `probe.list` / `haltd probe list` 只枚举，不连接目标；未知占用状态为 `null`。选择在 `server::probe_factory` 收口，歧义时要求显式指定。CLI 转发前核对显式指定的型号、后端和序列号或选择器。通用后端连接只接受精确型号或唯一封装，不猜型号。J-Link 将原始器件名传给 DLL。
3. **按实际能力工作。** `session.status` 和 `info --json` 给出实际探针和 `capabilities`。通用后端使用 HostPoll 和 FPB；不支持 FlashBP、HSS 或原生 RTT，不启动 RTT 读取线程。暂不引入自研 RTT。XR-DAP（0.10.2）由 haltd 独占，其他工具通过 haltd 访问，不走 USB/IP 或外部代理进程。
4. **同步断点状态。** probe-rs 在连接和释放时可能清空硬件断点（`clearsHwBreakpoints`）。外部调试器需自行重设。会话期间，DAP 约每 500 ms 核对已放置的通用 FPB 槽位；槽位被清空或改写时发送 `breakpoint` / `changed`，全部位置失效则 `verified=false`。读失败不误报，不自动抢回槽位，客户端重新下发请求才重设。外部运行与停止沿用 `continued` / `stopped`。这不是与第三方调试器双向同步断点列表。
5. **验收边界。** DAPLink（CMSIS-DAP v2）与 ST-Link 的启动、满槽、单步、Live Watch、HostPoll、ELF 下载及错误恢复留待实机验证。分发二进制时随附 NOTICE，标明未修改的 serialport 版本、MPL-2.0 条款和源码下载地址。

#### 5.1.2 XR-DAP：首条连接路径（0.10.2）

守护进程直接链接 [XRDAP-Host v0.7.1](https://github.com/Jiu-xiao/XRDAP-Host/tree/v0.7.1)。由 DAP 控制端建立会话，其他工具调用 haltd 的语义 RPC 或订阅数据流。独立 CLI 和通用 CMSIS-DAP 后端都不能接管 XR-DAP。打开前取得文件锁，释放句柄后解锁；首版保守限制为**同一临时目录下的 haltd 只持有一台 XR-DAP**，不保证跨主机互斥。

- **USB 和无线桥**：通过被动枚举获得 `usb:<完整序列号>`。已配对的 1 对 1 桥在主机侧仍是 USB。固件支持时读取当前角色和对端 UID，会话复用前核对 UID，不自动配对、扫描或切槽。Host 支持存储最多 8 个对端，**同时只有一个活动槽位**，并非 8 个并行调试会话。**`RMLINK-S3`（1 拖 8 / 多槽位管理）尚未适配。**
- **其他链路与 Wi-Fi（测试功能）**：显式指定 `serial:<串口>`、`tcp:<主机[:端口]>`（默认 3241）或 `mdns:<完整序列号>`；`haltd probe list --lan [--timeout-ms]` / `probe.list` 提供按需 mDNS 发现，默认不触网。仅用于可信网络，不试探未知串口。`haltd probe xrdap wifi status --selector usb:<SN>|serial:<port>` 提供不连接目标的只读诊断；**Wi-Fi 配网写入（`set` / `clear` / 二次认证）暂未适配**。
- **采样**：用 `SamplerState` 解码硬件帧，时间轴只用一次对时结果，缺测项不入库，正常停采先排空尾帧。10 µs 是最小请求周期，不保证能持续无损运行。USB 传输支持最多 4 深度的 `SUB_READ` 预取流水线（调试控制命令自动 fence 并保留未消费帧）；无线 1 对 1 桥在 `0xFF`、单次 RTT ≥ 25 ms 或 skip/drop 同增时退至深度 1 冷却 500 ms。TCP 传输默认深度 `1`，可通过 `HALTD_XRDAP_TCP_DEPTH=1..=4` 显式开启 FIFO 流水线与控制帧栅栏（测试功能）。Live Watch 的静态标量和 HostPoll 复用厂商批读，单项失败不丢弃相邻有效项。
- **烧录**：对 USB 传输（有线直连与已配对的 1 对 1 无线桥）以及完成身份绑定的 TCP 传输（mDNS 须精确匹配完整序列号，直连 `tcp:` 须配置 `expectedSerial`），在目录中具备烧录算法且已映射 12 字节芯片 UID 基址的 STM32 具体型号开放（当前覆盖 `STM32F1` / `F2` / `F4` / `F7` / `G4` / `L4` / `H7` 及其精确封装别名）。停采后，actor 把原句柄临时交给 probe-rs ARM 会话；`TransferBlock` 按协商包长分块（1024 B 链路最多 250 字）；FlashLoader 保留未覆盖字节、按器件目录边界校验 ELF。交回前复核对端（无线桥时）、CPUID 和芯片 UID，烧录失败不自动恢复运行，且禁止自动重连或重放写操作。`serial:` 链路与未映射目标使用 attach（或 `flash: "never"`）。不支持引脚复位、FlashBP 或原生 RTT。
- **恢复**：先封存中断的录制，只对相同序列号、相同无线对端（若有）且在连接时已校验芯片 UID 的目标做有界恢复（USB `100 / 300 / 900 ms` 退避；TCP `200 / 500 / 1500 ms` 退避，共享可取消期限，mDNS 按原序列号重解析且不跨链路回退）。设备忙、身份不符或烧录结果不确定时停止。重新采集使用新序列和新时钟，不重放写操作。
- **实测与验收边界**：已在 XR-DAP-S3 固件 0.7.0 + `STM32F103C8` / `STM32H743VG` 上完成有线与无线 1 对 1 的调试、烧录与高频采样实测（无线 1 对 1 体验良好，详见 [xrdap-notes.md](xrdap-notes.md)）；`tcp:` / `mdns:` 已有回环/故障注入单测与短窗实测，但当前较慢且受网络抖动影响较大（仅作测试功能）。物理拔插恢复与 `serial:` 链路仍待实机验证。

### 5.2 `probe-jlink`：J-Link DLL 封装

#### 5.2.1 加载方式

通过 `libloading` 在运行时动态加载 J-Link 共享库（无需编译期链接专有 SDK）：
- 查找优先级：显式 `--dll` / `HALTD_DLL` 环境变量 / `.haltd/local.yaml` `target.dll`（或 `launch.json` 覆写）→ 平台默认路径：
  - Linux：`/opt/SEGGER/JLink/libjlinkarm.so` → 系统库路径 `libjlinkarm.so`
  - Windows：读取注册表 `HKCU` / `HKLM\Software\SEGGER\J-Link\InstallPath` 下的 `JLink_x64.dll` → 系统搜索路径 `JLink_x64.dll`
- 所有 FFI 符号逐一解析为 `Option<fn(...)>`，缺失非关键符号时在 `ProbeInfo::missing_symbols` 中报告，对应能力优雅降级而不阻塞主流程。
- Windows 下调用 `JLINK_DownloadFile` 等路径接口前，会主动把路径转为系统当前 ANSI 代码页（`CP_ACP`），遇到无法表示的字符显式报错拒绝，绕过 J-Link Windows DLL 不支持 UTF-8 路径导致的 `-268` 错误。

#### 5.2.2 使用的 J-Link API

- **连接与器件枚举**：`JLINKARM_OpenEx`、`JLINKARM_Close`、`JLINKARM_ExecCommand`、`JLINKARM_TIF_Select`、`JLINKARM_SetSpeed`、`JLINKARM_Connect`、`JLINKARM_IsConnected`、`JLINKARM_GetSN`、`JLINKARM_GetFirmwareString`、`JLINKARM_GetHardwareVersion`、`JLINKARM_GetDLLVersion`、`JLINKARM_GetEmuCaps`、`JLINKARM_GetEmuCapsEx`、`JLINKARM_DEVICE_GetInfo`、`JLINKARM_Core2CoreName`。
- **运行控制与读写**：`JLINKARM_Halt`、`JLINKARM_IsHalted`、`JLINKARM_Go`、`JLINKARM_Step`、`JLINKARM_Reset`、`JLINKARM_SetResetType`、`JLINKARM_ReadReg`、`JLINKARM_ReadRegs`、`JLINKARM_WriteReg`、`JLINKARM_ReadMemEx`、`JLINKARM_WriteMemEx`。
- **断点与烧录**：`JLINKARM_SetBPEx`、`JLINKARM_ClrBPEx`、`JLINKARM_GetNumBPUnits`、`JLINK_SetFlashProgProgressCallback`、`JLINK_DownloadFile`（配合 `SetSkipProgOnCRCMatch = 1`）。
  - *注*：由于实测调用 `JLINKARM_SetWP` 后 J-Link DLL 会在 `go` / 复位时清除 `DEMCR` 的异常向量捕获位，`probe-jlink` 不使用 `JLINKARM_SetWP`，改为通过内存访问直接读写 CoreSight DWT 比较器寄存器（`DWT_COMP` / `DWT_MASK` / `DWT_FUNCTION`）。
- **HSS 与 RTT**：`JLINK_HSS_GetCaps`、`JLINK_HSS_Start`、`JLINK_HSS_Read`、`JLINK_HSS_Stop`、`JLINK_RTTERMINAL_Control`（含 `START`、`STOP`、`SETADDR`、`GETNUMBUF`、`GETDESC`、`GETSTAT`）、`JLINK_RTTERMINAL_Read`、`JLINK_RTTERMINAL_Write`。

#### 5.2.3 线程模型和调度

`ProbeActor` 是全进程唯一允许访问底层 `Probe` 的专用线程，通过 `ProbeHandle` 接收异步阻塞调用（`call_blocking`）或周期任务（`add_periodic`），内部维护 5 级优先队列：

| 优先级 | 用途 |
|---|---|
| `P0` | 运行控制（halt/go/step/reset）、断点设置、调试核心命令 |
| `P1` | HSS 缓冲读取（10 ms 周期）、运行暂停轮询 |
| `P2` | RTT 通道读取（5 ms 周期） |
| `P3` | Live Watch 与轮询采样 |
| `P4` | 后台任务（SVD 刷新等） |

调度策略：每次循环先彻底清空 `P0`，再依次给予 `P1`–`P4` 至多 `TIME_SLICE = 2 ms` 的时间片，一旦有新的 `P0` 到来立即抢占回 `P0`。在执行单步或控制流程期间，调用 `suspend_background()` 临时挂起 `P2`–`P4`（`P0`/`P1` 除外），避免后台读取争抢 USB 带宽拖慢单步。每次 DLL 调用耗时都会记录直方图 `Histogram`（通过 `session.stats` 查看）。

#### 5.2.4 连接后初始化

`probe_api::apply_post_connect` 在连接目标后按顺序执行：

| 操作 | 寄存器 | 目的 |
|---|---|---|
| 开启调试与跟踪时钟 | `DEMCR`（`0xE000_EDFC`）bit 24 `TRCENA` | 使能 DWT 与观察点硬件单元 |
| 使能周期计数器 | `DWT_CTRL`（`0xE000_1000`）bit 0 `CYCCNTENA` | 供周期计数与 RTT 时间戳使用 |
| 配置 Fault 向量捕获 | `DEMCR` 的 `VC_HARDERR` / `VC_BUSERR` / `VC_MMERR` / `VC_STATERR` / `VC_CHKERR` / `VC_NOCPERR` / `VC_INTERR` | 进入异常即停，实现 HardFault 拦截（结束调试时恢复清除） |
| 器件配置写寄存器 | 来自 `devices/<family>.yaml` 的 `postConnect` 与 `freeze` | 低功耗模式下保持调试连接（`DBGMCU_CR`），并按 `project.yaml` 的 `freezeOnHalt` 冻结看门狗/定时器 |

### 5.3 `symbols`：ELF 与 DWARF 处理

基于 `object`、`gimli`（DWARF 4/5）、`memmap2`、`rayon`、`bincode`、`blake3` 实现。

#### 5.3.1 加载流程

1. 使用 `memmap2` 只读映射 ELF 文件并计算 `blake3` 内容哈希。
2. 查询 `$HALTD_CACHE_DIR/index/<hash>.idx`（默认位置：Linux `$XDG_CACHE_HOME/haltd` 或 `~/.cache/haltd`，Windows 系统「文档」目录 `haltd`）。若存在且版本/魔数校验通过则直接 `bincode` 反序列化加载。
3. 缓存未命中时，使用 `rayon` **并行遍历全部 DWARF 编译单元（CU）**，仅扫描构建紧凑的名字与区间索引（全局变量、函数地址区间、规范化源文件到 CU 的映射、类型名称到 DIE 位置），然后通过临时文件 + 原子重命名写入缓存（Windows 下覆盖兼容）。
4. 具体的行号表、完整类型树、作用域树与 location list 在首次查询时按 CU 懒解析。

#### 5.3.2 能力清单

| 能力 | 实现要点 |
|---|---|
| 地址与行号互转 | 识别 `is_stmt` 语句行；路径统一归一化为 `/`（Windows 小写盘符），支持精确匹配与组件后缀匹配 |
| 类型系统 | 支持基元类型、指针、引用、多维数组、结构体/类/联合体、枚举、位域、`typedef`、cv 修饰符与 C++ 模板名解析 |
| 变量位置求值 | 解析 `DW_OP_addr`、`fbreg`、`breg*`、`reg*`、`piece`、`stack_value`、`implicit_value`、`entry_value`、`call_frame_cfa` 与 DWARF 5 `loclists`；寄存器变量由 `FrameMemory` 映射至合成地址区（`0xFFF0_0000+`）统一读写与拒写 |
| 内联作用域 | 通过 `DW_TAG_inlined_subroutine`（`abstract_origin`、`call_file`/`call_line`、`ranges`）构造由外到内的内联调用链 |
| CFI 栈回溯 | 使用 `gimli::UnwindSection` 解析 `.debug_frame`，支持 `EXC_RETURN` 异常边界穿透（§5.5.4） |
| 表达式引擎 | 优先级爬升解析 C/C++ 子集（`ns::name`、`.`、`->`、`[]`、`*`、`&`、标量强转、算术/位运算/比较/短路逻辑），内部采用 `i128` 运算避免隐式无符号截断 |

#### 5.3.3 ELF 热重载

`Session::reload` 与烧录并行构建新的 `SymbolDb`，构建完成后原子替换旧实例，随后重新检测 FreeRTOS，并依据表达式字符串与 `file:line` 重新绑定所有断点、数据断点、Live Watch 与 Timeline 信号。

### 5.4 针对 RelWithDebInfo（`-O2 -g`）的处理

| 优化代码场景 | Haltd 的处理策略 |
|---|---|
| 变量被优化掉或仅存在于部分 PC 区间 | 严格按当前 PC 求值 location list，无有效位置时如实报告 `<optimized out>`，不返回过期值 |
| 大量内联函数 | 调用栈生成虚拟内联帧；F11 位于内联入口时不推进硬件 PC 而直接逐层步入虚拟帧（§5.5.3） |
| 单行编译为多个分散地址 | 断点绑定到该行全部 `is_stmt` 起始地址，超出 FPB 上限时自动切换 Flash 断点 |
| 目标行被优化无代码 | 在同一函数内向后查找最多 10 行的最近有效 `is_stmt` 行并回传实际生效行号 |
| 省略帧指针（`-fomit-frame-pointer`） | 完全依托 `.debug_frame` CFI 规则恢复 CFA 与寄存器 |
| 指令乱序导致的单步来回跳 | 仅在 `is_stmt` 行号发生变化且处于同层或更外层 CFA 时停止 |
| 模板类型可读性差 | 通过 `catalog` 零 Lua 声明式规则美化 `units`、`Eigen`、`std`、`etl` 等模板类型（§5.7） |

### 5.5 `engine`：调试引擎

#### 5.5.1 会话状态机

`Session` 的运行状态为 `RunState::{Running, Halted}`。DAP 主循环以 `POLL_INTERVAL = 20 ms` 周期调用 `Session::poll()` 读取 `DHCSR.S_HALT`；检测到停机后读取并写 1 清除 `DFSR` 以区分停机原因：

| `DFSR` 位 | 对应停机原因 |
|---|---|
| `VCATCH` | Fault 向量捕获 |
| `DWTTRAP` | DWT 数据断点命中 |
| `BKPT` | 硬件/软件/Flash 断点或单步临时断点 |
| `EXTERNAL` | 外部调试请求 |
| 其他（如 `HALTED`） | 手动暂停或指令单步 |

停机期间所有表达式求值与变量读取共享 `HaltedMemory`（按 `64 B` 分块缓存读取结果），大幅减少一次停机内展开多个变量的 USB 往返。

#### 5.5.2 断点管理

- **FPB 与 Flash 断点分配**：`BreakpointTable` 优先分配 FPB 硬件比较器，并固定为单步逃逸保留 `RESERVED_FOR_STEPPING = 2` 个比较器；超出部分根据 `flashBreakpoints`（`auto | never | always`）自动使用 Flash 断点（需要探针支持）。`setBreakpoints` 采用全量声明语义，未改变位置的行保留原硬件槽位不重复擦写 Flash。
- **条件断点、命中计数与日志点**：硬件命中停机后在 `filter_stop` 中求值。为控制延迟，判定只执行 1 帧浅层栈回溯（`shallow_unwind`）且运行态任务直接使用 CPU 当前寄存器；单次 `poll()` 设 `AUTO_RESUME_BURST = 15 ms` 突发窗口，超时交还事件循环以防止高频日志点饿死 DAP 请求。条件表达式解析/求值错误时会明确停下报错，避免静默漏停。
- **数据断点**：直写 DWT `COMP`/`MASK`/`FUNCTION` 寄存器，支持读/写/读写触发与条件表达式，要求长度满足 2 的幂且自身对齐；命中后读取并缓存清除 `DWT_FUNCTION.MATCHED`。

#### 5.5.3 单步算法（适配优化代码）

1. **内联步入（Step Into）**：若当前 PC 命中尚未展开的虚拟内联链首层，隐藏/展开计数器直接调整而不执行任何目标指令。
2. **指令循环与子函数跨越**：逐条指令单步（单步期间默认设置 `DHCSR.C_MASKINTS` 屏蔽中断），使用 CFI 追踪 `CFA` 与 `PC`。进入子函数时（`CFA` 变深或 `PC` 落在另一函数入口，含尾调用），Step Over 会用临时硬件断点运行到返回地址（校验 CFA、任务与异常上下文一致）；Step Into 在目标函数有行号信息时停下，无行号信息则自动步出。
3. **长循环与脱离事件循环（`DetachedRun`）**：当同一行指令步数达到 `SINGLE_STEPS_BEFORE_ESCAPE = 64` 时，改在函数内其余行及返回地址上放置临时 FPB 断点加速逃逸（超过 `SINGLE_STEPS_BEFORE_FLASH_ESCAPE = 2048` 才允许使用 Flash 临时断点，硬上限 `MAX_SINGLE_STEPS = 20_000`，从而避免普通单步产生 Flash 磨损）。若自由运行等待超过 `DETACH_AFTER = 500 ms`（如永不返回的函数），`run_to` 转为 `DetachedRun` 并返回 `StopReason::StillRunning`，交回 DAP 事件循环，后续由 `poll()` 捕获完成或允许用户随时 `pause`。

#### 5.5.4 栈回溯（Cortex-M）

- 使用 `r0–r15`、`xPSR`、`MSP`、`PSP`、`CONTROL`、`FPSCR`、`s0–s31` 与 `.debug_frame` CFI 逐帧回溯（最大深度 `MAX_FRAMES = 64`）。
- 遇到返回地址落在 `0xFFFF_FF00..0xFFFF_FFFF`（`EXC_RETURN`）时，依据 bit 2 选择 `MSP`/`PSP`，依据 bit 4 判断基本帧（8 字）或浮点扩展帧（+18 字），并检查硬件压栈 `xPSR` bit 9 的 4 字节栈对齐填充，恢复被中断现场后向调用栈插入 `<exception N>` 分隔帧继续回溯。

#### 5.5.5 故障分析（F15）

触发向量捕获停机后，`engine/fault` 读取 `CFSR`、`HFSR`、`MMFAR`、`BFAR`、`AFSR`，将状态位译码为可读诊断文本（仅在 `MMARVALID` / `BFARVALID` 置位时报告地址，对 `IMPRECISERR` 附加不精确位置警告），跨过 `<exception N>` 定位出错源码行并将处理函数帧标为 `deemphasize`，同时下发 `haltd/fault` 事件。

#### 5.5.6 FreeRTOS 任务感知（F17）

- 通过 ELF 符号 `pxCurrentTCB` 与 `pxReadyTasksLists` 自动启用，所有 `TCB`、`List_t` 字段偏移从 DWARF 读取，遍历 Ready / Delayed1 / Delayed2 / PendingReady / Suspended / WaitingTermination 链表。
- 按 `ARM_CM3`（无 FPU）或 `ARM_CM4F`/`ARM_CM7`（带 FPU）上下文布局从 `pxTopOfStack` 恢复非运行态任务寄存器供单独查看调用栈，并从 `pxStack` 扫描连续 `0xA5` 填充字节计算剩余栈空间。运行中请求任务列表时返回最近一次稳态快照。

### 5.6 `sampler`：Live Watch 与 Timeline 采样

#### 5.6.1 添加信号与模式选择

用户输入或点选 C/C++ 表达式后，通过 `symbols` 与 `visualizer` 解析为叶子数值标量（结构体与数组自动递归展开至上限）：
- `auto`：优先调度进 HSS，超出带宽或块数预算的信号自动降级至轮询。
- `hss` / `poll`：强制指定通道。

#### 5.6.2 HSS 调度与时钟同步

- **块合并与带宽预算**：按地址排序并将间隔 `≤ HSS_MERGE_GAP (32 B)` 的信号合并为同一个 `HssBlock`；受限于 `max_blocks`（J-Link V9 为 10）与单记录字节预算 `Σ(bytes + 8) ≤ BUDGET`（4 MHz SWD / 1 kHz 下基准为 `150 B`，随 `speed_khz` 与周期按比例缩放）。超预算时按 `(priority, 添加顺序)` 剔除信号。
- **周期读取与时钟同步（`timesync::ProbeClock`）**：以 `10 ms` 周期（`P1`）调用 `hss_read`。由于探针微秒计数器在核心暂停时冻结、与主机存在速率漂移（V9 实测约 `+0.37%`）且 USB 投递延迟在 `0–11 ms` 间抖动，`ProbeClock` 采用：
  - 连续 `QUIET_READS = 10`（100 ms）空读视为目标暂停，下一批数据重新锚定时间基线；
  - 滑动窗口（`32 → 256` 批）取观测最小偏移分离投递抖动，并自适应估计探针与主机的时钟比率；
  - 扣除实测投递延迟常量 `HSS_DELIVERY_LATENCY_NS = 3 ms`；
  - 在 `SETTLING_RECORDS = 32` 条记录学习真实周期后，将间距 `≥ 1.75` 个周期记为丢点。

#### 5.6.3 轮询采样、仲裁 Live Watch 与断连检测

- **轮询采样**：将非 HSS 信号按 `POLL_MERGE_GAP = 64 B` 合并读取区间，在 `P3` 周期读取（上限 `MAX_POLL_HZ = 100 Hz`），取读前读后主机单调时间中点作为样本时间戳；一次性读取与条件求值通过 `ControlBroker` 仲裁的 `read.ram` / `read.truthy` 执行。
- **Live Watch**：客户端通过 `symbols.inspect`（`live: true`）或 `read.ram` 按版本戳读取普通 RAM 与外设/SCS 寄存器并明确区分现场值与标时缓存；配对页用 `symbols.write` / `param.tune` 改值，其他客户端经 `param.request` / 配对 WS `approval.grantParam` / `param.write` 执行，不再在后台常驻无仲裁轮询线程。
- **探针断连检测（`DisconnectTracker` & `BindListener`）**：当 HSS/轮询遇到致命探针错误或连续超时窗触发断连阈值时，`DisconnectTracker` 向 `Tsdb` 写入 `EventKind::Disconnected (7)`、解绑硬件而保留内存热环样本，并调用 `BindListener::disconnected` 通知 `V2Runtime::hardware_lost` 立即吊销硬件执行权、进入 `RecoveryRequired` 隔离态并广播 `session.disconnected`。

### 5.7 `catalog`：零 Lua 声明式类型美化与 Chip Pack 校验

`crates/catalog` 彻底取代旧版 `mlua` 运行时：内置纯 Rust 规则覆盖 `units::unit_t`、`Eigen::Matrix`/`Quaternion`、`std::{array,optional,variant,span,string_view,tuple}`、`etl::{vector,ivector,array,string}`，并支持加载 `.haltd/visualizers.yaml`（YAML/JSON）纯声明式投影与摘要模板，受 `ReadAdmissionBudget` 严格限制内存读取次数与字节数。同一 crate 还提供声明式 Chip Pack 校验（验证 `blake3` 并强制拒绝 `.FLM` 可执行文件）与 6 后端 × 5 轴验证矩阵。

### 5.8 `rtt`：RTT 引擎

- **控制块发现与复位处理**：当 ELF 包含 `_SEGGER_RTT` 符号或工作区存在 `.haltd/rtt.yaml` 时启用 RTT（无信号与配置时不扫描 RAM，防止占用 SWD 带宽饿死 HSS）。针对 J-Link 在目标复位后可能返回旧通道数且忽略重复 `START` 的特性，复位时会擦除 RAM 中的旧 `"SEGGER RTT"` 魔数并使用 `SETADDR` 显式重设控制块地址。
- **读取与解码分离**：探针侧 `P2` 每 `5 ms` 读取上行通道并送入独立解码线程，避免解码阻塞探针。支持 4 种显式解码模式与 2 种零配置自动解码（`rtt.autoDecode` / `rtt.autoTimeline`）：
  - 显式配置（`.haltd/rtt.yaml`）：`text`、`text-regex`、`struct`（按 ELF DWARF 布局对齐同步字 + 可选时间戳字段对齐，结构体改动免改配置）、`systemview`（原始数据直写 `.SVDat`）。
  - 零配置自动解码：通道名匹配 `Type` / `struct:Type` / `Type@0xSync` 且存在 ELF 结构体定义时走 `auto-struct`；其余未配置文本通道走 `auto-text`（保留完整终端输出同时提取 `key=value` 数值，每通道最多追踪 32 个去重信号名）。

### 5.9 `tsdb`、`run`、`operator` 与 `analysis`：热环、HLREC v3 Run 与离线分析

- **热环形缓冲与 64 字节摘要金字塔**（`crates/tsdb/src/{ring,summary}.rs`）：热环形缓冲每路默认容量 `HOT_RING_CAPACITY = 120_000` 点（1 kHz 下 2 分钟，历史长期数据落盘为 HLREC v3 Run），金字塔节点采用 **64 字节 Cache Line 对齐的 `SummaryNode`**，同时支撑像素列 LOD 查询、O(log N) 区间均值/RMS 统计（`timeline.stats`）与 Zone Map 剪枝搜索（`timeline.search`）。
- **事件轨道**：记录 `Halted (1)`、`Resumed (2)`、`Reset (3)`、`Reload (4)`、`SamplingChanged (5)`、`Fault (6)` 与 `Disconnected (7)` 七类事件，与波形共享纳秒时间轴。
- **不可变 HLREC v3 Run 与离线 Bundle v1**（`crates/run`，完整格式见 [hlrec-format.md](hlrec-format.md)）：
  - `RunEngine`：写入 `HLREC\x003\n` 分片（无损压缩批次 `TAG_BATCH_COMPRESSED` + `blake3` 封存 + 原子 `run_manifest.json`），支持缺失索引严格只读扫描与截断尾帧容错恢复。
  - `OfflineBundle`（`executesCode = false`）与跨版本兼容语料库（`compat`）：空缓存无板卡环境即可校验、导出与对比。
  - `StreamingCsvWriter` / `StreamingJsonlWriter` 与 `haltd_run::export`：统一供 CLI 与 daemon 导出对齐 CSV/JSONL。
- **离线只读算子 SDK**（`crates/operator`）：基于 NDJSON 管道输出通用 `Waveform` / `Table` / `Span` / `DiagnosticCard`，对分块大小（1/7/4096）保持规范输出不变性，派生缓存可随时驱逐且绝不回写原 Run。
- **后端实数 FFT 分析**（`crates/analysis/src/lib.rs`）：通过 RealFFT 和 RustFFT 计算实数 `f32` FFT，按线程复用最近一次变换的计划、窗函数与缓冲区，支持均匀重采样、窗函数、Welch 重叠平均、主频/谐波峰值与 THD 提取。

### 5.10 `flash`：受保护增量烧录与热重载

- **增量烧录**：烧录前校验目标 UID / 序列号并进入 `BrokerPhase::Reloading { flash_blocked: true }`，吊销所有调参授权并清除缓存 RAM，仅擦写发生变化的 Flash 扇区。
- **受保护 Build & Reload 流程**（`Session::reload_guarded`）：
  1. 暂停目标并清理 `DetachedRun` 状态，移除活动断点；
  2. 校验探针序列号与芯片 UID，防止换板错刷；
  3. 使用 `std::thread::scope` **并行**执行探针烧录与重建 `SymbolDb`；
  4. 烧录完成后校验、复位核心并重新检测 FreeRTOS，推进 `generation` 并重绑断点与采样器；
  5. 若任意带副作用阶段失败，立即 fail-closed 锁定 `RecoveryRequired`，禁止自动重试。

---

## 6. 对外协议

### 6.1 DAP 支持范围

基于自定义 serde 消息实现常用 DAP 子集（`crates/server/src/dap/`）：

- **生命周期与配置**：`initialize`、`launch`、`attach`、`configurationDone`、`restart`、`terminate`、`disconnect`
- **断点**：`setBreakpoints`（条件、命中次数、日志点）、`setFunctionBreakpoints`、`setExceptionBreakpoints`（`hardfault` / `busfault` / `memmanage` / `usagefault`）、`dataBreakpointInfo`、`setDataBreakpoints`、`exceptionInfo`
- **执行控制**：`continue`、`pause`、`next`、`stepIn`、`stepOut`
- **状态与内存**：`threads`（FreeRTOS 任务映射）、`stackTrace`、`scopes`（Locals / Registers / Globals）、`variables`、`setVariable`、`evaluate`、`readMemory`、`writeMemory`
- 支持 `granularity: "instruction"`。启用 decoder 后提供标准 `disassemble`。

**自定义请求**：
- 调试扩展：`haltd/reload`、`haltd/faultInfo`、`haltd/rtosTasks`、`haltd/cycleCounter`、`haltd/peripherals`、`haltd/peripheralRead`、`haltd/peripheralWrite`、`haltd/reloadSvd`、`haltd/watchpoint`。
- 认证主控仲裁扩展：`haltd/brokerStatus`、`haltd/runStart`、`haltd/runPin`、`haltd/runStop`、`haltd/toolCancel`、`haltd/toolFinish`。审批操作（`approval.decideControl`、`approval.grantParam`、`approval.decideTool`、`approval.decideAction`）统一通过配对 WebSocket 在 WebUI 内置审批面板执行（或 CLI 主控通道）。

**自定义事件**：`haltd/bound`、`haltd/reloaded`、`haltd/fault`、`haltd/cycles`、`haltd/controlSynced`。

### 6.2 数据通道（HTTP / WebSocket `127.0.0.1:47210`）

完整请求/响应模型与示例见 **[ws-protocol.md](ws-protocol.md)**（以 `crates/protocol` 与 `webui/src/protocol.ts` 为单一协议源）：

- **HTTP 端点**（`crates/server/src/http.rs`）：`/api/identity` 提供守护进程身份握手，`/` 与 `/timeline`、`/rtt`、`/watch`、`/info` 提供内嵌 WebUI，`/ws` 升级 WebSocket，**`POST /api/rpc`** 提供无状态 JSON-RPC 分发，`/api/export.csv` 提供 CSV 导出。
- **JSON-RPC 2.0 规范方法**（`crates/server/src/rpc/`）：
  - 会话、工程与离线信息：`session.status`、`session.stats`、`project.discover`、`project.patch`、`probe.list`、`probe.select`、`svd.resolve`、`svd.fetch`、`paths.info`、`devices.list`、`target.describe`
  - 符号与声明式美化：`symbols.complete`、`symbols.resolve`、`symbols.inspect`、`symbols.list`、`symbols.sizes`、`symbols.memoryMap`、`visualizers.reload`
  - 仲裁、参数调节与读取：`broker.status`、`control.{claim,handoff,release,request,decide}`、`param.{request,grant,write}`、`read.{published,truthy,ram}`
  - 采样计划、显式 Run 与独立视图：`plan.{admit,apply}`、`run.{start,append,appendRtt,reanchorClock,recordFault,pin,stop,status,list,summary}`、`view.{open,snapshot,close}`
  - Timeline、统计、频谱、预设与导出：`timeline.{list,rate,update,query,stats,search,subscribe,unsubscribe}`、`analysis.spectrum`、`events.query`、`timeline.presets.{list,save,delete,rename,setActive,appendSignals,removeSignal}`、`export.csv`
  - RTT 观察：`rtt.{status,channels,signals,subscribe,unsubscribe,read,plot,unplot}`
  - 离线 Bundle、算子、受控工具与 Pack：`bundle.{export,inspect}`、`analyze.{operator,diff}`、`tool.{manifest,request,decide,step,cancel,finish,processExit}`、`pack.{matrix,validate}`
- **二进制帧格式**（小端序，`VERSION = 2`，`crates/protocol/src/lib.rs` / `crates/server/src/{ws,rpc}/`）：
  - 通用头：`[kind: u8][version: u8 = 2][count_or_reserved: u16]`
  - `kind=1`（`KIND_SAMPLES`）、`kind=2`（`KIND_RTT`）、`kind=3`（`KIND_EVENT`）、`kind=4`（`KIND_QUERY`）、`kind=5`（`KIND_QUERY_RAW`）、`kind=6`（`KIND_QUERY_UNCHANGED`）、`kind=7`（`KIND_SPECTRUM`）
- **文本推送通知（`/ws`）**：`session.disconnected`。

---

## 7. 配置文件

### 7.1 VS Code `launch.json`（极简入口与可选覆写）

`.haltd/` 为全客户端唯一配置源（Rust 引擎/CLI/Daemon 完全不读取 `.vscode/`）。`Haltd: Configure Project` 仅生成极简入口：

```jsonc
{
  "version": "0.2.0",
  "configurations": [
    { "name": "Haltd: Build & Debug", "type": "haltd", "request": "launch", "preLaunchTask": "CMake: build" },
    { "name": "Haltd: Attach", "type": "haltd", "request": "attach" }
  ]
}
// 如需针对单次配置临时覆盖，仍可可选填写 device / elf / interface / speed / flash / runToMain / stopOnEntry / svd / dll / serial / rtt
```

### 7.2 `.haltd/project.yaml` 与 `.haltd/local.yaml`（官方配置 SSOT）

- `.haltd/project.yaml` 存放团队共享配置；`.haltd/local.yaml` 存放本机 `serial` / `dll` / `speed` / `svd` 差异覆写（仅覆盖非空字段）；`.haltd/.gitignore` 自动维护 `recordings/`、`runs/`、`state.json`、`local.yaml`。

```yaml
target:
  device: "STM32H723VG"                # CLI / DAP 零参数继承源
  family: stm32h7                      # 可选，缺省由 device 推导（stm32f1/stm32g4/stm32h7/stm32h74）
  elf: "build/firmware.elf"
  interface: SWD                       # SWD | JTAG
  speed: 4000                          # kHz 或 "auto"
  flash: changed                       # changed | always | never
  runToMain: true

build:
  command: "cmake --build build"

debug:
  maskInterruptsOnStep: true
  vectorCatch: true
  freezeOnHalt: [iwdg1, wwdg1]         # 寄存器位名定义在 devices/<family>.yaml
  flashBreakpoints: auto               # auto | never | always

sampling:
  periodUs: 1000
  watchRateHz: 5

svd: path/to/device.svd
visualizers:
  - .haltd/visualizers.yaml
rtt:
  config: .haltd/rtt.yaml
  autoDecode: true
  autoTimeline: true
```

### 7.3 `.haltd/rtt.yaml`

```yaml
controlBlock: auto                     # auto 取 ELF 中 _SEGGER_RTT 地址，或写十六进制地址
channels:
  0: { name: log, type: text, ansi: true }
  1: { name: sysview, type: systemview, file: build/trace.SVDat }
  2:
    name: telemetry
    type: struct
    sync: 0xA55A
    struct: haltd::TelemetryFrame      # ELF 中定义的结构体/类/联合体类型名
    timestamp: { field: cyccnt, clockHz: 540000000 }
    timeline:
      - jointPos[0..5]
      - { expr: loopUs, group: timing }
  3: { name: metrics, type: text-regex, pattern: 'err=(?P<err>-?\d+)' }
```

---

## 8. VS Code 扩展

位于 `vscode-ext/`（TypeScript + esbuild，协议类型直接重导出 `webui/src/protocol.ts`）：

| 组件 | 实现内容 |
|---|---|
| 调试适配器与项目初始化（`extension.ts` / `projectSetup.ts` / `projectConfigCore.ts`） | 注册 `type: "haltd"` `DebugAdapterDescriptorFactory`（调用 `haltd dap`）；提供 `Haltd: Configure Project` 向导写入 `.haltd/project.yaml` 与极简 `launch.json` |
| 器件选型与 SVD 缓存（`deviceAssist.ts` / `svdCache.ts`） | 在 `.haltd/{project,local}.yaml` 与 `launch.json` 中提供 `device` 补全、悬停信息、未知型号诊断与 `Haltd: Select Device`（经 daemon `devices.list` 并回退内置 `devices-stm32.json`）；后台自动从 `Open-CMSIS-Pack` / `cmsis-svd-data` 拉取并缓存 SVD |
| Live Watch（`liveWatch.ts` / `exprExtract.ts` / `offlineSymbols.ts`） | 底部 Panel / Pop out 独立标签页多列树表（`0–20 Hz`）、新鲜度着色、断点栈内变量 `Locals — #k func()`、离线 ELF 静态符号检查、动态指针/算术监视与 `.haltd/state.json` 持久化；会话期间接管 Add to Watch 并支持 `Ctrl+W` / `Ctrl+G` 免框选链式+作用域补全 |
| Timeline 与 RTT 面板 | `BackendPanel` 通过 Webview iframe 嵌入 `127.0.0.1:47210/timeline` 与 `/rtt`，同步 VS Code 主题配色；支持离线 Timeline 预设排队（`timeline.presets.*`）、显式 HLREC v3 Run 录制、独立只读历史视图、离线分析/Bundle/审批面板与断连通知提醒；配对后通过 `stream.send` 下行 |
| Peripherals & FreeRTOS 视图 | `debugViews.ts` 通过 `haltd/peripherals`、`haltd/peripheralRead`、`haltd/peripheralWrite` 与 `haltd/rtosTasks` 渲染视图，停机自动刷新并对读副作用寄存器按需读取 |
| 状态栏与 Build & Reload | 显示探针连接、SWD 速率、HSS 采样率与丢点计数、`DWT_CYCCNT` 周期差与主控/恢复态提示；`F6` 触发构建并调用 `haltd/reload` |

---

## 9. 其他编辑器集成

由于后端把 DAP 服务独立暴露在 stdio 桥接命令 `haltd dap` 上，且 Timeline 与 RTT 界面本身通过内置 HTTP/WebSocket 服务器提供，任何支持标准 Debug Adapter Protocol 的编辑器（例如 Neovim 的 `nvim-dap`）均可直接配置执行 `haltd dap` 接入核心源码级调试能力，并在外部浏览器打开 `http://127.0.0.1:47210/timeline` 与 `http://127.0.0.1:47210/rtt` 使用波形与 RTT 面板。

---

## 10. 固件侧约定

Haltd 尽量做到对固件零侵入（FreeRTOS 感知与符号解析均只读取 ELF DWARF），仅在启用部分可选能力时存在如下轻量约定：

1. **RTT 阻塞模式**：用于高速二进制遥测或高频日志的上行通道建议使用 `SEGGER_RTT_MODE_NO_BLOCK_SKIP`（无同步字按结构体定长切分时必须使用该模式，避免截断半帧与阻塞控制循环）。
2. **零配置结构体通道命名**：调用 `SEGGER_RTT_ConfigUpBuffer` 时将通道名设为 `<Type>`、`struct:<Type>` 或 `<Type>@0x<SyncHex>`（例如 `TelemetryFrame@0xA55A`），且保证该结构体类型被引用并保留在 DWARF 中（例如使用 `[[gnu::used]]` 定义锚点变量）。
3. **D-Cache 与 RTT 缓冲区**：若 MCU 开启 D-Cache，建议通过 MPU 将 RTT 缓冲区所在内存区配置为非缓存（Uncacheable），以免调试器读取到旧缓存行。
4. **HSS / Live Watch 变量范围**：AHB-AP 与 HSS 直接读取目标 RAM 地址，因此仅支持全局变量、静态变量或可通过全局变量指针解引用的对象，纯寄存器局部变量无法在运行期采样。

---

## 11. 性能目标与预算

性能验收同时关注进程 CPU、峰值与稳态 RSS、缓冲填满后的内存变化、控制延迟和各阶段丢失。测量与基线口径见[性能与回归](performance.md)。下表是设计目标和历史容量参考，发布结论需附可复跑条件。

| 指标 | 设计目标 / 基准 | 说明 |
|---|---|---|
| 符号首次加载（百 MB 级 ELF） | ≤ 3 s（24 线程典型实测约 180 ms） | 并行构建名称索引 + 懒解析（§5.3.1） |
| 符号命中缓存加载 | ≤ 300 ms（典型实测约 20 ms） | `blake3` 索引缓存 |
| 断点检测到跳转响应 | ≤ 100 ms | `20 ms` 暂停轮询 + 缓存读与栈回溯 |
| 4 MHz SWD 单帧 HSS 预算 | `字节数 + 8 × 块数 ≤ 150 B`（1 kHz） | 由 `jlbench` 实测拟合，随 SWD 速率与采样周期缩放 |
| HSS 持续采样 | 目标 1 kHz，分阶段计数丢失 | 超预算信号自动降级至 ≤ 100 Hz 轮询 |
| Live Watch | 0–20 Hz 独立可调（默认 5 Hz） | 仅读取展开后的可见节点 |
| Build & Reload（少量改动） | ≤ 5 s（不含编译） | 增量扇区擦写 + 并行符号重建 |
| Timeline 回放、检索与频谱 | 60 fps 流畅缩放（多 GB 录像常驻内存有界）；8192 点 FFT < 0.1 ms | 64B `.hlidx` 摘要金字塔 + `ReplayStore` 按需 LRU + 自研双 Canvas 引擎 + `crates/analysis` |

硬件基准测量由仓库内置的 `bins/jlbench` 工具负责（支持只读安全测速与带 `--allow-halt` / `--allow-flash` 的完整探针测量，详见 [J-Link 实测特性与注意事项](jlink-notes.md)）。

---

## 12. 仓库结构

```
.
├─ Cargo.toml                     # Rust workspace（Apache-2.0）
├─ bins/
│  ├─ haltd/                      # 主程序（info | flash | read | write | halt | go | reset | break-at | wait-for | assert | capture | export | analyze | plugin | tool | compat | rtt | rpc | probe | project | svd | skill | tasks | serve | dap | symbols | devices）
│  └─ jlbench/                    # J-Link 与目标硬件基准测量工具
├─ crates/
│  ├─ contracts/                  # 跨 crate 强类型会话戳、时钟与不变量契约
│  ├─ protocol/                   # 唯一协议契约 crate（Wire v2 常量、8B 对齐二进制帧编解码 `frames.rs`、退出码、JSON-RPC DTO）
│  ├─ session/                    # 单一硬件仲裁 `ControlBroker`、受限调参、受控工具事务与审计
│  ├─ run/                        # 不可变 HLREC v3 Run（架构中立 `FaultCard`/`TargetCycleCounter`）、离线 Bundle v1、跨版本兼容语料、冻结表面与 CSV 导出
│  ├─ operator/                   # 统一插件清单 `haltd-plugin.yaml`（`source`/`operator`/`tool`/`pack`）、离线+流式只读算子宿主（`stream_host.rs`）与可驱逐派生缓存
│  ├─ catalog/                    # 零 Lua 声明式 C++ 美化器、读预算、架构中立 64 位 Chip Pack 校验（拒绝 .FLM）与 6×5 后端矩阵
│  ├─ probe-api/                  # Probe, ProbeActor, capability traits
│  ├─ targets/                    # TargetRegistry + TargetOverlay（支持 `HALTD_PACKS_DIR` / `.haltd/{devices,packs}` 外部目录热加载与最长前缀匹配）
│  ├─ probe-jlink/                # J-Link DLL, FlashBP/HSS/RTT
│  ├─ probe-probers/              # probe-rs: CMSIS-DAP v2 / ST-Link
│  ├─ probe-xrdap/                # XRDAP-Host: USB / serial / TCP
│  ├─ probe-mock/                 # 内存仿真探针、断连故障注入与会话录制/回放
│  ├─ symbols/                    # ELF mmap、blake3 缓存、DWARF 5 懒解析、CFI 回溯、表达式求值
│  ├─ engine/                     # Session、断点/DWT、-O2 单步、Fault 译码、FreeRTOS、`.haltd/` SSOT 读写与探针校验
│  ├─ sampler/                    # HSS/ProbeTimed 块规划、轮询合并、ProbeClock 时钟同步、断连追踪
│  ├─ rtt/                        # RTT 发现、有界背压队列（`DECODE_QUEUE_CAPACITY`）与解码（auto-struct/auto-text/text/regex/struct/sysview）
│  ├─ tsdb/                       # 2 分钟热环形缓冲、64B 摘要金字塔、流式 CSV/JSONL 水位线导出
│  ├─ analysis/                   # RealFFT 实数变换、窗函数、Welch 平均与谐波/THD 提取
│  ├─ svd/                        # CMSIS-SVD 解析、自动拉取缓存与读副作用寄存器屏蔽
│  └─ server/                     # V2Runtime、DAP 服务、stdio↔TCP 桥接、ControlBus、ExternalSourceRegistry、PluginSupervisor/LiveOperator、HTTP/WS（含 `/plugins/<id>/ui/*` CSP 沙箱）与规范 v2 JSON-RPC
├─ devices/                       # 内置 MCU Overlay 配置（stm32f1 / stm32g4 / stm32h7 / stm32h74.yaml，统一 `arch` + `matchPrefixes` 格式）
├─ sdk/python/                    # 纯标准库 Python Operator SDK（含零拷贝 `memoryview` 二进制帧编解码 `wire.py` 与 CAN/sync_u16 示例）
├─ skills/haltd/                  # 内嵌至 haltd 二进制的零 MCP AI 调试与插件开发 Skill 及标准库脚本
├─ webui/                         # Vite + Preact + 自研双 Canvas 引擎 + 主时间轴 4 视图派生联动（`derivedView.ts`/`derivedDrawer.ts`）+ 单真源 TS protocol.ts
├─ vscode-ext/                    # VS Code 薄壳扩展（DAP、编辑器交互、Peripherals/FreeRTOS 视图，Webview 直接复用 webui/src/views）
├─ scripts/                       # 构建打包与质量门禁脚本（build-release.sh、release-windows.ps1、check-repo-consistency.py、check-size-ratchet.py、check-coverage-floors.py）
├─ assets/                        # icon.svg、logo.svg
└─ docs/                          # DESIGN(.en).md、plugins(.en).md、usage(.en).md、hlrec-format(.en).md、ws-protocol(.en).md、webui(.en).md、info-panel(.en).md 等
```

---

## 13. 测试策略

探针、MCU 与平台证据见[验证记录](verification.md)，性能及 HIL 入口见[性能与回归](performance.md)。

| 层级 | 覆盖范围与方式 |
|---|---|
| Rust 单元测试与集成测试 | `cargo test --workspace`：基于 `probe-mock`（含内存镜像仿真、断连故障注入与会话回放 `RecordingProbe` / `ReplayProbe`）覆盖 `ControlBroker`、引擎、采样规划、时钟同步、TSDB、HLREC v3 / Bundle v1 兼容矩阵、只读算子、零 Lua `catalog`、SVD、RTT、`protocol` 漂移校验与服务器 DAP/RPC/WS 协议 |
| 真实 ARM GCC DWARF 夹具测试 | `crates/symbols/tests/fixture.rs`、`crates/catalog/tests/p1_02_pure_visualizers_and_packs.rs`、`crates/engine/tests/freertos.rs`、`crates/rtt/tests/auto_elf.rs`：检测到 `arm-none-eabi-gcc`/`g++` 时在 `build.rs` 中以 `-O2 -g` 编译真实 ELF 验证符号、CFI 异常回溯、零 Lua 美化、FreeRTOS 布局与 RTT 结构体自动解码（无工具链时跳过） |
| 大型真实 ELF 压测（按需） | 通过环境变量 `HALTD_TEST_ELF` / `HALTD_TEST_NAMES` / `HALTD_TEST_EXPR` 运行 `symbols` 的 `#[ignore]` 测试 |
| 前端单元测试与类型检查 | `webui/` 下执行 `tsc --noEmit && vite build` 与 `vitest run`；`vscode-ext/` 执行 `tsc --noEmit`、`esbuild` 打包与 `node --test dist-test/__tests__/*.test.js` |
| 插件宿主与 Python SDK 回归 | `crates/server/tests/ext_b_live_sources.rs`、`ext_c_plugins_and_live_ops.rs`、`python3 -m unittest discover -s sdk/python/tests` 及 `haltd plugin init / list / test` 离线闭环 |

---

## 14. 附录

### 14.1 Cortex-M 调试寄存器速查

| 寄存器 | 地址 | 用途 |
|---|---|---|
| `DHCSR` | `0xE000_EDF0` | `C_DEBUGEN`、`C_HALT`、`C_MASKINTS`、`S_HALT` |
| `DEMCR` | `0xE000_EDFC` | `TRCENA`（bit 24）、Fault 向量捕获 `VC_*` |
| `DFSR` | `0xE000_ED30` | 停机原因（`BKPT` / `DWTTRAP` / `VCATCH` / `EXTERNAL` / `HALTED`），写 1 清除 |
| `CFSR` / `HFSR` | `0xE000_ED28` / `2C` | Fault 状态寄存器 |
| `MMFAR` / `BFAR` / `AFSR` | `0xE000_ED34` / `38` / `3C` | Fault 触发地址与辅助状态 |
| `DWT_CTRL` / `DWT_CYCCNT` | `0xE000_1000` / `04` | DWT 控制与 32 位周期计数器 |
| `DWT_COMPn` / `MASKn` / `FUNCTIONn` | `0xE000_1020 + 16n` | DWT 数据断点比较器 |

### 14.2 HLREC v3 与离线 Bundle v1 格式概要

完整规范与离线 CLI 工具见 **[hlrec-format.md](hlrec-format.md)**。核心概要（`crates/run/src/{format,bundle,compat}.rs`）：

- **20 字节文件头**：8 字节魔数 `HLREC\x003\n` + `version (u32 = 3)` + `required_features (u32)` + `optional_features (u32)`；未知必选特性或未知高版本明确 fail-fast 拒绝。
- **帧信封**：`[tag: u8][flags: u8][payload_len: u32 LE][payload]`，覆盖 `TAG_RUN_HEADER (1)`、`TAG_SOURCE_DESC (2)`、`TAG_BATCH (3)`、`TAG_BOUNDARY (4)`、`TAG_SEAL (5)`、`TAG_RAW_RTT (7)`、`TAG_CLOCK_SEGMENT (8)`、`TAG_FAULT_CARD (9)`、`TAG_RESOLVED_PLAN (10)`、`TAG_RTT_DESC (11)` 与无损压缩批次 `TAG_BATCH_COMPRESSED (12)`。
- **不可变封存与离线 Bundle v1**：原子写入 `run_manifest.json` 并附 `blake3` 校验和；缺失索引时严格只读扫描恢复；离线 Bundle v1 固定 `executesCode = false`。

### 14.3 名词表

| 名词 | 含义 |
|---|---|
| **HSS** | High Speed Sampling，由 J-Link 固件按固定周期主动采集目标内存块并批量回传主机 |
| **RTT** | Real Time Transfer，目标 RAM 中的环形缓冲区通信机制 |
| **FPB** | Flash Patch and Breakpoint，Cortex-M 硬件断点比较器单元 |
| **DWT** | Data Watchpoint and Trace，提供数据断点比较器与 `CYCCNT` 周期计数器 |
| **LOD** | Level of Detail，按屏幕像素列密度返回 min/max 金字塔降采样结果 |
| **CFA** | Canonical Frame Address，DWARF CFI 栈回溯中的帧基准地址 |
