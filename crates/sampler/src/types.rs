use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use haltd_catalog::PureVisualizers as Visualizers;
use probe_api::actor::{Priority, ProbeHandle};
use probe_api::memory::CachedMemory;
use probe_api::ProbeInfo;
use serde::Serialize;
use symbols::{MemoryReader, SymbolDb};

/// Background cached memory reader implementing [`symbols::MemoryReader`].
pub(crate) struct ProbeMemory(pub(crate) CachedMemory, Option<probe_api::ProbeError>);

impl ProbeMemory {
    pub(crate) fn with_priority(handle: ProbeHandle, priority: Priority) -> Self {
        Self(CachedMemory::with_priority(handle, priority), None)
    }

    // Renderers intentionally turn bad expressions into per-watch errors.
    // Reload must still distinguish a failed link from an unavailable variable.
    pub(crate) fn check_transport(&mut self) -> probe_api::Result<()> {
        self.1.take().map_or(Ok(()), Err)
    }
}

impl MemoryReader for ProbeMemory {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        self.0.read(addr, buf).map_err(|error| {
            let message = error.to_string();
            if !matches!(error, probe_api::ProbeError::Memory { .. }) {
                self.1.get_or_insert(error);
            }
            message
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Auto,
    Hss,
    Poll,
}

impl Mode {
    pub fn parse(text: Option<&str>) -> Result<Self, String> {
        match text.unwrap_or("auto") {
            "auto" => Ok(Mode::Auto),
            "hss" | "hw" | "probe-timed" => Ok(Mode::Hss),
            "poll" => Ok(Mode::Poll),
            other => Err(format!("unknown sampling mode {other:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SamplingConfig {
    pub hss_period_us: u32,
    pub watch_rate_hz: u32,
}

impl Default for SamplingConfig {
    fn default() -> Self {
        Self {
            hss_period_us: 1000,
            watch_rate_hz: 5,
        }
    }
}

/// Automatic decoding / Timeline behavior for unconfigured RTT channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RttAuto {
    pub decode: bool,
    pub timeline: bool,
}

impl Default for RttAuto {
    fn default() -> Self {
        Self {
            decode: true,
            timeline: true,
        }
    }
}

/// Everything needed to sample a connected target.
#[derive(Clone)]
pub struct Binding {
    pub handle: ProbeHandle,
    pub db: Arc<SymbolDb>,
    pub device: String,
    pub elf: PathBuf,
    pub speed_khz: u32,
    pub probe: ProbeInfo,
    /// `(start, end, is_ram)`. Empty means the memory map is unknown.
    pub memory: Vec<(u32, u32, bool)>,
    pub visualizer_files: Vec<PathBuf>,
    pub config: SamplingConfig,
    pub rtt_config: Option<PathBuf>,
    pub rtt_auto: RttAuto,
    pub workspace: Option<PathBuf>,
}

/// Told when a target becomes available or goes away.
pub trait BindListener: Send + Sync {
    fn bound(self: Arc<Self>, binding: &Binding, _caps: &probe_api::ProbeCapabilities);
    fn unbound(self: Arc<Self>);
    /// Called when active sampling loses the probe connection unexpectedly.
    /// Defaults to `unbound()`.
    fn disconnected(self: Arc<Self>, _reason: &str) {
        self.unbound();
    }
}

impl Binding {
    pub(crate) fn region_of(&self, addr: u32, size: u32) -> Option<bool> {
        self.memory
            .iter()
            .find(|(start, end, _)| addr >= *start && addr + size <= *end)
            .map(|(_, _, is_ram)| *is_ram)
    }
}

pub(crate) struct Bound {
    pub binding: Binding,
    pub rules: Mutex<Option<Visualizers>>,
}

/// Actual state of one sampled value.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesStatus {
    pub series_id: u32,
    pub name: String,
    pub root: String,
    pub mode: Mode,
    pub actual_mode: &'static str,
    pub rate_hz: f64,
    pub error: Option<String>,
}

/// Signal definition used for batch preset application.
#[derive(Clone, Debug)]
pub struct BatchSignal {
    pub expr: String,
    pub mode: Mode,
    pub group: Option<String>,
    pub color: Option<String>,
    pub priority: i32,
}

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) hss_records: AtomicU64,
    pub(crate) hss_lost: AtomicU64,
    pub(crate) skipped: AtomicU64,
    pub(crate) missing: AtomicU64,
    pub(crate) failed_values: AtomicU64,
    pub(crate) backlog: AtomicU64,
    pub(crate) ring_bytes: AtomicU64,
    pub(crate) hss_bytes: AtomicU64,
    pub(crate) hss_errors: AtomicU64,
    pub(crate) hss_halts: AtomicU64,
    pub(crate) poll_errors: AtomicU64,
    pub(crate) poll_cycles: AtomicU64,
}

/// The sampling rate in force, zero when sampling is off.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rate {
    pub rate_hz: u32,
    pub max_hz: u32,
}
