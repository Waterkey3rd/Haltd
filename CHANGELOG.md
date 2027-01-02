# Changelog

本项目遵循语义化版本规范；完整历史发版说明见 [`docs/releases/`](docs/releases/)。

All notable changes to Haltd are documented here. Release notes are archived under [`docs/releases/`](docs/releases/).

---

## [v0.10.3] — 2027-01-03

### 中文

#### 新增与变更
- **WebUI 审批面板与动作工单统一**：将控制、调参、受控工具与诊断/烧录审批统一收口至 WebUI 内置 **Approvals / 审批** 面板（底部 Inspector 停靠区与右上角 `…` 菜单均可直达，支持消息历史过滤与配对 WebSocket `approval.*` 决定），移除旧版 VS Code 模态审批弹窗与前端 `Controlled Tool` 弹窗（净删 900+ 行）；`flash`、`break_at`、`read.fault`、`read.tasks`、`read.stackDump` 统一走 `action.request` / `action.status` 审批工单，CLI 的 `flash`、`break-at`、`info --fault`、`info --dump-stack`、`tasks` 均支持 `--wait` 等待审批完成。
- **Live Watch 寄存器读取与编辑增强**：放开 Live Watch（`symbols.inspect`）与 `read.ram` 的普通 RAM 范围限制，支持直接观察外设/SCS 寄存器等映射地址（普通 RAM 保持缓存与跨间隙合并，寄存器每次实时直读且不跨间隙合并）；恢复配对工作台的强类型标量编辑（`symbols.write`）、停点刷新与 Locals 调试集成，以及分阶段批量散列读优化。
- **Image Export 插件与随包插件发现修复**：新增 `image-export` 图片/GIF 导出插件（支持 Timeline/FFT 预览、照片水印与编码）并随发行版 VSIX / 压缩包一并打入 `bin/plugins/`（含 `thumb` 反汇编插件）；修复重装同 `buildId` VSIX 时旧 daemon 因二进制路径已删除（`*.vsctmp (deleted)`）导致随包插件消失的问题（`/api/identity` 自动标记 `-deleted` 触发平滑升级）。
- **Winc 0.2.0 与工作流规范**：[Winc 插件 0.2.0](winc-ext/) 与 VS Code 共用本地表达式解析器（`Ctrl+Alt+G` / `Ctrl+Alt+W` 发送到 Timeline / Live Watch）；VS Code 与 Winc 升级后等待空闲旧 daemon 退出并自动接管；更新 AI Agent Skill，明确要求烧录前必须征得用户显式同意，且优先保持长连接/持续 attach 以避免 J-Link 反复 attach 引起的短暂 halt。

### English

