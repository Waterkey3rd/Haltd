//! Offline-capable run storage, pinned windows, raw RTT, clock segments, fault cards,
//! minimal offline bundles, and isolated read views.
//!
//! A [`RunEngine`] appends synthetic or captured [`Batch`]es, [`RawRttChunk`]s,
//! [`ClockSegment`]s, [`FaultCard`]s, and [`BoundaryEvent`]s to immutable-after-seal
//! `HLREC\x003\n` segments with incremental `blake3` digests. It never depends on
//! probe drivers, `Session`, `tsdb`, or DAP.

#![forbid(unsafe_code)]

mod align;
mod bundle;
mod compat;
mod engine;
mod evidence;
mod export;
mod format;
mod frozen;
mod plan;
mod reopen;
mod types;
mod view;

pub use align::{
    recompute_aligned, AlignedCell, AlignedRow, LateArrival, LateDisposition, LiveWatermarkAligner,
};
pub use bundle::{
    BundleBuilder, BundleFileEntry, BundleManifest, BundleRequest, OpenedBundle, RedactionEntry,
    RedactionPolicy, RedactionReport, BUNDLE_FORMAT_VERSION, BUNDLE_MANIFEST_FILE,
};
pub use compat::{
    generate_compat_corpus, inspect_artifact_readonly, render_compat_matrix_markdown,
    verify_compat_corpus, ArtifactKind, CompatCorpusCase, CompatCorpusManifest,
    CompatInspectionReport, CompatMatrixReport, CompatMatrixRow, ReadabilityClass,
    COMPAT_CORPUS_SCHEMA_VERSION,
};
pub use engine::{RunConfig, RunEngine, RunSubscriber, SubscriberBatch};
pub use evidence::{
    ByteOrigin, ByteStreamSpan, ClockDomain, ClockMap, ClockReanchorReason, ClockSegment,
    FaultCard, FaultFrame, FaultWatchItem, MappedTimestamp, MissingResource, RawRttChunk,
    RtosFaultContext, RttChannelDesc, RttChannelSummary, TimingEvidenceError,
};
pub use export::{export_run_to_writer, resolve_run_dir, RunExportOptions};
pub use format::{
    hash_file_blake3, HLREC_MAGIC_V3, HLREC_V3_VERSION, MANIFEST_FILE, MANIFEST_VERSION_V3,
    RECORD_FLAG_REQUIRED, SUPPORTED_REQUIRED_FEATURES, TAG_CLOCK_SEGMENT, TAG_FAULT_CARD,
    TAG_RAW_RTT, TAG_RESOLVED_PLAN, TAG_RTT_DESC,
};
pub use frozen::{
    frozen_public_surface, FrozenContractEntry, FrozenPublicSurface, FrozenSurfaceTier,
};
pub use plan::{
    verify_actual_layout, ActualHardwareLayout, CapturePlan, DiskFullPolicy, LayoutVerification,
    PlanAdmission, PlanRejection, PlannedReadBlock, ResolvedPlan, ResolvedRttChannel,
    ResolvedSignal, RttChannelIntent, SignalConstraint, SignalIntent, SignalOrigin, StorageBudget,
    TriggerWindowIntent,
};
pub use reopen::OpenedRun;
pub use types::{
    Batch, BoundaryEvent, BoundaryKind, IncompleteReason, LossCount, PinId, QualitySnapshot,
    Revision, RunCompleteness, RunError, RunMetadata, RunResult, RunSummary, SamplePoint,
    SampleValue, SegmentManifestEntry, SourceDesc, SourceId, SourceQuality, SourceSummary,
    TimeQuality, WindowCoverage,
};
pub use view::{RunView, ViewId, ViewMode, ViewSnapshot};
