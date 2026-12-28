//! Declarative Chip Pack validation (`.FLM` fenced) and per-backend verification matrix (M4/P1-02).
//!
//! Enforces roadmap §6.2 & §8:
//! - Packs carry chip descriptors, memory maps, SVD paths, and pure declarative rules only.
//! - `.FLM` flash algorithm executables are NEVER accepted as passive pack data.
//! - Backend capabilities (`identify`, `connect`, `uid`, `debug`, `flash`) are tracked
//!   explicitly per backend (`jlink`, `probe-rs` ST-Link / CMSIS-DAP v2, `xrdap` wired /
//!   1:1 wireless / TCP preview); J-Link capabilities are never extrapolated to other probes.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{CatalogError, CatalogResult};

/// Current declarative Pack manifest schema version.
pub const PACK_SCHEMA_VERSION: u32 = 1;

/// Memory region classification inside a declarative chip Pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PackMemoryKind {
    Flash,
    Ram,
    Peripheral,
}

/// One memory region declared in a chip Pack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackMemoryRegion {
    pub name: String,
    pub start: u32,
    pub size: u32,
    pub kind: PackMemoryKind,
}

/// Artifact classification inside a Pack manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PackArtifactKind {
    ChipDescriptor,
    Svd,
    DeclarativeRule,
    /// Executable CMSIS flash algorithm — rejected as passive pack data!
    FlmAlgorithm,
}

/// Source-verified artifact entry inside a declarative Pack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackArtifact {
    pub path: String,
    pub kind: PackArtifactKind,
    pub blake3_hex: String,
}

/// Declarative Chip Pack manifest verified by the offline Catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChipPackManifest {
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    pub source_origin: String,
    pub family: String,
    pub chips: Vec<String>,
    pub memory_map: Vec<PackMemoryRegion>,
    #[serde(default)]
    pub svd_path: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<PackArtifact>,
}

/// Verified Pack summary produced by [`validate_pack`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedPack {
    pub id: String,
    pub version: String,
    pub family: String,
    pub chip_count: usize,
    pub region_count: usize,
    pub artifacts_verified: usize,
    pub pack_digest_blake3: String,
}

/// Validate a declarative [`ChipPackManifest`] and optional on-disk artifact digests.
///
/// Rejects `.FLM` flash algorithm executables (`ExecutableFlmForbidden`), invalid
/// memory maps, and `blake3` digest mismatches.
pub fn validate_pack(
    manifest: &ChipPackManifest,
    pack_root: Option<&Path>,
) -> CatalogResult<ValidatedPack> {
    if manifest.schema_version != PACK_SCHEMA_VERSION {
        return Err(CatalogError::PackInvalid(format!(
            "unsupported pack schemaVersion {} (expected {PACK_SCHEMA_VERSION})",
            manifest.schema_version
        )));
    }
    if manifest.id.trim().is_empty()
        || manifest.version.trim().is_empty()
        || manifest.family.trim().is_empty()
        || manifest.source_origin.trim().is_empty()
    {
        return Err(CatalogError::PackInvalid(
            "pack id, version, family, and sourceOrigin must be non-empty".to_owned(),
        ));
    }
    if manifest.chips.is_empty() {
        return Err(CatalogError::PackInvalid(
            "pack must declare at least one chip".to_owned(),
        ));
    }
    if manifest.memory_map.is_empty() {
        return Err(CatalogError::PackInvalid(
            "pack must declare at least one memory region".to_owned(),
        ));
    }
    validate_memory_regions(&manifest.memory_map)?;

    if let Some(svd) = &manifest.svd_path {
        if is_flm_path(svd) {
            return Err(CatalogError::ExecutableFlmForbidden { path: svd.clone() });
        }
    }

    let mut verified_artifacts = 0usize;
    for art in &manifest.artifacts {
        if matches!(art.kind, PackArtifactKind::FlmAlgorithm) || is_flm_path(&art.path) {
            return Err(CatalogError::ExecutableFlmForbidden {
                path: art.path.clone(),
            });
        }
        if art.blake3_hex.len() != 64 || !art.blake3_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CatalogError::PackInvalid(format!(
                "artifact {:?} has invalid blake3 digest {:?}",
                art.path, art.blake3_hex
            )));
        }
        if let Some(root) = pack_root {
            let rel = Path::new(&art.path);
            if rel.is_absolute()
                || rel.components().any(|c| {
                    matches!(
                        c,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
            {
                return Err(CatalogError::PackInvalid(format!(
                    "artifact path {:?} must be a safe relative path inside pack root",
                    art.path
                )));
            }
            let full = root.join(rel);
            let bytes = fs::read(&full)?;
            let actual = blake3::hash(&bytes).to_hex().to_string();
            if actual != art.blake3_hex {
                return Err(CatalogError::ArtifactDigestMismatch {
                    path: art.path.clone(),
                    expected: art.blake3_hex.clone(),
                    actual,
                });
            }
            verified_artifacts += 1;
        }
    }

    let canonical = serde_json::to_vec(manifest)?;
    let pack_digest_blake3 = blake3::hash(&canonical).to_hex().to_string();
    Ok(ValidatedPack {
        id: manifest.id.clone(),
        version: manifest.version.clone(),
        family: manifest.family.clone(),
        chip_count: manifest.chips.len(),
        region_count: manifest.memory_map.len(),
        artifacts_verified: verified_artifacts,
        pack_digest_blake3,
    })
}

fn is_flm_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("flm"))
}

