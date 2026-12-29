//! Probe abstraction shared by the J-Link backend, the mock probe and the
//! debugger core (DESIGN §5.1).

pub mod actor;
pub mod capabilities;
pub mod cortex_m;
pub mod flash;
pub mod memory;
mod recovery;
pub use recovery::Recovery;
pub mod sampler;
mod stats;

use serde::{Deserialize, Serialize};

pub use capabilities::{
    LinkProfile, ProbeCapabilities, ProbeConfig, ProbeDescriptor, ProbeKind, TransportKind,
};
pub use flash::{BreakpointHook, DownloadStats, FlashBackend, Progress};
pub use sampler::{
    HardwareSampler, HssApi, HssBlock, HssCaps, SampleBlock, SampleCaps, SampleFrame,
    SamplePollStats, SampleSourceKind, HSS_FLAG_TIMESTAMP_US, HSS_RECORD_HEADER_BYTES,
};
pub use stats::{CallStats, Histogram, HistogramSummary};

/// Default SWD clock. 4 MHz is the project's standard setting for the J-Link
/// V9; higher rates have to be proven stable by `jlbench` first.
pub const DEFAULT_SPEED_KHZ: u32 = 4000;

pub type Result<T, E = ProbeError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("not supported: {0}")]
    Unsupported(String),
    #[error("not connected to a target")]
    NotConnected,
    #[error(
        "failed to load {backend} library{}: {detail}",
        path.as_deref().map(|p| format!(" ({p})")).unwrap_or_default()
    )]
    LibraryLoad {
        backend: &'static str,
        path: Option<String>,
        detail: String,
    },
    #[error(
        "probe not found{}: {detail}",
        selector.as_deref().map(|s| format!(" ({s})")).unwrap_or_default()
    )]
    ProbeNotFound {
        selector: Option<String>,
        detail: String,
    },
    #[error("permission denied for probe: {detail}")]
    PermissionDenied { detail: String },
    #[error("probe is already in use: {detail}")]
    ProbeBusy { detail: String },
    #[error("failed to connect to {target}: {detail}")]
    ConnectFailed { target: String, detail: String },
    #[error("flash programming failed: {detail}")]
    FlashFailed { detail: String },
    #[error("all {kind} are in use")]
    BreakpointLimit { kind: &'static str },
    #[error("probe operation timed out ({op}): {detail}")]
    Timeout { op: String, detail: String },
    #[error("{func} failed (code {code}){detail}")]
    Call {
        func: &'static str,
        code: i32,
        /// Empty, or the probe library's last error prefixed with ": ".
        detail: String,
    },
    #[error("memory access of {len} bytes at {addr:#010x} failed{detail}")]
    Memory {
        addr: u32,
        len: usize,
        detail: String,
    },
    #[error("probe worker thread has stopped")]
    ActorStopped,
    #[error("{0}")]
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Interface {
    Jtag,
    Swd,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectCfg {
    pub device: String,
    pub interface: Interface,
    pub speed_khz: u32,
    /// Optional workspace root used to resolve custom `.haltd/packs` targets & overlays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<std::path::PathBuf>,
}

impl Default for ConnectCfg {
    fn default() -> Self {
        Self {
            device: "STM32H723VG".to_owned(),
            interface: Interface::Swd,
            speed_khz: DEFAULT_SPEED_KHZ,
            workspace: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProbeInfo {
    /// Selected origin, distinct from the physical serial on TCP and serial links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vid: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    pub kind: ProbeKind,
    pub transport: TransportKind,
    pub product: String,
    pub serial: Option<String>,
    pub firmware: String,
    pub hardware_version: String,
    pub dll_version: String,
    pub caps: u32,
    pub cap_names: Vec<String>,
    /// Extended capability bitmap, one byte per eight capabilities.
    pub caps_ex: Vec<u8>,
    /// Library symbols that were not found; the features using them degrade.
    pub missing_symbols: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TargetInfo {
    pub device: String,
    pub speed_khz: u32,
    pub cpuid: u32,
    pub hw_breakpoints: u32,
    pub halted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetKind {
    /// Default strategy of the probe (SYSRESETREQ on Cortex-M).
    Normal,
    /// Reset the core only, leaving peripherals untouched.
    Core,
    /// Pulse the nRESET pin.
    Pin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Reg {
    /// R0..=R15.
    R(u8),
    Xpsr,
    Msp,
    Psp,
    Primask,
    Basepri,
    Faultmask,
    Control,
    Fpscr,
    /// S0..=S31.
    S(u8),
}

impl Reg {
    pub const SP: Reg = Reg::R(13);
    pub const LR: Reg = Reg::R(14);
    pub const PC: Reg = Reg::R(15);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccessWidth {
    /// Let the probe pick the most efficient access size.
    #[default]
    Auto,
    U8,
    U16,
    U32,
}

impl AccessWidth {
    /// Width in bytes, or 0 for [`AccessWidth::Auto`].
    pub fn bytes(self) -> u32 {
        match self {
            AccessWidth::Auto => 0,
            AccessWidth::U8 => 1,
            AccessWidth::U16 => 2,
            AccessWidth::U32 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BpKind {
    Hw,
    Flash,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BpHandle(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WpHandle(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WpAccess {
    Read,
    Write,
    ReadWrite,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WatchpointSpec {
    pub addr: u32,
    /// Bits set here are ignored when comparing addresses.
    pub addr_mask: u32,
    pub access: WpAccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RttDirection {
    Up,
    Down,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RttStatus {
    pub bytes_transferred: u32,
    pub bytes_read: u32,
    pub host_overflows: i32,
    pub running: bool,
    pub up_buffers: i32,
    pub down_buffers: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RttChannel {
    pub index: u32,
    pub direction: RttDirection,
    pub name: String,
    pub size: u32,
    pub flags: u32,
}

pub trait RttApi {
    /// Start the RTT engine, scanning for the control block if `addr` is None.
    fn rtt_start(&mut self, control_block: Option<u32>) -> Result<()>;
    fn rtt_stop(&mut self) -> Result<()>;
    /// Returns None while the control block has not been found yet.
    fn rtt_num_buffers(&mut self, dir: RttDirection) -> Result<Option<u32>>;
    fn rtt_channel(&mut self, dir: RttDirection, index: u32) -> Result<RttChannel>;
    fn rtt_status(&mut self) -> Result<RttStatus>;
    fn rtt_read(&mut self, channel: u32, buf: &mut [u8]) -> Result<usize>;
    fn rtt_write(&mut self, channel: u32, data: &[u8]) -> Result<usize>;
}

/// Reserved: the first target board has no usable SWO pin (DESIGN §2).
pub trait SwoApi {}

/// One independent range. Transfer-level errors are returned by read_scatter.
pub struct ScatterRead<'a> {
    pub addr: u32,
    pub width: AccessWidth,
    pub buf: &'a mut [u8],
    pub status: Result<()>,
}

impl<'a> ScatterRead<'a> {
    pub fn new(addr: u32, buf: &'a mut [u8], width: AccessWidth) -> Self {
        Self {
            addr,
            buf,
            width,
            status: Ok(()),
        }
    }
}

/// Core Cortex-M debug probe contract shared across all backends.
pub trait ProbeBackend: Send {
    fn info(&self) -> ProbeInfo;

    /// Optional, redacted opening snapshot for the debug console. No live I/O.
    fn connection_note(&self) -> Option<&str> {
        None
    }

    /// Check the live connection before reuse. Drivers caching identity across
    /// reconnects must refresh it here, not simply return the opening snapshot.
    fn live_info(&mut self) -> Result<ProbeInfo> {
        self.is_halted()?;
        Ok(self.info())
    }

    fn capabilities(&self) -> ProbeCapabilities;
    fn connect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo>;
    fn disconnect(&mut self) -> Result<()>;

    /// Only the owning actor may replace a lost transport. Never replay a write.
    fn reconnect(&mut self, _cfg: &ConnectCfg) -> Result<TargetInfo> {
        Err(ProbeError::Unsupported("automatic reconnect".into()))
    }

    /// Like reconnect, but with the controller's total deadline and cancellation.
    fn reconnect_with(
        &mut self,
        cfg: &ConnectCfg,
        recovery: &std::sync::Arc<Recovery>,
    ) -> Result<TargetInfo> {
        recovery.remaining()?;
        self.reconnect(cfg)
    }

    fn halt(&mut self) -> Result<()>;
    fn resume(&mut self) -> Result<()>;
    fn step_instr(&mut self) -> Result<()>;
    fn reset(&mut self, kind: ResetKind, halt_after: bool) -> Result<()>;
    fn is_halted(&mut self) -> Result<bool>;

    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()>;
    fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()>;
    fn read_mem(&mut self, addr: u32, buf: &mut [u8], width: AccessWidth) -> Result<()>;
    fn write_mem(&mut self, addr: u32, data: &[u8], width: AccessWidth) -> Result<()>;

    fn read_scatter(&mut self, reads: &mut [ScatterRead<'_>]) -> Result<()> {
        for r in reads {
            r.status = self.read_mem(r.addr, r.buf, r.width);
        }
        Ok(())
    }

    // Optional capabilities and hooks.

    fn hardware_sampler(&mut self) -> Option<&mut dyn HardwareSampler> {
        None
    }

    fn flash_backend(&mut self) -> Option<&mut dyn FlashBackend> {
        None
    }

    /// Backends such as J-Link implement this hook to retain vendor HW/Flash
    /// breakpoints and native step coordination; backends returning `None` are
    /// driven via `engine::coresight::fpb`.
    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        None
    }

    /// Transitional raw HSS hook kept until Step 5 moves `crates/sampler` onto
    /// [`HardwareSampler`].
    fn hss(&mut self) -> Option<&mut dyn HssApi> {
        None
    }

    fn rtt(&mut self) -> Option<&mut dyn RttApi> {
        None
    }

    fn swo(&mut self) -> Option<&mut dyn SwoApi> {
        None
    }

    /// Change the interface clock, returning the rate actually in effect.
    fn set_speed(&mut self, _khz: u32) -> Result<u32> {
        Err(ProbeError::Unsupported("set_speed".to_owned()))
    }

    /// Latency statistics for each underlying library call.
    fn call_stats(&self) -> CallStats {
        CallStats::default()
    }
}

pub use ProbeBackend as Probe;

/// Convenience accessors available on every probe.
pub trait ProbeBackendExt: ProbeBackend {
    fn read_u32(&mut self, addr: u32) -> Result<u32> {
        let mut b = [0u8; 4];
        self.read_mem(addr, &mut b, AccessWidth::U32)?;
        Ok(u32::from_le_bytes(b))
    }

    fn write_u32(&mut self, addr: u32, v: u32) -> Result<()> {
        self.write_mem(addr, &v.to_le_bytes(), AccessWidth::U32)
    }

    /// Read-modify-write that only touches the bits in `set` and `clear`.
    fn modify_u32(&mut self, addr: u32, set: u32, clear: u32) -> Result<()> {
        let old = self.read_u32(addr)?;
        let new = (old & !clear) | set;
        if new != old {
            self.write_u32(addr, new)?;
        }
        Ok(())
    }
}

impl<P: ProbeBackend + ?Sized> ProbeBackendExt for P {}
pub use ProbeBackendExt as ProbeExt;
