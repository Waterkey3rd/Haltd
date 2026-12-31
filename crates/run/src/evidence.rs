//! Raw RTT byte evidence, piecewise clock reanchor segments, and structured fault cards.
//!
//! All three artifacts are stored losslessly in `HLREC v3` segments without
//! fabricating timing precision, mutating raw timestamps, or blocking on missing
//! ELF/RTOS metadata.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::types::{LossCount, TimeQuality};

/// Run-local channel IDs distinguish consecutive registrations of a physical stream.
/// Offsets describe the half-open interval that was offered for recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteStreamSpan {
    pub origin: ByteOrigin,
    pub physical_channel: u32,
    pub generation: u64,
    pub start: u64,
    pub end: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ByteOrigin {
    Rtt,
    External,
}

/// Static metadata for one raw RTT byte channel inside a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RttChannelDesc {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<ByteStreamSpan>,
    pub channel: u32,
    pub name: String,
    pub time_quality: TimeQuality,
}

pub use haltd_contracts::ByteChunk as RawRttChunk;

/// Per-channel raw RTT accounting surfaced in `RunSummary`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RttChannelSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<ByteStreamSpan>,
    pub channel: u32,
    pub name: String,
    pub chunks: u64,
    pub bytes_received: u64,
    pub bytes_persisted: u64,
    pub bytes_dropped: u64,
    pub byte_gaps: LossCount,
    pub time_quality: TimeQuality,
}

/// Origin domain of raw timestamps mapped by a [`ClockSegment`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ClockDomain {
    HostMonotonic,
    ProbeUs,
    /// Architecture-neutral target core cycle counter (e.g. ARM DWT CYCCNT, RISC-V mcycle).
    #[serde(alias = "targetCyccnt")]
    TargetCycleCounter {
        core_hz: u64,
    },
    TargetTimer {
        tick_hz: u64,
    },
}

/// Why a new piecewise clock epoch was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClockReanchorReason {
    Initial,
    HaltResume,
    TargetReset,
    DriftUpdate,
    CounterWrap,
}

/// One immutable piecewise clock mapping segment; never rewrites past raw ticks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClockSegment {
    pub clock_domain: ClockDomain,
    pub epoch: u64,
    pub mapping_version: u32,
    pub anchor_host_ns: i64,
    pub anchor_raw_tick: u64,
    pub ns_per_tick: f64,
    pub estimated_error_ns: Option<u64>,
    pub time_quality: TimeQuality,
    pub reason: ClockReanchorReason,
}

/// Timestamp projected from a raw tick within one explicit clock epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MappedTimestamp {
    pub epoch: u64,
    pub host_ns: i64,
    pub estimated_error_ns: Option<u64>,
    pub time_quality: TimeQuality,
}

/// Explicit error returned when requested timing analysis exceeds available evidence.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TimingEvidenceError {
    #[error("unknown clock epoch {epoch}")]
    UnknownEpoch { epoch: u64 },
    #[error("cannot interpolate across clock epochs {from_epoch} and {to_epoch}")]
    CrossEpochForbidden { from_epoch: u64, to_epoch: u64 },
    #[error(
        "insufficient time evidence: need <= {required_error_ns} ns error, actual quality {actual:?}"
    )]
    InsufficientTimeEvidence {
        required_error_ns: u64,
        actual: TimeQuality,
    },
}

/// Piecewise read-only clock mapper built from persisted [`ClockSegment`]s.
#[derive(Clone, Debug, Default)]
pub struct ClockMap {
    segments: BTreeMap<u64, ClockSegment>,
}

impl ClockMap {
    pub fn from_segments(segments: &[ClockSegment]) -> Self {
        let mut map = Self::default();
        for seg in segments {
            map.insert(seg.clone());
        }
        map
    }

    pub fn insert(&mut self, segment: ClockSegment) {
        self.segments.insert(segment.epoch, segment);
    }

    pub fn segment(&self, epoch: u64) -> Option<&ClockSegment> {
        self.segments.get(&epoch)
    }

    pub fn segments(&self) -> Vec<ClockSegment> {
        self.segments.values().cloned().collect()
    }

    /// Map a raw counter tick strictly inside its recorded `epoch`.
    /// Never interpolates across epochs and never alters the original raw tick.
    pub fn map_tick(
        &self,
        epoch: u64,
        raw_tick: u64,
    ) -> Result<MappedTimestamp, TimingEvidenceError> {
        let seg = self
            .segments
            .get(&epoch)
            .ok_or(TimingEvidenceError::UnknownEpoch { epoch })?;
        let delta_ticks = raw_tick as i128 - seg.anchor_raw_tick as i128;
        let delta_ns = (delta_ticks as f64 * seg.ns_per_tick).round() as i128;
        let host_ns = (i128::from(seg.anchor_host_ns) + delta_ns)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        Ok(MappedTimestamp {
            epoch,
            host_ns,
            estimated_error_ns: seg.estimated_error_ns,
            time_quality: seg.time_quality,
        })
    }