fn validate_memory_regions(regions: &[PackMemoryRegion]) -> CatalogResult<()> {
    let mut intervals: Vec<(u64, u64, &str)> = Vec::with_capacity(regions.len());
    for r in regions {
        if r.name.trim().is_empty() || r.size == 0 {
            return Err(CatalogError::PackInvalid(format!(
                "memory region {:?} must have non-empty name and size > 0",
                r.name
            )));
        }
        let start = u64::from(r.start);
        let end = start + u64::from(r.size);
        if end > (u64::from(u32::MAX) + 1) {
            return Err(CatalogError::PackInvalid(format!(
                "memory region {:?} overflows 32-bit address space",
                r.name
            )));
        }
        intervals.push((start, end, r.name.as_str()));
    }
    intervals.sort_by_key(|&(s, e, _)| (s, e));
    for pair in intervals.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(CatalogError::PackInvalid(format!(
                "overlapping memory regions {:?} and {:?}",
                pair[0].2, pair[1].2
            )));
        }
    }
    Ok(())
}

/// Distinct hardware backend paths tracked independently in the Pack support matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProbeBackendId {
    JLink,
    ProbeRsStLink,
    ProbeRsCmsisDapV2,
    XrDapWired,
    XrDapWireless1To1,
    XrDapTcpPreview,
}

/// Explicit verification state for one `(backend, axis)` cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AxisStatus {
    Verified { evidence: String },
    SupportedUnverified { gap: String },
    PreviewOnly { note: String },
    Unsupported { reason: String },
}

/// Per-backend capability row across the 5 mandatory verification axes (roadmap §6.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendCapabilityRow {
    pub backend: ProbeBackendId,
    pub display_name: String,
    pub preview_channel_enabled: bool,
    pub identify: AxisStatus,
    pub connect: AxisStatus,
    pub uid: AxisStatus,
    pub debug: AxisStatus,
    pub flash: AxisStatus,
    pub notes: String,
}

/// Complete Pack & backend verification matrix (SSOT for CLI, RPC, and release reviews).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendSupportMatrix {
    pub schema_version: u32,
    pub rows: Vec<BackendCapabilityRow>,
    pub policy_note: String,
}

