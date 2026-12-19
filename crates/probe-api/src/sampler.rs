//! Backend-agnostic hardware streaming sampler contract and transitional HSS types.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::Result;

/// Timing and framing source behind a [`HardwareSampler`] stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SampleSourceKind {
    /// J-Link HSS: merged word-aligned blocks with 32-bit microsecond counter ticks.
    JLinkHss,
    /// Probe-timed streaming frames delivered directly with probe microsecond timestamps.
    ProbeTimed,
}

/// Memory extent requested for hardware-timed sampling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleBlock {
    pub addr: u32,
    pub num_bytes: u32,
}

/// Hardware streaming capabilities reported by a [`HardwareSampler`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SampleCaps {
    pub kind: SampleSourceKind,
    pub max_blocks: u32,
    /// A nonzero value requires one power-of-two item per scalar, not merged ranges.
    #[serde(default)]
    pub max_item_bytes: u32,
    pub max_freq_hz: u32,
    pub min_freq_hz: u32,
    pub word_aligned: bool,
    pub merge_gap_bytes: u32,
    pub block_overhead_bytes: u32,
    pub clock_tick_ns: f64,
    pub delivery_latency_ns: i64,
    pub read_interval: Duration,
}

impl Default for SampleCaps {
    fn default() -> Self {
        Self {
            kind: SampleSourceKind::ProbeTimed,
            max_blocks: 8,
            max_item_bytes: 0,
            max_freq_hz: 1000,
            min_freq_hz: 20,
            word_aligned: false,
            merge_gap_bytes: 0,
            block_overhead_bytes: 0,
            clock_tick_ns: 1000.0,
            delivery_latency_ns: 0,
            read_interval: Duration::from_millis(10),
        }
    }
}

/// One unpacked sample frame delivered to the sampler hot path without extra allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleFrame<'a> {
    pub timestamp_ticks: u64,
    pub payload: &'a [u8],
    /// Already aligned by the backend. Never re-extend these ticks through HSS.
    pub host_unix_us: Option<i64>,
    /// Missing item byte offsets. Each item maps to an independent scalar.
    pub missing: &'a [usize],
}

/// Outcome returned by [`HardwareSampler::poll_samples`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SamplePollStats {
    pub records: u64,
    pub dropped_frames: u32,
    pub skipped: u32,
    pub missing: u64,
    pub failed_values: u64,
    pub backlog: u32,
    /// Responses already requested but not decoded (not device backlog).
    pub pending_reads: u8,
    pub ring_bytes: u32,
    pub sampling: Option<bool>,
}

/// Optional probe-side hardware streaming sampler capability.
pub trait HardwareSampler {
    fn sample_caps(&mut self) -> Result<SampleCaps>;
    fn start_sampling(&mut self, blocks: &[SampleBlock], period_us: u32) -> Result<()>;
    fn poll_samples(
        &mut self,
        scratch: &mut Vec<u8>,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats>;
    fn stop_sampling(&mut self) -> Result<()>;
    /// The final layout and period are known only after start.
    fn poll_interval(&self) -> Option<Duration> {
        None
    }
    fn stop_and_drain(
        &mut self,
        _on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        self.stop_sampling()?;
        Ok(SamplePollStats::default())
    }
}

/// Transitional alias kept for `crates/sampler` and `bins/jlbench` until Step 5
/// migrates them onto [`HardwareSampler`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HssBlock {
    pub addr: u32,
    pub num_bytes: u32,
}

/// Transitional HSS capability struct retired once Step 5 switches to [`SampleCaps`].
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct HssCaps {
    pub max_blocks: u32,
    pub max_freq_hz: u32,
    pub caps: u32,
    /// All eight words the library returned, including undocumented ones.
    pub raw: [u32; 8],
}

/// Make each HSS record's header a microsecond timestamp instead of a sequence number.
pub const HSS_FLAG_TIMESTAMP_US: u32 = 1;

/// J-Link HSS 4-byte record header length. To be kept private in `probe-jlink` after Step 5.
pub const HSS_RECORD_HEADER_BYTES: usize = 4;

/// Transitional raw HSS trait kept for `crates/sampler` and `bins/jlbench` until Step 5.
pub trait HssApi {
    fn hss_caps(&mut self) -> Result<HssCaps>;
    fn hss_start(&mut self, blocks: &[HssBlock], period_us: u32, flags: u32) -> Result<()>;
    /// Returns the number of bytes copied into `buf`.
    fn hss_read(&mut self, buf: &mut [u8]) -> Result<usize>;
    fn hss_stop(&mut self) -> Result<()>;
}