    /// Compute elapsed nanoseconds between two ticks ONLY when both belong to the
    /// same clock epoch and meet `max_allowed_error_ns` (e.g. 2 ms bus jitter check).
    pub fn checked_delta_ns(
        &self,
        epoch_a: u64,
        tick_a: u64,
        epoch_b: u64,
        tick_b: u64,
        max_allowed_error_ns: u64,
    ) -> Result<i64, TimingEvidenceError> {
        if epoch_a != epoch_b {
            return Err(TimingEvidenceError::CrossEpochForbidden {
                from_epoch: epoch_a,
                to_epoch: epoch_b,
            });
        }
        self.require_precision(epoch_a, max_allowed_error_ns)?;
        let a = self.map_tick(epoch_a, tick_a)?;
        let b = self.map_tick(epoch_b, tick_b)?;
        Ok(b.host_ns.saturating_sub(a.host_ns))
    }

    /// Verify that `epoch` carries a target-synced error budget within `max_allowed_error_ns`.
    pub fn require_precision(
        &self,
        epoch: u64,
        max_allowed_error_ns: u64,
    ) -> Result<u64, TimingEvidenceError> {
        let seg = self
            .segments
            .get(&epoch)
            .ok_or(TimingEvidenceError::UnknownEpoch { epoch })?;
        match seg.time_quality {
            TimeQuality::TargetSynced { estimated_error_ns }
                if estimated_error_ns <= max_allowed_error_ns =>
            {
                Ok(estimated_error_ns)
            }
            actual => Err(TimingEvidenceError::InsufficientTimeEvidence {
                required_error_ns: max_allowed_error_ns,
                actual,
            }),
        }
    }
}

/// Resource gap explicitly recorded on runs, fault cards, and offline bundles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MissingResource {
    MissingElf,
    MissingSymbols { detail: String },
    MissingRtos,
    MissingClockSync { detail: String },
    MissingIndex,
    TruncatedStorage { detail: String },
}

/// Stack frame captured on a fault card; missing ELF leaves `location_unavailable`.
///
/// Uses `u64` PC so 32-bit (Cortex-M / RV32) and 64-bit (RV64) targets share one contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultFrame {
    pub pc: u64,
    pub function: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub location_unavailable: Option<String>,
}

fn default_fault_arch() -> String {
    "arm-cortex-m".to_owned()
}

/// Watch value attached to a fault card with explicit capture time and precision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultWatchItem {
    pub name: String,
    pub value: String,
    pub unit: Option<String>,
    pub capture_ns: i64,
    pub time_quality: TimeQuality,
}

/// Optional RTOS snapshot on a fault card; absent RTOS never blocks stop reporting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RtosFaultContext {
    pub active_task: Option<String>,
    pub tasks_count: usize,
}

/// Architecture-neutral structured fault evidence card recorded inside a run and exportable to bundles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultCard {
    pub card_id: u64,
    /// Target architecture identifier (e.g. `"arm-cortex-m"`, `"riscv32"`, `"riscv64"`).
    #[serde(default = "default_fault_arch")]
    pub arch: String,
    /// Host time when the halt/fault was first observed (recorded before unwinding).
    pub observed_host_ns: i64,
    /// Associated session stop identity (`StopId::get()`), if available.
    pub stop_id: Option<u64>,
    pub exception: u32,
    pub exception_name: String,
    pub summary: String,
    pub imprecise: bool,
    /// Architecture-specific fault status/address registers keyed by canonical register name
    /// (e.g. `cfsr`/`hfsr`/`mmfar`/`bfar`/`afsr` on Cortex-M; `mcause`/`mepc`/`mtval` on RISC-V).
    #[serde(default)]
    pub fault_registers: BTreeMap<String, u64>,
    pub frames: Vec<FaultFrame>,
    pub watch_snapshot: Vec<FaultWatchItem>,
    pub rtos: Option<RtosFaultContext>,
    pub missing_resources: Vec<MissingResource>,
}

impl FaultCard {
    /// Helper building the canonical register map for ARM Cortex-M fault registers.
    pub fn cortex_m_registers(
        cfsr: u32,
        hfsr: u32,
        mmfar: u32,
        bfar: u32,
        afsr: u32,
    ) -> BTreeMap<String, u64> {
        BTreeMap::from([
            ("cfsr".to_owned(), u64::from(cfsr)),
            ("hfsr".to_owned(), u64::from(hfsr)),
            ("mmfar".to_owned(), u64::from(mmfar)),
            ("bfar".to_owned(), u64::from(bfar)),
            ("afsr".to_owned(), u64::from(afsr)),
        ])
    }
}
