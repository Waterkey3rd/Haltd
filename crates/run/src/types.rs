//! Domain types, quality accounting, and error contracts for Runs and Views.

use std::io;
use std::path::PathBuf;

use haltd_contracts::{RunId, SessionId};
use serde::{Deserialize, Serialize};

use crate::evidence::{ClockSegment, FaultCard, MissingResource, RttChannelSummary};

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("cannot mint a run ID: {0}")]
    CreateId(#[source] io::Error),
    #[error("not an HLREC v3 segment")]
    InvalidMagic,
    #[error("unsupported format version {0}")]
    UnknownVersion(u32),
    #[error("unsupported required feature bits: {0:#010x}")]
    UnsupportedRequiredFeatures(u32),
    #[error("corrupt frame: {0}")]
    CorruptFrame(String),
    #[error("corrupt manifest: {0}")]
    CorruptManifest(String),
    #[error("segment {segment} digest mismatch (expected {expected}, actual {actual})")]
    DigestMismatch {
        segment: u64,
        expected: String,
        actual: String,
    },
    #[error("run is already sealed and immutable")]
    AlreadySealed,
    #[error("unknown source {0:?}")]
    UnknownSource(SourceId),
    #[error("duplicate source {0:?}")]
    DuplicateSource(SourceId),
    #[error("non-monotonic source_seq for {source_id:?}: expected >= {expected_min}, got {got}")]
    NonMonotonicSourceSeq {
        source_id: SourceId,
        expected_min: u64,
        got: u64,
    },
    #[error("invalid window bounds: start {start_ns} > end {end_ns}")]
    InvalidWindow { start_ns: i64, end_ns: i64 },
    #[error("unknown pin {0:?}")]
    UnknownPin(PinId),
    #[error(
        "requested revision {requested:?} was evicted (earliest available: {earliest_available:?})"
    )]
    RevisionEvicted {
        requested: Revision,
        earliest_available: Revision,
    },
    #[error("requested revision {requested:?} exceeds current revision {current:?}")]
    FutureRevision {
        requested: Revision,
        current: Revision,
    },
    #[error("storage budget exhausted: wrote {written_bytes} bytes, limit {limit_bytes} bytes")]
    StorageFull {
        limit_bytes: u64,
        written_bytes: u64,
    },
    #[error("unknown RTT channel {0}")]
    UnknownRttChannel(u32),
    #[error("duplicate RTT channel {0}")]
    DuplicateRttChannel(u32),
    #[error("non-monotonic RTT byte_offset on ch{channel}: expected >= {expected_min}, got {got}")]
    NonMonotonicRttOffset {
        channel: u32,
        expected_min: u64,
        got: u64,
    },
    #[error("invalid clock segment: {0}")]
    InvalidClockSegment(String),
    #[error("bundle verification failed: {0}")]
    InvalidBundle(String),
}

pub type RunResult<T> = std::result::Result<T, RunError>;

/// Stable source identity within a run; display names are metadata only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceId(pub u32);

/// Monotonic published prefix revision of a run.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Revision(pub u64);

/// Identity of a pinned evidence window within a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PinId(pub u64);

/// Explicit time precision contract; never fabricate precision when unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TimeQuality {
    #[default]
    Unknown,
    HostCaptureOnly,
    TargetSynced {
        estimated_error_ns: u64,
    },
}

/// Static description of one signal/channel source inside a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDesc {
    pub id: SourceId,
    pub name: String,
    pub unit: Option<String>,
    pub schema_rev: u32,
    pub time_quality: TimeQuality,
}

/// Raw sample value distinguishing valid zero from missing and invalid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SampleValue {
    Value(f64),
    Missing,
    Invalid,
}

impl SampleValue {
    pub fn finite(v: f64) -> Self {
        if v.is_finite() {
            Self::Value(v)
        } else {
            Self::Invalid
        }
    }
}

/// One raw observation before any display interpolation or reordering.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplePoint {
    pub source_seq: u64,
    pub host_capture_ns: i64,
    pub raw_tick: Option<u64>,
    pub value: SampleValue,
}

/// Bounded append batch belonging to one source. In-batch index preserves order.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub source_id: SourceId,
    pub schema_rev: u32,
    pub samples: Vec<SamplePoint>,
}

/// Discontinuity or lifecycle boundary recorded alongside raw batches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BoundaryKind {
    Gap {
        source_id: Option<SourceId>,
        missed_samples: Option<u64>,
        reason: String,
    },
    Reset,
    ClockReanchor {
        previous_epoch: u64,
        new_epoch: u64,
    },
    BuildChanged {
        firmware_digest: Option<String>,
    },
    Stop,
    Resume,
    End,
}

