//! Offline read-only Operator runtime, bounded AsOf alignment, deterministic sidecar
//! derived cache, static `Bytes -> Frame -> AsOf -> Span` pipeline, and anchored multi-run diff.
//!
//! Strictly offline: zero dependency on probe drivers, `haltd-session`, `engine`, `server`,
//! `tsdb`, `tokio`, or Lua. Never mutates raw `HLREC v3` segments or manifests.

#![forbid(unsafe_code)]

mod asof;
mod builtin;
mod cache;
pub mod decoder;
mod diff;
mod extract;
mod fixture;
mod host;
mod pipeline;
mod plugin;
mod proc_io;
mod schema;
mod stream_host;

pub use asof::{
    align_linear_bounded, asof_backward, discontinuity_times, AlignMatch, AlignMissingReason,
    AlignQuery, ReferenceSample,
};
pub use builtin::{create_builtin, CanFrameDecoder, ReadOnlyOperator, SyncU16FrameDecoder};
pub use cache::{canonicalize_json, CacheKeyInput, ProtectedAnnotation, SidecarCache};
pub use diff::{
    compare_runs, AnchorBoundaryKind, DiffAnchor, DiffRejectReason, DiffReport, DiffRequest,
    DiffStatus, ResolvedAnchorSide, SignalDiffSummary,
};
pub use extract::{chunk_events, extract_run_events, ExtractOptions};
pub use fixture::{generate_offline_fixtures, GeneratedFixtures};
pub use host::{run_operator, ExecutionLimits, OperatorExecution, RunOperatorRequest};
pub use pipeline::{
    run_static_pipeline, PipelineAlignMode, StaticPipelineConfig, StaticPipelineResult,
};
pub use plugin::{
    discover_plugins, load_discovered, DiscoveredPlugin, PluginConfigField, PluginManifest,
    PluginOrigin, PluginPermission, PluginRole, PluginUiDecl, PluginUiSlot, PLUGIN_MANIFEST_FILE,
    PLUGIN_SCHEMA_VERSION,
};
pub use proc_io::resolve_runtime_command;
pub use schema::{
    DerivedOutput, DerivedPoint, DerivedSink, DerivedSpan, DerivedTable, DerivedTableRow,
    DerivedViewKind, DerivedWaveform, DiagnosticCard, EvidenceRef, OperatorError,
    OperatorInputDecl, OperatorInputEvent, OperatorManifest, OperatorOutputDecl, OperatorResult,
    OperatorRuntime, OperatorSessionContext, SpanSeverity, OPERATOR_SCHEMA_VERSION,
};
pub use stream_host::StreamingOperatorSession;