/// Canonical per-backend support matrix reflecting actual verified evidence (never extrapolates J-Link).
pub fn official_pack_support_matrix() -> BackendSupportMatrix {
    let f103_ev = "J-Link V9 (602710142) + STM32F103C8 (O2Debug/O2ReloadAlt) HIL";
    BackendSupportMatrix {
        schema_version: PACK_SCHEMA_VERSION,
        rows: vec![
            BackendCapabilityRow {
                backend: ProbeBackendId::JLink,
                display_name: "SEGGER J-Link (SWD)".to_owned(),
                preview_channel_enabled: true,
                identify: AxisStatus::Verified {
                    evidence: f103_ev.to_owned(),
                },
                connect: AxisStatus::Verified {
                    evidence: f103_ev.to_owned(),
                },
                uid: AxisStatus::Verified {
                    evidence: "STM32F103C8 UID + CPUID verified in P0-07 reload HIL".to_owned(),
                },
                debug: AxisStatus::Verified {
                    evidence: "P0-06a/b/c + P0-08: -O2 step, 4 HW + 4 FlashBP, DWT, DetachedRun"
                        .to_owned(),
                },
                flash: AxisStatus::Verified {
                    evidence: "P0-07 controlled A->B->A + physical mid-flash USB unplug (E1/E1b) & target 3.3V power-cut (E2) quarantine/recovery HIL (board-swap E3 deferred)"
                        .to_owned(),
                },
                notes: "Primary preview path; 30-min Gate G soak (18.04M samples, 0 recorder drops, P0 P99 -4.32%) & M3/M4/M5 HIL passed on Linux/F103; E3 board-swap, H723VG & Windows dual-VSIX pending before default cutover."
                    .to_owned(),
            },
            BackendCapabilityRow {
                backend: ProbeBackendId::ProbeRsStLink,
                display_name: "probe-rs (ST-Link)".to_owned(),
                preview_channel_enabled: true,
                identify: AxisStatus::Verified {
                    evidence: "ST-Link V2 (0483:3748:37C3BF71064E5734364C6D1143) discovered via haltd probe list"
                        .to_owned(),
                },
                connect: AxisStatus::Verified {
                    evidence: "ST-Link V2 + STM32F103C8 1800 kHz SWD attach verified on stable channel"
                        .to_owned(),
                },
                uid: AxisStatus::Verified {
                    evidence: "STM32F103C8 CPUID 0x411FC231 + 96-bit UID 02300210 52330001 3638414b verified"
                        .to_owned(),
                },
                debug: AxisStatus::SupportedUnverified {
                    gap: "Experimental preview ST-Link V2 + F103: HW BP, -O2 step and 4-channel 100 Hz Poll smoke passed; full preview debug gates pending"
                        .to_owned(),
                },
                flash: AxisStatus::SupportedUnverified {
                    gap: "Experimental preview ST-Link V2 + F103: guarded V1->V2 reload smoke and byte-exact 64 KiB restore passed; full preview flash gates pending"
                        .to_owned(),
                },
                notes: "Experimental preview: host polling up to 100 Hz; no hardware HSS, native RTT or FlashBP."
                    .to_owned(),
            },
            BackendCapabilityRow {
                backend: ProbeBackendId::ProbeRsCmsisDapV2,
                display_name: "probe-rs (CMSIS-DAP v2)".to_owned(),
                preview_channel_enabled: true,
                identify: AxisStatus::SupportedUnverified {
                    gap: "no CMSIS-DAP v2 probe verified on v2 preview yet".to_owned(),
                },
                connect: AxisStatus::SupportedUnverified {
                    gap: "experimental preview; connection unverified".to_owned(),
                },
                uid: AxisStatus::SupportedUnverified {
                    gap: "UID read parity unverified".to_owned(),
                },
                debug: AxisStatus::SupportedUnverified {
                    gap: "experimental preview debug awaits full hardware gates".to_owned(),
                },
                flash: AxisStatus::SupportedUnverified {
                    gap: "experimental preview flash awaits full hardware gates".to_owned(),
                },
                notes: "Does not inherit J-Link HSS or FlashBP claims.".to_owned(),
            },
            BackendCapabilityRow {
                backend: ProbeBackendId::XrDapWired,
                display_name: "XR-DAP-S3 (USB Wired)".to_owned(),
                preview_channel_enabled: true,
                identify: AxisStatus::SupportedUnverified {
                    gap: "no XR-DAP-S3 hardware verified on v2 preview yet".to_owned(),
                },
                connect: AxisStatus::SupportedUnverified {
                    gap: "experimental preview; connection unverified".to_owned(),
                },
                uid: AxisStatus::SupportedUnverified {
                    gap: "UID read parity unverified".to_owned(),
                },
                debug: AxisStatus::SupportedUnverified {
                    gap: "experimental preview debug awaits full hardware gates".to_owned(),
                },
                flash: AxisStatus::SupportedUnverified {
                    gap: "experimental preview flash awaits full hardware gates".to_owned(),
                },
                notes: "Tracked independently from wireless and TCP preview.".to_owned(),
            },
            BackendCapabilityRow {
                backend: ProbeBackendId::XrDapWireless1To1,
                display_name: "XR-DAP-S3 (1:1 Wireless)".to_owned(),
                preview_channel_enabled: true,
                identify: AxisStatus::SupportedUnverified {
                    gap: "wireless 1:1 hardware parity unverified on v2".to_owned(),
                },
                connect: AxisStatus::SupportedUnverified {
                    gap: "experimental preview; connection unverified".to_owned(),
                },
                uid: AxisStatus::SupportedUnverified {
                    gap: "UID parity unverified".to_owned(),
                },
                debug: AxisStatus::SupportedUnverified {
                    gap: "experimental preview debug awaits full hardware gates".to_owned(),
                },
                flash: AxisStatus::SupportedUnverified {
                    gap: "experimental preview flash awaits full hardware gates".to_owned(),
                },
                notes: "Requires separate RF link-loss recovery testing.".to_owned(),
            },
            BackendCapabilityRow {
                backend: ProbeBackendId::XrDapTcpPreview,
                display_name: "XR-DAP (TCP Preview)".to_owned(),
                preview_channel_enabled: true,
                identify: AxisStatus::PreviewOnly {
                    note: "TCP preview only; not promoted to formal supported backend".to_owned(),
                },
                connect: AxisStatus::PreviewOnly {
                    note: "direct TCP pin only; never upgraded silently".to_owned(),
                },
                uid: AxisStatus::PreviewOnly {
                    note: "UID verification required for reload; TCP hardware evidence pending".to_owned(),
                },
                debug: AxisStatus::PreviewOnly {
                    note: "experimental TCP preview; full hardware gates pending".to_owned(),
                },
                flash: AxisStatus::PreviewOnly {
                    note: "experimental TCP flash requires verified serial and UID; full hardware gates pending".to_owned(),
                },
                notes: "Listed separately per RELEASE.md so TCP preview is never conflated with formal support."
                    .to_owned(),
            },
        ],
        policy_note: "Capabilities are validated per backend across identify/connect/uid/debug/flash; \
                      J-Link evidence never transfers automatically to probe-rs or XR-DAP, and .FLM \
                      executables are never treated as passive Pack data."
            .to_owned(),
    }
}
