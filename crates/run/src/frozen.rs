//! Minimal frozen public surface descriptor for Haltd v2 (M5/P1-03).
//!
//! Explicitly separates product version, container/manifest/bundle/SDK schema
//! versions, supported required feature bitmask, and stability tiers so automated
//! tests catch accidental breaking drift before a 2.0 release freeze decision.

use serde::{Deserialize, Serialize};

use crate::bundle::BUNDLE_FORMAT_VERSION;
use crate::format::{HLREC_V3_VERSION, MANIFEST_VERSION_V3, SUPPORTED_REQUIRED_FEATURES};

/// Stability tier of one contract in the Haltd v2 public surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FrozenSurfaceTier {
    /// Candidate minimal public interface targeted for 2.0 freeze.
    FrozenV2Candidate,
    /// Opt-in preview seam; may evolve while preview channel is active.
    InternalPreviewOnly,
    /// Retained solely for 0.10.1 stable fallback until default cutover completes.
    DeprecatedLegacy,
}

/// One versioned contract in the minimal public surface registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenContractEntry {
    pub name: String,
    pub version: String,
    pub tier: FrozenSurfaceTier,
    pub format_or_schema: String,
    pub compatibility_rule: String,
}

/// Complete machine-checkable descriptor of the minimal Haltd v2 public surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenPublicSurface {
    pub product_version: String,
    pub hlrec_format_version: u32,
    pub manifest_version: u32,
    pub bundle_format_version: u32,
    pub supported_required_features: u32,
    pub operator_schema_version: u32,
    pub tool_manifest_schema_version: u32,
    pub pack_schema_version: u32,
    pub contracts: Vec<FrozenContractEntry>,
    pub non_frozen_notes: Vec<String>,
    pub surface_digest_blake3: String,
}

/// Build the canonical minimal public surface descriptor with deterministic `blake3` digest.
pub fn frozen_public_surface() -> FrozenPublicSurface {
    let contracts = vec![
        FrozenContractEntry {
            name: "hlrec.segment".to_owned(),
            version: format!("v{HLREC_V3_VERSION}"),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "HLREC\\x003\\n framed binary segment + blake3 seal".to_owned(),
            compatibility_rule: "Unknown required_features or RECORD_FLAG_REQUIRED tags fail fast; \
                                 optional tags skip by length; raw segments are immutable after seal."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "hlrec.run_manifest".to_owned(),
            version: format!("v{MANIFEST_VERSION_V3}"),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "run_manifest.json (atomic write, additive JSON fields)".to_owned(),
            compatibility_rule: "O(1) summary; missing or corrupt manifest falls back read-only to \
                                 raw segment scan with IncompleteReason::MissingIndex (never mutates disk)."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "hlrec.offline_bundle".to_owned(),
            version: format!("v{BUNDLE_FORMAT_VERSION}"),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "bundle_manifest.json + raw segments (executesCode=false)".to_owned(),
            compatibility_rule: "Readable on empty-cache boardless hosts; per-file blake3 verified; \
                                 missing resources (ELF/RTOS/index) listed explicitly; never executes code."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "operator.readonly_sdk".to_owned(),
            version: "v1".to_owned(),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "NDJSON stdin/stdout pipe + generic Waveform/Table/Span/DiagnosticCard"
                .to_owned(),
            compatibility_rule: "Read-only enforced; chunk-size (1/7/4096) invariant canonical output; \
                                 sidecar derived cache evictable without touching raw runs."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "tool.controlled_manifest".to_owned(),
            version: "v1".to_owned(),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "Observe/ParamTune/Exclusive manifest + BrokerPhase::ToolTransaction"
                .to_owned(),
            compatibility_rule: "Explicit primary-controller approval; no raw hex/MMIO write; process \
                                 exit after mutation latches RecoveryRequired with zero auto-retry."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "catalog.declarative_pack".to_owned(),
            version: "v1".to_owned(),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "Zero-Lua declarative type rules + ChipPackManifest + BackendSupportMatrix"
                .to_owned(),
            compatibility_rule: "Zero Lua runtime; .FLM flash algorithms forbidden as passive pack data; \
                                 backend capabilities tracked independently across identify/connect/uid/debug/flash."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "dap.standard".to_owned(),
            version: "1.x".to_owned(),
            tier: FrozenSurfaceTier::FrozenV2Candidate,
            format_or_schema: "Standard Debug Adapter Protocol over stdio/TCP".to_owned(),
            compatibility_rule: "StopId-scoped non-reusable frameId/variablesReference; preserves foreign \
                                 FPB/DWT comparators; channel selection occurs strictly before new session."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "server.preview_rpc".to_owned(),
            version: "preview-v2".to_owned(),
            tier: FrozenSurfaceTier::InternalPreviewOnly,
            format_or_schema: "preview.* JSON-RPC methods behind --preview channel".to_owned(),
            compatibility_rule: "Brokered opt-in methods; not frozen until M2b A-G hardware cutover passes."
                .to_owned(),
        },
        FrozenContractEntry {
            name: "visualizer.lua_legacy".to_owned(),
            version: "0.10.1".to_owned(),
            tier: FrozenSurfaceTier::DeprecatedLegacy,
            format_or_schema: "crates/visualizer (mlua)".to_owned(),
            compatibility_rule: "Retained for 0.10.1 stable fallback only; superseded by zero-Lua haltd-catalog."
                .to_owned(),
        },
    ];

    let non_frozen_notes = vec![
        "This descriptor documents the candidate minimal public surface for M5/P1-03 review; \
         it does NOT by itself authorize switching the default release channel away from 0.10.1 \
         before all RELEASE.md A-G hardware gates pass."
            .to_owned(),
        "No external crates or Lua runtimes are required for offline run reading, bundle inspection, \
         or read-only operator execution."
            .to_owned(),
    ];

    let mut surface = FrozenPublicSurface {
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
        hlrec_format_version: HLREC_V3_VERSION,
        manifest_version: MANIFEST_VERSION_V3,
        bundle_format_version: BUNDLE_FORMAT_VERSION,
        supported_required_features: SUPPORTED_REQUIRED_FEATURES,
        operator_schema_version: 1,
        tool_manifest_schema_version: 1,
        pack_schema_version: 1,
        contracts,
        non_frozen_notes,
        surface_digest_blake3: String::new(),
    };
    let canonical = serde_json::to_vec(&surface).unwrap_or_default();
    surface.surface_digest_blake3 = blake3::hash(&canonical).to_hex().to_string();
    surface
}