#### Added & Changed
- **Unified WebUI Approvals Panel & Action Tickets**: consolidated control, parameter, tool, and diagnostic/flash approvals into the built-in WebUI **Approvals** panel (accessible from both the bottom Inspector Dock and the `…` overflow menu with bounded `broker.messages` history over paired WebSocket `approval.*`), removing legacy VS Code modal approval prompts and the standalone frontend `Controlled Tool` modal (-900+ lines); unified `flash`, `break_at`, `read.fault`, `read.tasks`, and `read.stackDump` under `action.request` / `action.status` tickets with CLI `--wait` support across `flash`, `break-at`, `info`, and `tasks`.
- **Live Watch Register Reads & Debugger Integration**: lifted the plain-RAM-only read restriction on Live Watch (`symbols.inspect`) and `read.ram` so peripheral/SCS registers and arbitrary mapped addresses can be inspected live (plain RAM keeps caching and gap coalescing while registers always read live without gap coalescing); restored typed scalar edits (`symbols.write`), stop-point refresh, Locals integration, and batched scatter reads.
- **Image Export Plugin & Bundled Plugin Discovery Fix**: added the `image-export` PNG/GIF export plugin (Timeline/FFT capture, preview, and photo watermarks) and bundled `optional-plugins/` (`image-export`, `thumb`) into release `bin/plugins/`; fixed VSIX reinstalls leaving a stale unlinked daemon (`*.vsctmp (deleted)`) without its sibling plugins directory by marking unlinked binaries stale in `/api/identity`.
- **Winc 0.2.0 & Agent Workflow Rules**: [Winc plugin 0.2.0](docs/webui.en.md#winc-and-other-standard-dap-editors) shares the local expression parser with VS Code (`Ctrl+Alt+G` / `Ctrl+Alt+W`); upgraded VS Code/Winc clients wait for idle daemons to exit and seamlessly take over; updated the embedded AI skill to require explicit user confirmation before any flash operation and to prefer long-lived attach/daemon sessions over repeated J-Link attaches.

## [v0.10.2] — 2026-12-30

完整中英文发版说明见 [`docs/releases/v0.10.2.md`](docs/releases/v0.10.2.md)。

### 中文

#### 新增与变更
- **Haltd v2 守护进程与单权威硬件仲裁**：落地 `ControlBroker` 统一仲裁运行控制（`control.request`）、受限调参授权（`param.request`/`param.write`）、受控工具事务（`tool.*`）与带版本戳普通 RAM 读取（`read.ram`）；新增不可变 **HLREC v3** 录波（`blake3` 校验封存、缺失索引只读恢复、`haltd compat` 兼容矩阵）、便携离线 **Bundle v1**（`bundle.*`）、零 Lua 声明式 C++ 美化器（`.haltd/visualizers.yaml`）及 6 后端 × 5 轴验证矩阵（`pack.matrix` / `pack.validate`，拒绝 `.FLM`）。
- **架构中立统一插件体系与无探针实时流**：落地 `haltd-plugin.yaml`（`source`/`operator`/`tool`/`pack`）、`haltd plugin init|list|test`、无探针实时标量/字节注入（`source.*`、`timeline.push`、8B 对齐二进制 WS 帧与 `sdk/python/` 零拷贝编解码）、工作区 `blake3` `trustDigest` 信任钉扎、Token 与按 `ownerId` 限流隔离、心跳监督、实时+离线同构算子（`StreamingOperatorSession` + `LiveWatermarkAligner`）、RTT 解码前原始字节旁路环（`raw_tap`）、外置 `.haltd/packs/` 热加载与 4 个内置参考插件（`uart-serial`、`printf-parser`、`defmt-parser`、`custom-proto-parser`）。
- **统一 Preact SPA 工作台、薄宿主 VS Code 扩展与受信任前端扩展**：将 Timeline、RTT/串口控制台、Live Watch 与 Info 统一到单页 SPA 与单一 WebSocket（保留 60fps Canvas2D 核心），新增 38px 单行顶栏、`Ctrl+K` 命令面板、`◫` 分屏、浮动测量胶囊（`SelectionCapsule`）、零 iframe 原生 Preact FFT 底部停靠面板、主画布 `viewId` 无损历史 Run 回放与共享 UI Kit（前端净瘦身 3,600+ 行）；VS Code 侧栏统一经 **Host Bridge v1**（`?chrome=minimal`）托管，取消双份 Webview 包并将 SVD/离线符号下沉 Rust；新增受信任插件 `ui.styles` / `ui.extension`（`UiExtensionRegistry` 10 类扩展点）与沙箱 iframe Bridge v2（含 VS Code `frame-ancestors` CSP 兼容与服务端 `_uiPluginId` 白名单校验）。
- **性能优化与稳定性修复**：复用 `RealFFT` 计划并减少频谱/环形 TSDB 拷贝；以不可变 `SeriesOrigin` 根除派生序列污染原始 HLREC 竞态；收紧 `LiveJoin` 空闲水位线刷盘（避免纯参考缓存过早推进 `last_emitted_t`）；为脏工作树注入 `HALTD_BUILD_ID` 指纹；修复 RTT 缺控制块提示与 ST-Link 验证矩阵条目。

### English

#### Added & Changed
- **Haltd v2 daemon & `ControlBroker` arbitration**: unified single-authority arbitration for `control.request`, bounded `param.request`/`param.write`, controlled `tool.*` transactions, and stamped `read.ram`; added immutable `blake3`-sealed **HLREC v3** Runs, portable **Bundle v1** (`bundle.*`), `haltd compat`, zero-Lua declarative C++ visualizers (`.haltd/visualizers.yaml`), and the 6×5 backend verification matrix (`pack.matrix` / `pack.validate`, rejecting `.FLM`).
- **Architecture-neutral plugin ecosystem & probe-free live streams**: unified `haltd-plugin.yaml` (`source`/`operator`/`tool`/`pack`), `haltd plugin init|list|test`, probe-free scalar/byte injection (`source.*`, `timeline.push`, 8B binary WS frames + zero-copy `sdk/python/` codec), workspace `blake3` `trustDigest` pinning, token + per-owner quota/rate isolation, heartbeat watchdogs, live + offline isomorphic operators (`StreamingOperatorSession` + `LiveWatermarkAligner`), pre-decoder RTT raw byte tap (`raw_tap`), external `.haltd/packs/` hot-loading, and 4 bundled reference plugins (`uart-serial`, `printf-parser`, `defmt-parser`, `custom-proto-parser`).
- **Unified Preact SPA workbench, thin VS Code Host Bridge & trusted UI extensions**: merged Timeline, RTT/Serial Console, Live Watch, and Info into one SPA over a single WebSocket (keeping the 60fps Canvas2D core untouched), adding a 38px toolbar, `Ctrl+K` Command Palette, `◫` split pane, floating `SelectionCapsule`, native zero-iframe Preact FFT bottom dock, main-canvas `viewId` offline Run replay, and shared UI kit (trimming 3,600+ lines of duplicated shell/CSS); unified VS Code sidebars onto **Host Bridge v1** (`?chrome=minimal`) and sank SVD/offline symbols to Rust; added trusted `ui.styles` / `ui.extension` (`UiExtensionRegistry` 10 extension points) alongside sandboxed Bridge v2 iframes (VS Code `frame-ancestors` CSP + server-verified `_uiPluginId` read-only RPC gate).
- **Performance & reliability fixes**: reused `RealFFT` plans and cut spectrum/TSDB copy overhead; enforced immutable `SeriesOrigin` to isolate derived series from raw HLREC Runs; bounded `LiveJoin` idle watermark flushing to prevent premature late-arrival rejections; added dirty worktree fingerprints to `HALTD_BUILD_ID`; refined RTT missing-CB diagnostics and ST-Link matrix status.

---

## [v0.10.1] — Pre-release (2026-12-24)

### 中文

#### 新增与变更
- **多探针架构与严格目标解析（`0.10.1`）**：
  - 接入 `probe-rs` 0.32 内置芯片 Registry（`crates/targets`），区分**目录搜索**（`haltd devices --source all|jlink|probe-rs` / `devices.list`）与**严格 attach/烧录解析**（仅接受精确型号或唯一封装别名，不再回退系列代表型号）；保留 `devices/*.yaml` 作为板级策略 overlay。
  - 新增 **`probe-probers`** 后端（CMSIS-DAP v2 / ST-Link）：支持 SWD 调试、断点/单步、Live Watch、HostPoll、无 RTT 能力时不启动后台轮询、外部 FPB 槽位变更检测，以及**扇区级 Pre-Verify 差分烧录**（`probe-rs` 0.32 共享实现）。
  - 统一探针被动发现、身份核验与会话复用（`server::probe_factory`），CLI 转发前校验显式后端/型号/选择器；新增 `haltd probe list [--lan] [--timeout-ms]` 与 `probe.list` RPC。
- **XR-DAP 原生独占接入（`0.10.2`）**：
  - 锁定 `XRDAP-Host v0.7.1`（`xrdap` 默认开启可选 feature，验证 `--no-default-features` 裁剪构建不泄露驱动依赖），由守护进程独占打开并持有文件锁，禁止独立 CLI 或通用驱动回落接管。
  - 支持 **XR-DAP-S3 有线直连（`Local`）与 1:1 配对无线桥**：SWD 调试、`C_MASKINTS` 越断点单步、`resume()` 单写 `DHCSR`、Live Watch / HostPoll 厂商批读与单项故障隔离、`SamplerState` 硬件采样（尾帧排空 + UI 采样率/时基自适应）、`Auto` 角色校正、`0xFF` / ≥25 ms / skip+drop 拥塞退窗、同句柄 `probe-rs` 差分烧录（`TransferBlock` 最高 250 字，覆盖已映射 12 B UID 的 STM32 `F1/F2/F4/F7/G4/L4/H7`）。
  - 新增 **XR-DAP Wi-Fi TCP（测试功能）**：端点模型与锁复用（`tcp:<host[:port]>` / `mdns:<SN>`）、按需 mDNS 发现、VS Code `Haltd: Select Debug Probe` 命令与只读 Wi-Fi 诊断、`haltd probe xrdap wifi status --selector usb:...|serial:...`、固定身份与事务完成的 TCP 烧录门控、可取消有界恢复、默认关闭的 TCP `SUB_READ` FIFO 流水线（`HALTD_XRDAP_TCP_DEPTH=1..=4`，默认 `1`）。
- **性能优化（`0.10.3`）**：
  - 无定时器空等排空采样积压、USB `SUB_READ` 最多 4 深度流水线与控制帧栅栏、扇区级 Pre-Verify 差分烧录（同时惠及 `probe-probers` 与 `probe-xrdap`）。
- **许可证与工程治理**：
  - 许可证从 **MIT 迁移至 Apache-2.0**；补充 `NOTICE`（含未修改 `serialport 4.10.1` 的 MPL-2.0 声明与源码地址）。
  - `deny.toml` 放行 `XRDAP-Host` Git 来源与 `serialport@4.10.1` `MPL-2.0` 例外；CI 增加 `--no-default-features` 裁剪检查与 pre-release 自动识别；MSRV 更新为 `rust-version = 1.89`。
  - 删除早期误打的 `v1.0.0` tag；拆分超行数文件以满足 `.size-ratchet.json` 门禁。

#### 已知限制
- **正式可用**：J-Link、`probe-rs` 通用探针、XR-DAP-S3 有线直连与无线 1:1 桥（1:1 无线体验好）。
- **测试功能**：XR-DAP Wi-Fi TCP（`tcp:` / `mdns:`、`HALTD_XRDAP_TCP_DEPTH` 默认 `1`）。当前速率较慢，且受网络抖动影响较大，仅作测试功能提供。
- **暂未适配**：**`RMLINK-S3`（1 拖 8 / 多槽位管理）暂未适配**；**Wi-Fi 配网写入（`set` / `clear` / 二次认证）暂未适配**；`serial:` 链路仍为 attach-only 且待实机验证；暂不支持 Pin reset、FlashBP 及非 J-Link RTT。

#### 迁移提示
- 从 `0.9.3` 升级后，通用探针/XR-DAP 不再接受模糊型号或回退系列代表型号；请使用完整芯片型号或唯一封装别名（如 `STM32H743IIT6`）。J-Link 仍原样透传 `device` 字符串。

---

### English

#### Added & Changed
- **Multi-probe architecture & strict target resolution (`0.10.1`)**:
  - Switched hardware memory maps to the built-in `probe-rs` 0.32 Registry (`crates/targets`), separating **catalog search** (`haltd devices --source all|jlink|probe-rs` / `devices.list`) from **strict attach/flash resolution** (exact part or unique package alias only; no representative fallback). `devices/*.yaml` stays independent for board-level overlays.
  - Added **`probe-probers`** (CMSIS-DAP v2 / ST-Link): SWD debugging, breakpoints/stepping, Live Watch, HostPoll, zero RTT polling when unsupported, external FPB slot-change detection, and **sector-level pre-verify differential flashing**.
  - Unified passive probe discovery, identity checks, and session reuse in `server::probe_factory`, with pre-forward CLI checks and new `haltd probe list [--lan] [--timeout-ms]` / `probe.list` RPC.
- **Exclusive native XR-DAP integration (`0.10.2`)**:
  - Pinned `XRDAP-Host v0.7.1` behind the default-on `xrdap` feature (CI verifies `--no-default-features` excludes it). Only the daemon may open XR-DAP under a file lease; standalone CLI commands and generic drivers never fall back to it.
  - Added **XR-DAP-S3 wired (`Local`) and 1:1 paired radio bridge** support: SWD debugging, `C_MASKINTS` stepping past FPB slots, single-write `DHCSR` resume, batched Watch/HostPoll reads with per-item fault isolation, `SamplerState` hardware sampling with tail drain and adaptive UI rates/timebases, `Auto` role reconciliation, `0xFF` / ≥25 ms / skip+drop backoff, and same-handle `probe-rs` differential flashing (`TransferBlock` up to 250 words for UID-mapped STM32 `F1/F2/F4/F7/G4/L4/H7`).
  - Added **XR-DAP Wi-Fi TCP (experimental)**: typed endpoints (`tcp:<host[:port]>` / `mdns:<SN>`), opt-in mDNS discovery, VS Code `Haltd: Select Debug Probe` and read-only Wi-Fi diagnostics, `haltd probe xrdap wifi status --selector usb:...|serial:...`, identity-pinned TCP flash gating, bounded cancellable recovery, and opt-in TCP `SUB_READ` FIFO pipelining (`HALTD_XRDAP_TCP_DEPTH=1..=4`, default `1`).
- **Performance (`0.10.3`)**:
  - Backlog draining without timer gaps, bounded USB `SUB_READ` pipelining (up to depth 4) with control-frame fencing, and sector-level pre-verify differential flashing shared across `probe-probers` and `probe-xrdap`.
- **Licensing & CI**:
  - Relicensed from **MIT to Apache-2.0**; added `NOTICE` covering unmodified `serialport 4.10.1` (`MPL-2.0`).
  - Allowed `XRDAP-Host` git source and `serialport@4.10.1` `MPL-2.0` in `deny.toml`; added `--no-default-features` CI check and pre-release workflow support; updated documented MSRV to `rust-version = 1.89`.
  - Removed the stray early `v1.0.0` tag and split oversized files to pass `.size-ratchet.json`.

#### Known Limitations
- **Ready to use**: J-Link, `probe-rs` generic probes, and XR-DAP-S3 wired / 1:1 radio bridge (strong 1:1 radio performance).
- **Experimental / Preview**: XR-DAP Wi-Fi TCP (`tcp:` / `mdns:`, `HALTD_XRDAP_TCP_DEPTH` defaults to `1`). Currently slow and heavily affected by network jitter; provided as an experimental feature.
- **Not yet supported**: **`RMLINK-S3` (1-to-8 / multi-slot management)** and **Wi-Fi provisioning writes (`set` / `clear` / captive auth)** are not yet supported; `serial:` remains attach-only and unverified on hardware; Pin reset, FlashBP, and non-J-Link RTT are unavailable.

#### Migration Notes
- From `0.9.3`, generic and XR-DAP sessions require exact device names or declared unique packages (e.g. `STM32H743IIT6`); no fuzzy representative fallback is allowed. J-Link still forwards the raw `device` string to the DLL.

---

## [v0.9.3] — 2026-12-14

详见 [`docs/releases/v0.9.3.md`](docs/releases/v0.9.3.md)（自动化 CI/CD、多语言覆盖率门禁、代码模块拆分与多探针抽象底座）。
