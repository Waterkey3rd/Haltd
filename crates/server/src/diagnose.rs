//! Structured error mapping for DAP and WebSocket JSON-RPC responses.

use std::fmt;

use engine::session::EngineError;
use probe_api::ProbeError;
use serde::Serialize;
use symbols::SymbolError;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub id: u32,
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub causes: Vec<String>,
    pub actions: Vec<String>,
    #[serde(skip_serializing)]
    pub show_user: bool,
}

impl Diagnostic {
    fn new(
        id: u32,
        code: &'static str,
        message: impl Into<String>,
        detail: Option<String>,
        causes: &[&str],
        actions: &[&str],
        show_user: bool,
    ) -> Self {
        Self {
            id,
            code,
            message: message.into(),
            detail: detail.filter(|d| !d.trim().is_empty()),
            causes: causes.iter().map(|s| (*s).to_owned()).collect(),
            actions: actions.iter().map(|s| (*s).to_owned()).collect(),
            show_user,
        }
    }

    /// Short user-facing summary for VS Code's native DAP error popup.
    /// Keeps `message` intact when `show_user` is false so clients checking
    /// expected messages (such as `"the target is running"`) still match.
    pub fn user_summary(&self) -> String {
        if !self.show_user || self.causes.is_empty() {
            self.message.clone()
        } else {
            format!("{} — 可能原因：{}", self.message, self.causes[0])
        }
    }

    pub fn from_message(msg: &str) -> Self {
        let lower = msg.to_ascii_lowercase();

        if msg == "the target is running" {
            return Self::new(
                1006,
                "E_TARGET_RUNNING",
                msg,
                None,
                &["目标 CPU 正在运行，该操作只能在暂停状态下执行"],
                &["先暂停目标CPU（Pause），然后再重试"],
                false,
            );
        }

        if lower.contains("another debug session is already controlling") {
            return Self::new(
                1008,
                "E_SESSION_BUSY",
                msg,
                None,
                &["已有另一个 VS Code 调试会话正在控制当前后台进程"],
                &["停止另一处调试会话后再重新连接"],
                true,
            );
        }

        if lower.contains("no target is connected") {
            return Self::new(
                1002,
                "E_PROBE_OPEN",
                msg,
                None,
                &[
                    "尚未启动调试会话，或先前的会话已释放探针",
                    "J-Link 探针连接已断开",
                ],
                &["先通过 F5 启动或附加调试会话，或检查 J-Link USB 连接"],
                true,
            );
        }

        if lower.contains("external debugger") || lower.contains("ozone") {
            return Self::new(
                1009,
                "E_EXTERNAL_DEBUGGER",
                msg,
                None,
                &["同时连接的外部调试器（如 Ozone）修改了目标运行状态或硬件断点"],
                &["确认外部调试器状态；必要时暂停并重新同步上下文"],
                true,
            );
        }

        if lower.contains("all hardware breakpoints in use")
            || lower.contains("all watchpoints in use")
            || lower.contains("every dwt comparator is already in use")
        {
            return Self::new(
                1012,
                "E_HW_BP_LIMIT",
                msg,
                None,
                &[
                    "芯片硬件断点（FPB）或数据观察点（DWT）比较器已占满",
                    "同时连接的外部调试器（如 Ozone）可能占用了部分比较器",
                ],
                &["删除部分现有断点/观察点，或启用 Flash 断点"],
                true,
            );
        }

        if lower.contains("missing firmware elf")
            || lower.contains("launch configuration needs \"elf\"")
        {
            return Self::new(
                1011,
                "E_CONFIG",
                msg,
                None,
                &[
                    "项目配置中缺少固件 ELF 路径（.haltd/project.yaml 的 target.elf，或 launch.json 的 \"elf\"）",
                ],
                &[
                    "在 .haltd/project.yaml 中设置 target.elf（或运行 haltd project init）",
                ],
                true,
            );
        }

        if lower.contains("missing target device")
            || lower.contains("launch configuration needs \"device\"")
            || lower.contains("unknown interface")
            || lower.contains("invalid speed")
            || lower.contains("invalid serial")
            || lower.contains("no svd file")
        {
            return Self::new(
                1011,
                "E_CONFIG",
                msg,
                None,
                &["项目目标配置字段缺失或格式无效（.haltd/project.yaml / .haltd/local.yaml / launch.json）"],
                &["检查 .haltd/project.yaml 的 device、interface、speed、svd 或 .haltd/local.yaml 的 serial/dll（可用 Haltd: Select Device）"],
                true,
            );
        }

        if lower.contains("cannot read target memory") || lower.contains("memory access") {
            return Self::new(
                1007,
                "E_MEM_ACCESS",
                msg,
                None,
                &[
                    "目标地址未映射、指针为空/越界，或触发总线错误",
                    "对应外设 RCC 时钟未开启或 MCU 处于低功耗休眠",
                ],
                &["检查变量指针与地址有效性，确认目标外设时钟已使能"],
                false,
            );
        }

        if lower.contains("no symbol named")
            || lower.contains("cannot parse expression")
            || lower.contains("is ambiguous")
            || lower.contains("no member")
            || lower.contains("not in memory")
            || lower.contains("unknown watch")
            || lower.contains("unknown variable")
        {
            return Self::new(
                1010,
                "E_SYMBOL",
                msg,
                None,
                &[
                    "表达式语法有误、符号名拼写错误或需要带上命名空间",
                    "变量被编译器（如 -O2）优化掉，或为局部变量无法持续采样",
                ],
                &["核对变量名与作用域；Live Watch 和 Timeline 请使用全局或静态变量"],
                false,
            );
        }

        if lower.contains("hss")
            && (lower.contains("not supported")
                || lower.contains("capacity")
                || lower.contains("budget"))
        {
            return Self::new(
                1013,
                "E_HSS_UNAVAILABLE",
                msg,
                None,
                &["当前 J-Link 探针或固件不支持高速采样（HSS），或 HSS 块/带宽预算已满"],
                &["将采样模式切换为 auto（自动降级轮询）或 poll，或减少 HSS 信号数量"],
                true,
            );
        }

        Self::new(
            1099,
            "E_INTERNAL",
            msg,
            None,
            &["操作执行失败，请查看详细错误信息与输出日志"],
            &["运行命令 \"Haltd: Collect Diagnostics\" 收集日志与诊断报告排查"],
            true,
        )
    }

