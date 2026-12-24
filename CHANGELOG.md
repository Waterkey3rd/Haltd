# Changelog

本项目遵循语义化版本规范；完整历史发版说明见 [`docs/releases/`](docs/releases/)。

All notable changes to Haltd are documented here. Release notes are archived under [`docs/releases/`](docs/releases/).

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
