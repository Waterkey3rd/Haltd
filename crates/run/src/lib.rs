//! Offline-capable run storage, pinned windows, and isolated read views.
//!
//! A [`RunEngine`] appends synthetic or captured [`Batch`]es and
//! [`BoundaryEvent`]s to immutable-after-seal `HLREC\x003\n` segments with
//! incremental `blake3` digests. It never depends on probe drivers, `Session`,
//! or DAP. Multiple [`RunView`]s read live or offline runs independently
//! without sharing a global cursor or active source.

#![forbid(unsafe_code)]

mod align;
mod engine;
mod format;
mod reopen;
mod types;
mod view;

pub use align::{
    recompute_aligned, AlignedCell, AlignedRow, LateArrival, LateDisposition, LiveWatermarkAligner,
};
pub use engine::{RunConfig, RunEngine, RunSubscriber, SubscriberBatch};
pub use format::{
    HLREC_MAGIC_V3, HLREC_V3_VERSION, MANIFEST_FILE, MANIFEST_VERSION_V3, RECORD_FLAG_REQUIRED,
};
pub use reopen::OpenedRun;
pub use types::{
    Batch, BoundaryEvent, BoundaryKind, IncompleteReason, LossCount, PinId, QualitySnapshot,
    Revision, RunCompleteness, RunError, RunMetadata, RunResult, RunSummary, SamplePoint,
    SampleValue, SegmentManifestEntry, SourceDesc, SourceId, SourceQuality, SourceSummary,
    TimeQuality, WindowCoverage,
};
pub use view::{RunView, ViewId, ViewMode, ViewSnapshot};
