//! Zero-Lua offline knowledge catalog: pure-Rust declarative type visualizers,
//! hardware-admission read budgeting, declarative Pack validation (`.FLM` fenced),
//! and per-backend support matrix (M4/P1-02).
//!
//! Strictly offline with ZERO Lua runtime (`mlua`), ZERO probe drivers, and ZERO
//! `haltd-session`/`server`/`tokio` dependencies.

#![forbid(unsafe_code)]

mod pack;
mod pretty;

pub use pack::{
    official_pack_support_matrix, validate_pack, AxisStatus, BackendCapabilityRow,
    BackendSupportMatrix, ChipPackManifest, PackArtifact, PackArtifactKind, PackMemoryKind,
    PackMemoryRegion, ProbeBackendId, ValidatedPack, PACK_SCHEMA_VERSION,
};
pub use pretty::{
    inspect_static_type, AdmittedMemoryReader, DeclarativeChildProjection, DeclarativeTypeRule,
    LivePaths, PreparedInspect, PureVisualized, PureVisualizers, ReadAdmissionBudget,
    StaticFieldInfo, StaticTypeSummary,
};

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("YAML parse error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("symbol error: {0}")]
    Symbol(#[from] symbols::SymbolError),
    #[error(
        "visualizer read budget exceeded: {reads} reads / {bytes} bytes (limits: {max_reads} reads / {max_bytes} bytes)"
    )]
    ReadBudgetExceeded {
        reads: usize,
        bytes: usize,
        max_reads: usize,
        max_bytes: usize,
    },
    #[error("pack invalid: {0}")]
    PackInvalid(String),
    #[error(
        "executable .FLM flash algorithm {path:?} cannot be treated as passive pack data; \
         algorithm execution must use the controlled flashing transaction path"
    )]
    ExecutableFlmForbidden { path: String },
    #[error("pack artifact {path:?} blake3 mismatch (expected {expected}, actual {actual})")]
    ArtifactDigestMismatch {
        path: String,
        expected: String,
        actual: String,
    },
}

pub type CatalogResult<T> = std::result::Result<T, CatalogError>;
