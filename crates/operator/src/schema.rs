//! Read-only operator manifests, streaming input events, and generic derived output schemas.
//!
//! All derived outputs (`DerivedWaveform`, `DerivedTable`, `DerivedSpan`, `DiagnosticCard`)
//! are generic so third-party decoders can be added with zero kernel, gateway, or WebUI edits.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use haltd_run::{RunError, TimeQuality};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current operator wire/schema version for M3 read-only operators.
pub const OPERATOR_SCHEMA_VERSION: u32 = 1;

/// Typed errors returned by the offline read-only operator runtime, cache, and diff engine.
#[derive(Debug, thiserror::Error)]
pub enum OperatorError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("run error: {0}")]
    Run(#[from] RunError),
    #[error("operator manifest invalid: {0}")]
    ManifestInvalid(String),
    #[error("operator {operator_id:?} is not read-only and is rejected by M3 policy")]
    NonReadOnlyRejected { operator_id: String },
    #[error("operator {operator_id:?} attempted forbidden hardware action: {detail}")]
    HardwareActionForbidden { operator_id: String, detail: String },
    #[error("unknown builtin operator {0:?}")]
    UnknownBuiltin(String),
    #[error("operator {operator_id:?} exceeded timeout of {timeout_ms} ms")]
    TimeoutExceeded {
        operator_id: String,
        timeout_ms: u64,
    },
    #[error("operator input size {bytes} bytes exceeds limit {limit_bytes} bytes")]
    InputLimitExceeded { bytes: usize, limit_bytes: usize },
    #[error("operator {operator_id:?} output {output_bytes} bytes exceeds limit {limit_bytes} bytes (amplification {ratio:.2}x)")]
    OutputAmplificationExceeded {
        operator_id: String,
        output_bytes: usize,
        limit_bytes: usize,
        ratio: f64,
    },
    #[error("operator subprocess {operator_id:?} failed (code {code:?}): {stderr}")]
    SubprocessFailed {
        operator_id: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("operator protocol violation from {operator_id:?}: {detail}")]
    ProtocolViolation { operator_id: String, detail: String },
    #[error("derived cache error: {0}")]
    CacheError(String),
}

pub type OperatorResult<T> = std::result::Result<T, OperatorError>;

/// How an operator is executed by the offline host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum OperatorRuntime {
    /// Statically-linked official Rust operator inside `haltd-operator`.
    BuiltinRust { name: String },
    /// Out-of-process read-only Python script speaking NDJSON over stdin/stdout pipes.
    PythonSubprocess {
        script: String,
        #[serde(default)]
        python: Option<String>,
    },
    /// Out-of-process read-only executable speaking NDJSON over stdin/stdout pipes.
    CommandSubprocess { command: Vec<String> },
}

/// Input stream declared by an operator manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum OperatorInputDecl {
    RawRtt {
        channel: u32,
    },
    /// Generic byte-stream input (hardware RTT `0..15` or external UART/CAN `16+`).
    /// When `channel` is `None`, the caller binds the channel dynamically at attach/run time.
    ByteStream {
        #[serde(default)]
        channel: Option<u32>,
    },
    ScalarTrack {
        name: String,
    },
}

/// Optional read-only session metadata injected into operator `init` (e.g. ELF path for `defmt`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorSessionContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

impl OperatorSessionContext {
    pub fn is_empty(&self) -> bool {
        self.elf_path.is_none() && self.firmware_digest.is_none() && self.workspace.is_none()
    }
}

/// Generic derived view kinds supported without modifying kernel/gateway/WebUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DerivedViewKind {
    Waveform,
    Table,
    Span,
    DiagnosticCard,
}

/// Output stream declared by an operator manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorOutputDecl {
    pub id: String,
    pub kind: DerivedViewKind,
    #[serde(default)]
    pub unit: Option<String>,
}

/// Declarative manifest describing one read-only offline operator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub runtime: OperatorRuntime,
    /// Must be `true`; M3 rejects any operator requesting write/hardware privileges.
    pub read_only: bool,
    #[serde(default)]
    pub inputs: Vec<OperatorInputDecl>,
    #[serde(default)]
    pub outputs: Vec<OperatorOutputDecl>,
    #[serde(default = "default_knowledge_version")]
    pub knowledge_version: String,
}

fn default_schema_version() -> u32 {
    OPERATOR_SCHEMA_VERSION
}

fn default_knowledge_version() -> String {
    "v1".to_owned()
}