impl BoundaryKind {
    /// Whether online/recompute ZOH or interpolation must reset across this boundary.
    pub fn breaks_continuity(&self) -> bool {
        matches!(
            self,
            Self::Gap { .. } | Self::Reset | Self::ClockReanchor { .. } | Self::BuildChanged { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundaryEvent {
    pub seq: u64,
    pub host_time_ns: i64,
    pub kind: BoundaryKind,
}

/// Loss counter that explicitly preserves "occurred, exact count unknown".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LossCount {
    Exact { count: u64 },
    Unknown,
}

impl Default for LossCount {
    fn default() -> Self {
        Self::Exact { count: 0 }
    }
}

impl LossCount {
    pub fn add_exact(&mut self, n: u64) {
        if let Self::Exact { count } = self {
            *count = count.saturating_add(n);
        }
    }

    pub fn mark_unknown(&mut self) {
        *self = Self::Unknown;
    }

    pub fn is_zero(self) -> bool {
        matches!(self, Self::Exact { count: 0 })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IncompleteReason {
    MissingSealMarker,
    MissingSegment {
        seq: u64,
    },
    TruncatedTail {
        dropped_tail_bytes: u64,
    },
    PreWindowTruncated,
    PostWindowTruncated,
    StorageFull {
        limit_bytes: u64,
        written_bytes: u64,
    },
    MissingIndex,
}

/// Overall completeness state of a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum RunCompleteness {
    Active,
    Sealed,
    Incomplete { reasons: Vec<IncompleteReason> },
    Recovered { dropped_tail_bytes: u64 },
}

/// Per-source quality accounting separating capture, persistence, subscriber, and late losses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceQuality {
    pub source_id: SourceId,
    pub name: String,
    pub unit: Option<String>,
    pub received_samples: u64,
    pub persisted_samples: u64,
    pub unpersisted_samples: u64,
    pub capture_gaps: LossCount,
    pub recorder_dropped: u64,
    pub subscriber_skipped: u64,
    pub late_arrivals: u64,
    pub time_quality: TimeQuality,
}

/// Read-only quality snapshot attached to one view revision (`VIEW-QUALITY@1` input).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualitySnapshot {
    pub run_id: String,
    pub revision: Revision,
    pub completeness: RunCompleteness,
    pub sources: Vec<SourceQuality>,
}

/// Planned vs actual coverage for a pinned window; never replaces actual with planned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowCoverage {
    pub pin_id: PinId,
    pub planned_start_ns: i64,
    pub planned_end_ns: i64,
    pub actual_start_ns: Option<i64>,
    pub actual_end_ns: Option<i64>,
    pub complete: bool,
    pub missing_pre_window: bool,
    pub missing_post_window: bool,
    pub segment_seqs: Vec<u64>,
    pub sealed_dir: Option<PathBuf>,
}

/// Immutable run provenance metadata stored in the header and manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunMetadata {
    pub run_id: String,
    pub session_id: Option<String>,
    pub firmware_digest: Option<String>,
    pub resolved_plan_digest: Option<String>,
    pub time_quality: TimeQuality,
    pub created_host_ns: i64,
}

impl RunMetadata {
    pub fn new(run_id: RunId, session_id: Option<SessionId>, created_host_ns: i64) -> Self {
        Self {
            run_id: run_id.to_string(),
            session_id: session_id.map(|id| id.to_string()),
            firmware_digest: None,
            resolved_plan_digest: None,
            time_quality: TimeQuality::HostCaptureOnly,
            created_host_ns,
        }
    }

    pub fn parsed_run_id(&self) -> Result<RunId, haltd_contracts::IdentityError> {
        self.run_id.parse()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSummary {
    pub id: SourceId,
    pub name: String,
    pub unit: Option<String>,
    pub schema_rev: u32,
    pub samples: u64,
    pub capture_gaps: LossCount,
    pub recorder_dropped: u64,
    pub time_quality: TimeQuality,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentManifestEntry {
    pub seq: u64,
    pub file: String,
    pub bytes: u64,
    pub blake3_hex: String,
    pub samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub min_revision: Revision,
    pub max_revision: Revision,
    pub sealed: bool,
}

/// O(1) manifest-level summary of a run (`RUN-SUMMARY@1` input); never scans raw segments.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub run_id: String,
    pub format_version: u32,
    pub completeness: RunCompleteness,
    pub firmware_digest: Option<String>,
    pub resolved_plan_digest: Option<String>,
    pub time_quality: TimeQuality,
    pub created_host_ns: i64,
    pub planned_window_ns: Option<(i64, i64)>,
    pub actual_bounds_ns: Option<(i64, i64)>,
    pub total_samples: u64,
    pub sources: Vec<SourceSummary>,
    pub segments: Vec<SegmentManifestEntry>,
    pub pinned_windows: Vec<WindowCoverage>,
    #[serde(default)]
    pub rtt_channels: Vec<RttChannelSummary>,
    #[serde(default)]
    pub clock_segments: Vec<ClockSegment>,
    #[serde(default)]
    pub fault_cards: Vec<FaultCard>,
    #[serde(default)]
    pub missing_resources: Vec<MissingResource>,
    #[serde(default)]
    pub storage_bytes: u64,
}
