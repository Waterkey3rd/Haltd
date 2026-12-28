//! Strictly read-only legacy 0.10.1 `.haltd/` workspace and recording migration inspector.
//!
//! Never creates, modifies, upgrades, or writes index files inside `.haltd/`.
//! Computes exact `blake3` digests over every legacy file so callers and tests
//! can prove byte-for-byte immutability before and after preview use and rollback.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use engine::project::{resolve_workspace_path, ProjectConfig};
use haltd_run::{hash_file_blake3, MissingResource};
use serde::Serialize;
use tsdb::read_manifest as read_legacy_rolling_manifest;

const LEGACY_HLREC_V2_MAGIC: &[u8; 8] = b"HLREC\x002\n";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyFileDigest {
    pub relative_path: String,
    pub bytes: u64,
    pub blake3_hex: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRecordingInfo {
    pub relative_path: String,
    pub format: String,
    pub bytes: u64,
    pub segments: usize,
    pub samples: Option<u64>,
    pub has_index: bool,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyMigrationReport {
    pub workspace: String,
    pub legacy_dir_present: bool,
    pub preview_write_dir: String,
    pub stable_files_untouched: bool,
    pub switch_policy: String,
    pub device: Option<String>,
    pub elf_configured: Option<String>,
    pub elf_exists: bool,
    pub probe_kind: Option<String>,
    pub legacy_files: Vec<LegacyFileDigest>,
    pub legacy_recordings: Vec<LegacyRecordingInfo>,
    pub recoverable_fields: Vec<String>,
    pub cannot_fabricate: Vec<String>,
    pub missing_resources: Vec<MissingResource>,
}

/// Inspect a legacy 0.10.1 workspace (`.haltd/`) strictly read-only.
///
/// Works completely boardless and without an ELF binary on disk; missing ELF
/// or missing legacy `.hlidx` files are surfaced explicitly without mutating disk.
pub fn inspect_legacy_workspace(
    workspace: &Path,
    preview_write_dir: &str,
) -> std::io::Result<LegacyMigrationReport> {
    let legacy_dir = workspace.join(".haltd");
    let legacy_dir_present = legacy_dir.is_dir();
    let mut legacy_files = Vec::new();
    let mut legacy_recordings = Vec::new();
    let mut missing_resources = Vec::new();
    let mut recoverable_fields = Vec::new();

    if legacy_dir_present {
        collect_file_digests(&legacy_dir, &legacy_dir, &mut legacy_files)?;
        legacy_files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    }

    let project_yaml = legacy_dir.join("project.yaml");
    let mut device = None;
    let mut elf_configured = None;
    let mut elf_exists = false;
    let mut probe_kind = None;

    if project_yaml.is_file() {
        recoverable_fields.push("project.yaml target/sampling/recording config".to_owned());
        if let Ok(cfg) = ProjectConfig::load_with_local(&project_yaml) {
            device = cfg.target.device.clone();
            if let Some(raw_elf) = cfg.target.elf.as_deref() {
                let resolved = resolve_workspace_path(workspace, raw_elf);
                elf_configured = Some(raw_elf.to_owned());
                elf_exists = resolved.is_file();
                if !elf_exists {
                    missing_resources.push(MissingResource::MissingElf);
                }
            } else {
                missing_resources.push(MissingResource::MissingElf);
            }
            probe_kind = cfg
                .probe
                .kind
                .map(|k| k.to_string())
                .or_else(|| Some("auto".to_owned()));
        }
    } else {
        missing_resources.push(MissingResource::MissingElf);
    }

    let recordings_dir = legacy_dir.join("recordings");
    if recordings_dir.is_dir() {
        inspect_recordings_readonly(&recordings_dir, &legacy_dir, &mut legacy_recordings)?;
        if !legacy_recordings.is_empty() {
            recoverable_fields
                .push("legacy HLREC v2 scalar samples and series metadata".to_owned());
        }
        if legacy_recordings.iter().any(|r| !r.has_index) {
            missing_resources.push(MissingResource::MissingIndex);
        }
    }

    let cannot_fabricate = vec![
        "target_synced_timestamps (legacy HLREC v2 lacks per-epoch error budgets)".to_owned(),
        "firmware_blake3_digest (not embedded in legacy 0.10.1 recordings)".to_owned(),
        "resolved_plan_digest (CapturePlan admission did not exist in 0.10.1)".to_owned(),
        "raw_rtt_byte_offsets (legacy 0.10.1 persisted decoded RTT series only)".to_owned(),
    ];

    Ok(LegacyMigrationReport {
        workspace: workspace.to_string_lossy().into_owned(),
        legacy_dir_present,
        preview_write_dir: preview_write_dir.to_owned(),
        stable_files_untouched: true,
        switch_policy: "select_channel_before_new_session_only; never hot-swap mid-transaction"
            .to_owned(),
        device,
        elf_configured,
        elf_exists,
        probe_kind,
        legacy_files,
        legacy_recordings,
        recoverable_fields,
        cannot_fabricate,
        missing_resources,
    })
}

fn collect_file_digests(
    base: &Path,
    dir: &Path,
    out: &mut Vec<LegacyFileDigest>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_file_digests(base, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::metadata(&path)?.len();
            let blake3_hex = hash_file_blake3(&path)?;
            out.push(LegacyFileDigest {
                relative_path: rel,
                bytes,
                blake3_hex,
            });
        }
    }
    Ok(())
}

fn inspect_recordings_readonly(
    rec_dir: &Path,
    legacy_root: &Path,
    out: &mut Vec<LegacyRecordingInfo>,
) -> std::io::Result<()> {
    // Check rolling subdirectory read-only via manifest.json (never writing .hlidx).
    let rolling = rec_dir.join("rolling");
    if rolling.is_dir() {
        let rel = rolling
            .strip_prefix(legacy_root)
            .unwrap_or(&rolling)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(mf) = read_legacy_rolling_manifest(&rolling) {
            let samples: u64 = mf.segments.iter().map(|s| s.samples).sum();
            let bytes: u64 = mf.segments.iter().map(|s| s.bytes).sum();
            out.push(LegacyRecordingInfo {
                relative_path: rel,
                format: format!("HLREC v{}", mf.version),
                bytes,
                segments: mf.segments.len(),
                samples: Some(samples),
                has_index: true,
                status: mf.status,
            });
        } else {
            let segs = count_hlrec_files(&rolling)?;
            if segs > 0 {
                out.push(LegacyRecordingInfo {
                    relative_path: rel,
                    format: "HLREC v2 (unindexed)".to_owned(),
                    bytes: dir_hlrec_bytes(&rolling)?,
                    segments: segs,
                    samples: None,
                    has_index: false,
                    status: "missing_manifest".to_owned(),
                });
            }
        }
    }

    // Check saved standalone .hlrec files and subdirectories read-only.
    let mut scan_dirs: Vec<PathBuf> = vec![rec_dir.to_path_buf()];
    let saved = rec_dir.join("saved");
    if saved.is_dir() {
        scan_dirs.push(saved);
    }
    for dir in scan_dirs {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("hlrec") {
                let rel = path
                    .strip_prefix(legacy_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = fs::metadata(&path)?.len();
                let is_v2 = is_hlrec_v2_magic(&path)?;
                let has_index = path.with_extension("hlidx").is_file();
                out.push(LegacyRecordingInfo {
                    relative_path: rel,
                    format: if is_v2 {
                        "HLREC v2".to_owned()
                    } else {
                        "unknown".to_owned()
                    },
                    bytes,
                    segments: 1,
                    samples: None,
                    has_index,
                    status: if has_index {
                        "indexed".to_owned()
                    } else {
                        "missing_index_readonly".to_owned()
                    },
                });
            }
        }
    }
    out.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(())
}

fn count_hlrec_files(dir: &Path) -> std::io::Result<usize> {
    Ok(fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("hlrec"))
        .count())
}

fn dir_hlrec_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(dir)?.flatten() {
        if entry.path().extension().and_then(|s| s.to_str()) == Some("hlrec") {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}

fn is_hlrec_v2_magic(path: &Path) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 8];
    if file.read_exact(&mut magic).is_err() {
        return Ok(false);
    }
    Ok(&magic == LEGACY_HLREC_V2_MAGIC)
}