impl OperatorManifest {
    /// Load and validate a manifest JSON file from disk.
    pub fn load(path: &Path) -> OperatorResult<Self> {
        let raw = std::fs::read_to_string(path)?;
        let manifest: Self = serde_json::from_str(&raw)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Enforce M3 read-only and schema invariants before execution.
    pub fn validate(&self) -> OperatorResult<()> {
        if self.schema_version != OPERATOR_SCHEMA_VERSION {
            return Err(OperatorError::ManifestInvalid(format!(
                "unsupported schemaVersion {} (expected {OPERATOR_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.id.trim().is_empty() {
            return Err(OperatorError::ManifestInvalid(
                "operator id must be non-empty".to_owned(),
            ));
        }
        if self.version.trim().is_empty() {
            return Err(OperatorError::ManifestInvalid(
                "operator version must be non-empty".to_owned(),
            ));
        }
        if !self.read_only {
            return Err(OperatorError::NonReadOnlyRejected {
                operator_id: self.id.clone(),
            });
        }
        if let OperatorRuntime::CommandSubprocess { command } = &self.runtime {
            if command.is_empty() || command[0].trim().is_empty() {
                return Err(OperatorError::ManifestInvalid(
                    "commandSubprocess requires a non-empty command".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Chunk-size-agnostic input events streamed to read-only operators.
///
/// Gaps, resets, clock reanchors, and end-of-stream are delivered explicitly so
/// operators never infer discontinuities from timestamp intervals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum OperatorInputEvent {
    Bytes {
        channel: u32,
        byte_offset: u64,
        host_capture_ns: i64,
        #[serde(default)]
        raw_tick: Option<u64>,
        #[serde(default)]
        clock_epoch: u64,
        time_quality: TimeQuality,
        read_boundary: bool,
        data_base64: String,
    },
    Sample {
        source_id: u32,
        source_name: String,
        #[serde(default)]
        unit: Option<String>,
        source_seq: u64,
        host_capture_ns: i64,
        #[serde(default)]
        raw_tick: Option<u64>,
        #[serde(default)]
        clock_epoch: u64,
        time_quality: TimeQuality,
        /// `None` represents explicit `SampleValue::Missing` or `Invalid`.
        value: Option<f64>,
        #[serde(default)]
        invalid: bool,
    },
    Gap {
        #[serde(default)]
        channel: Option<u32>,
        #[serde(default)]
        source_id: Option<u32>,
        host_time_ns: i64,
        #[serde(default)]
        missed: Option<u64>,
        reason: String,
    },
    Reset {
        host_time_ns: i64,
    },
    ClockReanchor {
        host_time_ns: i64,
        previous_epoch: u64,
        new_epoch: u64,
    },
    BuildChanged {
        host_time_ns: i64,
        #[serde(default)]
        firmware_digest: Option<String>,
    },
    End {
        #[serde(default)]
        host_time_ns: Option<i64>,
    },
}

/// Provenance back-pointer linking a derived output item to immutable raw evidence.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceRef {
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub channel: Option<u32>,
    #[serde(default)]
    pub source_id: Option<u32>,
    #[serde(default)]
    pub byte_offset_start: Option<u64>,
    #[serde(default)]
    pub byte_offset_end: Option<u64>,
    #[serde(default)]
    pub source_seq: Option<u64>,
    #[serde(default)]
    pub host_capture_ns: Option<i64>,
    #[serde(default)]
    pub time_quality: TimeQuality,
}

/// Severity level for derived spans and diagnostic cards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpanSeverity {
    #[default]
    Info,
    Warn,
    Error,
}

/// Single point on a derived waveform track; preserves missing/invalid distinctly from 0.0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedPoint {
    pub t_ns: i64,
    pub value: Option<f64>,
    #[serde(default)]
    pub invalid: bool,
    #[serde(default)]
    pub tentative: bool,
    #[serde(default)]
    pub clock_epoch: u64,
    pub time_quality: TimeQuality,
    #[serde(default)]
    pub evidence: EvidenceRef,
}

/// Derived numeric time series produced by a read-only operator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedWaveform {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub unit: Option<String>,
    pub time_quality: TimeQuality,
    pub points: Vec<DerivedPoint>,
}

/// One row in a derived protocol/event table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedTableRow {
    pub t_ns: i64,
    #[serde(default)]
    pub clock_epoch: u64,
    pub time_quality: TimeQuality,
    pub cells: BTreeMap<String, Value>,
    #[serde(default)]
    pub evidence: EvidenceRef,
}

/// Structured derived table (e.g. decoded CAN frames, aligned join table).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedTable {
    pub id: String,
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<DerivedTableRow>,
}

/// Derived time interval annotation (e.g. overcurrent window, CAN checksum burst).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedSpan {
    pub id: String,
    pub track: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub label: String,
    pub severity: SpanSeverity,
    pub time_quality: TimeQuality,
    pub detail: String,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
}

/// Structured derived diagnostic card (always read-only; never embeds executable actions).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticCard {
    pub id: String,
    pub title: String,
    pub severity: SpanSeverity,
    #[serde(default)]
    pub t_ns: Option<i64>,
    pub summary: String,
    #[serde(default)]
    pub metrics: BTreeMap<String, Value>,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    #[serde(default)]
    pub note: String,
}

/// Complete normalized derived output emitted by one operator execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedOutput {
    pub schema_version: u32,
    pub operator_id: String,
    pub operator_version: String,
    pub run_id: String,
    pub input_digest: String,
    pub cache_key: String,
    #[serde(default)]
    pub waveforms: Vec<DerivedWaveform>,
    #[serde(default)]
    pub tables: Vec<DerivedTable>,
    #[serde(default)]
    pub spans: Vec<DerivedSpan>,
    #[serde(default)]
    pub diagnostics: Vec<DiagnosticCard>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl DerivedOutput {
    /// Canonical JSON bytes of the derived content (independent of batch chunking).
    pub fn canonical_json(&self) -> OperatorResult<String> {
        Ok(serde_json::to_string(self)?)
    }

    /// Deterministic `blake3` digest over the canonical JSON representation.
    pub fn canonical_digest(&self) -> OperatorResult<String> {
        let json = self.canonical_json()?;
        Ok(blake3::hash(json.as_bytes()).to_hex().to_string())
    }
}

/// Mutable collector passed to Rust operators and populated from subprocess NDJSON output.
#[derive(Clone, Debug, Default)]
pub struct DerivedSink {
    waveforms: BTreeMap<String, DerivedWaveform>,
    tables: BTreeMap<String, DerivedTable>,
    spans: Vec<DerivedSpan>,
    diagnostics: Vec<DiagnosticCard>,
    warnings: Vec<String>,
}

impl DerivedSink {
    pub fn ensure_waveform(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        unit: Option<String>,
        time_quality: TimeQuality,
    ) -> &mut DerivedWaveform {
        let id = id.into();
        let name = name.into();
        self.waveforms
            .entry(id.clone())
            .or_insert_with(|| DerivedWaveform {
                id,
                name,
                unit,
                time_quality,
                points: Vec::new(),
            })
    }