    /// Operation waited past the caller-supplied timeout (e.g. `target.breakAt`).
    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(
            1017,
            "E_TIMEOUT",
            message,
            None,
            &["在超时时间内目标未命中目标断点或未满足等待条件"],
            &["检查代码执行路径与中断配置，或适当增大 timeoutMs 超时时间"],
            false,
        )
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<&ProbeError> for Diagnostic {
    fn from(error: &ProbeError) -> Self {
        let message = error.to_string();
        match error {
            ProbeError::LibraryLoad { path, detail, .. } => Self::new(
                1001,
                "E_DLL_NOT_FOUND",
                message,
                Some(
                    path.as_ref()
                        .map_or_else(|| detail.clone(), |p| format!("{p}: {detail}")),
                ),
                &[
                    "未安装探针驱动 / SEGGER J-Link Software，或默认目录找不到动态库",
                    ".haltd/local.yaml（或 launch.json）中的 \"dll\" 路径不存在或与平台位数（64 位）不匹配",
                ],
                &[
                    "安装 SEGGER J-Link Software（Linux: libjlinkarm.so / Windows: JLink_x64.dll）或切换其他探针后端",
                    "或在 .haltd/local.yaml / 环境变量 HALTD_DLL 中指定正确的动态库路径",
                ],
                true,
            ),
            ProbeError::ProbeNotFound { selector, detail } => Self::new(
                1002,
                "E_PROBE_OPEN",
                message,
                Some(
                    selector
                        .as_ref()
                        .map_or_else(|| detail.clone(), |s| format!("{s}: {detail}")),
                ),
                &[
                    "探针未接入、USB 松动，或指定的序列号/地址找不到对应设备",
                    "Linux 下缺少 udev 权限规则（XR-DAP / CMSIS-DAP v2 / ST-Link 可运行 sudo haltd probe udev install；J-Link 由官方驱动注册 99-jlink.rules），或驱动未就绪",
                ],
                &[
                    "检查探针连接与 .haltd/local.yaml 中的序列号/选择器配置",
                    "Linux 下可运行 haltd probe udev status 检查并安装 USB udev 权限规则后重试",
                ],
                true,
            ),
            ProbeError::PermissionDenied { detail } => Self::new(
                1018,
                "E_PROBE_PERMISSION",
                message,
                Some(detail.clone()),
                &["当前用户没有探针设备的读写权限"],
                &[
                    "Linux 下运行 sudo haltd probe udev install（SSH/无头环境可加 --group plugdev 或 --mode 0666），然后重新插拔探针",
                ],
                true,
            ),
            ProbeError::ProbeBusy { detail } => Self::new(
                1008,
                "E_SESSION_BUSY",
                message,
                Some(detail.clone()),
                &["探针正被另一调试会话或厂商工具独占（如 J-Link Commander / STM32CubeProgrammer / Ozone）"],
                &["关闭独占探针的程序或停止另一处调试会话后再重试"],
                true,
            ),
            ProbeError::ConnectFailed { target, detail } => Self::new(
                1003,
                "E_CONNECT_CORE",
                message,
                Some(format!("{target}: {detail}")),
                &[
                    "目标板未上电（VTref 电压异常）或 SWDIO/SWCLK/GND 接线松动",
                    "\"device\" 芯片型号拼写错误，或固件复用了 SWD 引脚 / 进入了低功耗睡眠模式",
                    "SWD 通信速率（speed）过高导致信号完整性不足",
                ],
                &[
                    "检查目标板供电与 SWD 接线（VTref / SWDIO / SWCLK / GND）",
                    "使用 \"Haltd: Select Device\" 核对器件名，或将 \"speed\" 降至 1000 kHz 再试",
                    "若芯片处于睡眠或关闭 SWD 状态，尝试按住复位键后再连接",
                ],
                true,
            ),
            ProbeError::FlashFailed { detail } => Self::new(
                1005,
                "E_FLASH",
                message,
                Some(detail.clone()),
                &[
                    "目标芯片开启了 Flash 读/写保护（RDP / WRP / PCROP）",
                    ".haltd/project.yaml 中的 target.device 型号与实际芯片 Flash 大小或布局不符",
                    "烧录过程供电不稳或 ELF 链接地址超出 Flash 范围",
                ],
                &[
                    "核对 \"device\" 型号并检查链接脚本中的 Flash 起始地址与大小",
                    "解除芯片读/写保护后重试烧录",
                ],
                true,
            ),
            ProbeError::BreakpointLimit { kind } => Self::new(
                1012,
                "E_HW_BP_LIMIT",
                message,
                Some((*kind).to_owned()),
                &[
                    "硬件断点（FPB）或数据观察点（DWT）比较器已全部占用（Cortex-M 通常为 4~8 个）",
                    "Flash 断点不可用、已被禁用，或同时连接的外部调试器占用了比较器",
                ],
                &["删除不需要的断点/观察点，或启用支持的 Flash 断点"],
                true,
            ),
            ProbeError::Timeout { op, detail } => Self::new(
                1017,
                "E_TIMEOUT",
                message,
                Some(format!("{op}: {detail}")),
                &[
                    "探针操作在规定超时内未响应（无线高延迟链路丢包、总线挂死或设备掉线）",
                ],
                &["检查无线信号/USB 线缆质量及目标板运行状态后重试"],
                true,
            ),
            ProbeError::NotConnected | ProbeError::ActorStopped => Self::new(
                1002,
                "E_PROBE_OPEN",
                message,
                None,
                &[
                    "探针未连接、物理链路断开，或后台探针线程已停止",
                    "探针被其他程序独占，或连接期间意外掉线",
                ],
                &[
                    "检查探针连接与指示灯，重新启动调试会话",
                    "关闭独占探针的其他程序后重试",
                ],
                true,
            ),
            ProbeError::Call { func, code, detail } => {
                let clean = detail.strip_prefix(": ").unwrap_or(detail);
                let full_detail = if clean.is_empty() {
                    format!("{func} returned {code}")
                } else {
                    format!("{func} returned {code}: {clean}")
                };
                Self::new(
                    1003,
                    "E_CONNECT_CORE",
                    message,
                    Some(full_detail),
                    &[
                        "探针底层调用失败，可能因 SWD 接触不良、目标未上电或掉线引起",
                        "若在低功耗或高主频波动场景下发生，请尝试降低 SWD 速率",
                    ],
                    &[
                        "检查目标板供电与 SWD 接线（VTref / SWDIO / SWCLK / GND）",
                        "若故障持续，运行 \"Haltd: Collect Diagnostics\" 查看底层调用日志",
                    ],
                    true,
                )
            }
            ProbeError::Memory { addr, len, detail } => {
                let clean = detail.strip_prefix(": ").unwrap_or(detail);
                let full_detail = if clean.is_empty() {
                    format!("{len} bytes @ {addr:#010x}")
                } else {
                    format!("{len} bytes @ {addr:#010x}: {clean}")
                };
                Self::new(
                    1007,
                    "E_MEM_ACCESS",
                    message,
                    Some(full_detail),
                    &[
                        "访问的目标地址未映射、越界或指针无效，触发总线错误（BusFault / HardFault）",
                        "访问外设寄存器前未使能对应的 RCC 时钟，或目标处于低功耗模式",
                    ],
                    &[
                        "核对地址是否在有效 RAM/Flash/外设区间内",
                        "若读取外设寄存器，先确认其总线时钟已开启",
                    ],
                    true,
                )
            }
            ProbeError::Unsupported(what) => Self::new(
                1099,
                "E_UNSUPPORTED",
                message,
                Some(what.clone()),
                &["当前探针后端、固件或目标芯片不支持该能力"],
                &["升级探针驱动/固件或检查当前后端能力支持情况"],
                true,
            ),
            ProbeError::Other(msg) => Self::from_message(msg),
        }
    }
}

impl From<ProbeError> for Diagnostic {
    fn from(error: ProbeError) -> Self {
        Self::from(&error)
    }
}

impl From<&SymbolError> for Diagnostic {
    fn from(error: &SymbolError) -> Self {
        let message = error.to_string();
        match error {
            SymbolError::Io { .. } | SymbolError::Object(_) | SymbolError::Dwarf(_) => Self::new(
                1004,
                "E_ELF",
                message.clone(),
                Some(message),
                &[
                    "ELF 文件不存在、路径错误或未完成编译（请确认 .haltd/project.yaml 的 target.elf）",
                    "文件损坏、不是小端 ARM ELF，或编译时未开启调试信息（-g）",
                ],
                &[
                    "核对 .haltd/project.yaml 中的 target.elf 路径并先执行固件构建",
                    "确认编译器开启了 -g（推荐 -gdwarf-5 或 -g）",
                ],
                true,
            ),
            SymbolError::Memory(detail) => Self::new(
                1007,
                "E_MEM_ACCESS",
                message,
                Some(detail.clone()),
                &["读取指针或内存变量时目标返回内存访问失败（空指针、野指针或未使能区域）"],
                &["检查指针值是否合法以及所在内存区域是否可读"],
                false,
            ),
            SymbolError::Parse(_)
            | SymbolError::NotFound(_)
            | SymbolError::Ambiguous { .. }
            | SymbolError::Type(_) => Self::new(
                1010,
                "E_SYMBOL",
                message.clone(),
                Some(message),
                &[
                    "表达式语法有误，或该符号在 ELF 调试信息中不存在",
                    "符号存在多个重名候选（需要加命名空间），或局部变量在当前帧被优化",
                ],
                &["核对表达式拼写；必要时使用完整命名空间（如 fw::g_state）"],
                false,
            ),
        }
    }
}

impl From<SymbolError> for Diagnostic {
    fn from(error: SymbolError) -> Self {
        Self::from(&error)
    }
}

impl From<EngineError> for Diagnostic {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::Probe(probe) => Self::from(probe),
            EngineError::Symbol(symbol) => Self::from(symbol),
            EngineError::Other(msg) => Self::from_message(&msg),
        }
    }
}