    pub fn push_waveform_point(
        &mut self,
        id: &str,
        name: &str,
        unit: Option<&str>,
        point: DerivedPoint,
    ) {
        let wf = self.ensure_waveform(id, name, unit.map(str::to_owned), point.time_quality);
        wf.points.push(point);
    }

    pub fn ensure_table(
        &mut self,
        id: impl Into<String>,
        name: impl Into<String>,
        columns: Vec<String>,
    ) -> &mut DerivedTable {
        let id = id.into();
        let name = name.into();
        self.tables
            .entry(id.clone())
            .or_insert_with(|| DerivedTable {
                id,
                name,
                columns,
                rows: Vec::new(),
            })
    }

    pub fn push_table_row(&mut self, id: &str, name: &str, columns: &[&str], row: DerivedTableRow) {
        let table = self.ensure_table(id, name, columns.iter().map(|c| (*c).to_owned()).collect());
        table.rows.push(row);
    }

    pub fn push_span(&mut self, span: DerivedSpan) {
        self.spans.push(span);
    }

    pub fn push_diagnostic(&mut self, card: DiagnosticCard) {
        self.diagnostics.push(card);
    }

    pub fn push_warning(&mut self, warning: impl Into<String>) {
        self.warnings.push(warning.into());
    }

    /// Finalize into a canonically-ordered [`DerivedOutput`].
    pub fn into_output(
        mut self,
        manifest: &OperatorManifest,
        run_id: String,
        input_digest: String,
        cache_key: String,
    ) -> DerivedOutput {
        self.spans.sort_by(|a, b| {
            (a.start_ns, a.end_ns, &a.track, &a.id).cmp(&(b.start_ns, b.end_ns, &b.track, &b.id))
        });
        self.diagnostics
            .sort_by(|a, b| (a.t_ns, &a.id).cmp(&(b.t_ns, &b.id)));
        DerivedOutput {
            schema_version: OPERATOR_SCHEMA_VERSION,
            operator_id: manifest.id.clone(),
            operator_version: manifest.version.clone(),
            run_id,
            input_digest,
            cache_key,
            waveforms: self.waveforms.into_values().collect(),
            tables: self.tables.into_values().collect(),
            spans: self.spans,
            diagnostics: self.diagnostics,
            warnings: self.warnings,
        }
    }
}