impl From<String> for Diagnostic {
    fn from(message: String) -> Self {
        Self::from_message(&message)
    }
}

impl From<&str> for Diagnostic {
    fn from(message: &str) -> Self {
        Self::from_message(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_probe_load_to_dll_not_found() {
        let diag = Diagnostic::from(ProbeError::LibraryLoad {
            backend: "J-Link",
            path: Some("/opt/libjlinkarm.so".to_owned()),
            detail: "missing".to_owned(),
        });
        assert_eq!(diag.code, "E_DLL_NOT_FOUND");
        assert!(diag.show_user);
        assert!(!diag.causes.is_empty());
        assert!(!diag.actions.is_empty());
    }

    #[test]
    fn maps_probe_open_and_busy_errors() {
        let diag = Diagnostic::from(ProbeError::ProbeNotFound {
            selector: None,
            detail: "No emulators connected via USB".to_owned(),
        });
        assert_eq!(diag.code, "E_PROBE_OPEN");
        assert!(diag.show_user);

        let serial = Diagnostic::from(ProbeError::ProbeNotFound {
            selector: Some("12345".to_owned()),
            detail: "no J-Link with serial number 12345 found".to_owned(),
        });
        assert_eq!(serial.code, "E_PROBE_OPEN");

        let denied = Diagnostic::from(ProbeError::PermissionDenied {
            detail: "12345".to_owned(),
        });
        assert_eq!(denied.code, "E_PROBE_PERMISSION");

        let busy = Diagnostic::from(ProbeError::ProbeBusy {
            detail: "already claimed by J-Link Commander".to_owned(),
        });
        assert_eq!(busy.code, "E_SESSION_BUSY");
        assert!(busy.show_user);
    }

    #[test]
    fn maps_semantic_connect_flash_breakpoint_timeout_and_call_errors() {
        let connect = Diagnostic::from(ProbeError::ConnectFailed {
            target: "STM32H723VG".to_owned(),
            detail: "Could not connect to target.".to_owned(),
        });
        assert_eq!(connect.code, "E_CONNECT_CORE");
        assert!(connect
            .detail
            .as_deref()
            .unwrap()
            .contains("Could not connect"));

        let flash = Diagnostic::from(ProbeError::FlashFailed {
            detail: "Flash write failed".to_owned(),
        });
        assert_eq!(flash.code, "E_FLASH");
        assert!(flash.show_user);

        let bp = Diagnostic::from(ProbeError::BreakpointLimit {
            kind: "hardware breakpoints",
        });
        assert_eq!(bp.code, "E_HW_BP_LIMIT");
        assert!(bp.show_user);

        let timeout = Diagnostic::from(ProbeError::Timeout {
            op: "read_mem".to_owned(),
            detail: "no response in 200ms".to_owned(),
        });
        assert_eq!(timeout.code, "E_TIMEOUT");
        assert!(timeout.show_user);

        let call = Diagnostic::from(ProbeError::Call {
            func: "custom_op",
            code: -1,
            detail: ": low-level failure".to_owned(),
        });
        assert_eq!(call.code, "E_CONNECT_CORE");
        assert!(call
            .detail
            .as_deref()
            .unwrap()
            .contains("low-level failure"));
    }

    #[test]
    fn maps_elf_memory_and_unsupported_errors() {
        let elf = Diagnostic::from(SymbolError::Object("bad magic".to_owned()));
        assert_eq!(elf.code, "E_ELF");
        assert!(elf.show_user);

        let probe_mem = Diagnostic::from(ProbeError::Memory {
            addr: 0x2000_0000,
            len: 4,
            detail: ": transfer error".to_owned(),
        });
        assert_eq!(probe_mem.code, "E_MEM_ACCESS");
        assert!(probe_mem.show_user);

        let sym_mem = Diagnostic::from(SymbolError::Memory("bus error".to_owned()));
        assert_eq!(sym_mem.code, "E_MEM_ACCESS");
        assert!(!sym_mem.show_user);

        let unsup = Diagnostic::from(ProbeError::Unsupported("HSS".to_owned()));
        assert_eq!(unsup.code, "E_UNSUPPORTED");
        assert!(unsup.show_user);
    }

    #[test]
    fn preserves_target_is_running_summary_for_expected_failures() {
        let diag = Diagnostic::from("the target is running");
        assert_eq!(diag.code, "E_TARGET_RUNNING");
        assert!(!diag.show_user);
        assert_eq!(diag.message, "the target is running");
        assert_eq!(diag.user_summary(), "the target is running");
    }

    #[test]
    fn user_summary_includes_primary_cause_when_show_user() {
        let diag = Diagnostic::from(ProbeError::LibraryLoad {
            backend: "J-Link",
            path: None,
            detail: "missing".to_owned(),
        });
        let summary = diag.user_summary();
        assert!(summary.contains(&diag.message));
        assert!(summary.contains("可能原因："));
    }

    #[test]
    fn all_known_diagnostic_codes_map_to_expected_cli_exit_codes() {
        use haltd_protocol::{diagnostic_exit_code, exit_code};

        let expected = [
            ("E_DLL_NOT_FOUND", exit_code::NO_PROBE),
            ("E_PROBE_OPEN", exit_code::NO_PROBE),
            ("E_PROBE_PERMISSION", exit_code::NO_PROBE),
            ("E_CONNECT_CORE", exit_code::NO_PROBE),
            ("E_SESSION_BUSY", exit_code::PROBE_BUSY),
            ("E_SYMBOL", exit_code::SYMBOL_ERROR),
            ("E_ELF", exit_code::USAGE),
            ("E_CONFIG", exit_code::USAGE),
            ("E_FLASH", exit_code::TARGET_ERROR),
            ("E_MEM_ACCESS", exit_code::TARGET_ERROR),
            ("E_TARGET_RUNNING", exit_code::TARGET_ERROR),
            ("E_EXTERNAL_DEBUGGER", exit_code::TARGET_ERROR),
            ("E_HW_BP_LIMIT", exit_code::TARGET_ERROR),
            ("E_HSS_UNAVAILABLE", exit_code::TARGET_ERROR),
            ("E_TIMEOUT", exit_code::ASSERTION_FAILED),
            ("E_UNSUPPORTED", exit_code::TARGET_ERROR),
            ("E_INTERNAL", exit_code::TARGET_ERROR),
        ];
        for (code, exit) in expected {
            assert_eq!(diagnostic_exit_code(code), exit, "code={code}");
        }
    }
}
