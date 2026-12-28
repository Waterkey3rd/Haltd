//! Strictly read-only cross-version compatibility inspection and readability classification
//! for `HLREC v3` runs, `Bundle v1` archives, and raw segments (M5/P1-03, `DOC-52` foundation).
//!
//! Guarantees zero in-place writes: snapshots per-file `blake3` before and after inspection
//! and classifies every artifact explicitly as `FullRecomputable`, `PartiallyReadable`, or `Unreadable`.

mod corpus;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bundle::{OpenedBundle, BUNDLE_MANIFEST_FILE};
use crate::evidence::MissingResource;
use crate::format::{
    hash_file, probe_segment_header, read_segment, HLREC_V3_VERSION, MANIFEST_FILE,
    SUPPORTED_REQUIRED_FEATURES,
};
use crate::reopen::OpenedRun;
use crate::types::{RunCompleteness, RunError};

pub use corpus::{
    generate_compat_corpus, render_compat_matrix_markdown, verify_compat_corpus, CompatCorpusCase,
    CompatCorpusManifest, CompatMatrixReport, CompatMatrixRow, COMPAT_CORPUS_SCHEMA_VERSION,
};

/// Detected offline artifact kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactKind {
    Run,
    Bundle,
    Segment,
}

/// Three-tier cross-version readability verdict (`DOC-52` A2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "class",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ReadabilityClass {
    /// Complete sealed evidence with intact digests, zero drops, and full metadata for recompute.
    FullRecomputable,
    /// Readable evidence with explicit defects (missing index/ELF, unsealed, truncated tail, etc.).
    PartiallyReadable {
        reasons: Vec<String>,
        missing_resources: Vec<MissingResource>,
        dropped_tail_bytes: u64,
    },
    /// Rejected cleanly without mutating disk (unknown version/required feature, tamper, corrupt).
    Unreadable { error_kind: String, detail: String },
}

impl ReadabilityClass {
    pub fn label(&self) -> &'static str {
        match self {
            Self::FullRecomputable => "fullRecomputable",
            Self::PartiallyReadable { .. } => "partiallyReadable",
            Self::Unreadable { .. } => "unreadable",
        }
    }
}

/// Complete read-only compatibility report for one offline Run, Bundle, or segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatInspectionReport {
    pub product_version: String,
    pub reader_format_version: u32,
    pub supported_required_features: u32,
    pub artifact_kind: ArtifactKind,
    pub detected_format_version: Option<u32>,
    pub detected_required_features: Option<u32>,
    pub detected_optional_features: Option<u32>,
    pub skipped_optional_tags: Vec<u8>,
    pub readability: ReadabilityClass,
    pub completeness: Option<RunCompleteness>,
    pub total_samples: u64,
    pub segment_count: usize,
    pub missing_resources: Vec<MissingResource>,
    pub input_files_blake3: BTreeMap<String, String>,
    /// Always verified by comparing before/after file trees; must be `true`.
    pub input_untouched: bool,
    /// Suggested CLI exit code: `0` for readable / partially readable, `1` for unreadable.
    pub exit_code_hint: i32,
}

/// Inspect an offline `HLREC v3` Run directory, `Bundle v1` directory, or raw `.hlrec3` segment
/// strictly read-only, verifying that zero bytes on disk were created, modified, or removed.
pub fn inspect_artifact_readonly(path: &Path) -> CompatInspectionReport {
    let before = snapshot_tree_blake3(path);
    let kind = detect_artifact_kind(path);
    let header_probe = probe_first_segment_header(path, kind);

    let mut report = match kind {
        ArtifactKind::Bundle => inspect_bundle(path, header_probe),
        ArtifactKind::Run => inspect_run_dir(path, header_probe),
        ArtifactKind::Segment => inspect_single_segment(path, header_probe),
    };

    let after = snapshot_tree_blake3(path);
    report.input_untouched = before == after;
    report.input_files_blake3 = after;
    report.exit_code_hint = match report.readability {
        ReadabilityClass::Unreadable { .. } => 1,
        _ => 0,
    };
    report
}

fn detect_artifact_kind(path: &Path) -> ArtifactKind {
    if path.is_file() {
        ArtifactKind::Segment
    } else if path.join(BUNDLE_MANIFEST_FILE).is_file() {
        ArtifactKind::Bundle
    } else {
        ArtifactKind::Run
    }
}

fn probe_first_segment_header(
    path: &Path,
    kind: ArtifactKind,
) -> Option<crate::format::SegmentHeaderInfo> {
    let seg_path = match kind {
        ArtifactKind::Segment => Some(path.to_path_buf()),
        ArtifactKind::Bundle => find_first_hlrec3(&path.join("run")),
        ArtifactKind::Run => find_first_hlrec3(path),
    }?;
    probe_segment_header(&seg_path).ok()
}

fn find_first_hlrec3(dir: &Path) -> Option<std::path::PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("hlrec3"))
        .collect();
    files.sort();
    files.into_iter().next()
}

fn inspect_bundle(
    path: &Path,
    header_probe: Option<crate::format::SegmentHeaderInfo>,
) -> CompatInspectionReport {
    match OpenedBundle::open(path) {
        Ok(bundle) => {
            let run = bundle.run();
            let mut missing = bundle.manifest().missing_resources.clone();
            for m in &run.summary().missing_resources {
                if !missing.contains(m) {
                    missing.push(m.clone());
                }
            }
            build_opened_report(ArtifactKind::Bundle, run, missing, header_probe)
        }
        Err(err) => build_error_report(ArtifactKind::Bundle, &err, header_probe),
    }
}

fn inspect_run_dir(
    path: &Path,
    header_probe: Option<crate::format::SegmentHeaderInfo>,
) -> CompatInspectionReport {
    match OpenedRun::open(path) {
        Ok(run) => {
            let missing = run.summary().missing_resources.clone();
            build_opened_report(ArtifactKind::Run, &run, missing, header_probe)
        }
        Err(err) => build_error_report(ArtifactKind::Run, &err, header_probe),
    }
}

fn inspect_single_segment(
    path: &Path,
    header_probe: Option<crate::format::SegmentHeaderInfo>,
) -> CompatInspectionReport {
    match read_segment(path) {
        Ok(seg) => {
            let total_samples: u64 = seg
                .batches
                .iter()
                .map(|b| b.batch.samples.len() as u64)
                .sum();
            let mut reasons = Vec::new();
            let mut missing = Vec::new();
            if seg.seal.is_none() {
                reasons.push("missingSealMarker".to_owned());
            }
            if seg.dropped_tail_bytes > 0 {
                reasons.push(format!("truncatedTail({} bytes)", seg.dropped_tail_bytes));
                missing.push(MissingResource::TruncatedStorage {
                    detail: format!("dropped {} truncated tail bytes", seg.dropped_tail_bytes),
                });
            }
            let readability = if reasons.is_empty() {
                ReadabilityClass::FullRecomputable
            } else {
                ReadabilityClass::PartiallyReadable {
                    reasons,
                    missing_resources: missing.clone(),
                    dropped_tail_bytes: seg.dropped_tail_bytes,
                }
            };
            CompatInspectionReport {
                product_version: env!("CARGO_PKG_VERSION").to_owned(),
                reader_format_version: HLREC_V3_VERSION,
                supported_required_features: SUPPORTED_REQUIRED_FEATURES,
                artifact_kind: ArtifactKind::Segment,
                detected_format_version: header_probe.map(|h| h.version).or(Some(HLREC_V3_VERSION)),
                detected_required_features: header_probe.map(|h| h.required_features).or(Some(0)),
                detected_optional_features: Some(seg.optional_features),
                skipped_optional_tags: seg.skipped_optional_tags,
                readability,
                completeness: Some(if seg.seal.is_some() && seg.dropped_tail_bytes == 0 {
                    RunCompleteness::Sealed
                } else if seg.dropped_tail_bytes > 0 {
                    RunCompleteness::Recovered {
                        dropped_tail_bytes: seg.dropped_tail_bytes,
                    }
                } else {
                    RunCompleteness::Incomplete {
                        reasons: vec![crate::types::IncompleteReason::MissingSealMarker],
                    }
                }),
                total_samples,
                segment_count: 1,
                missing_resources: missing,
                input_files_blake3: BTreeMap::new(),
                input_untouched: false,
                exit_code_hint: 0,
            }
        }
        Err(err) => build_error_report(ArtifactKind::Segment, &err, header_probe),
    }
}

fn build_opened_report(
    kind: ArtifactKind,
    run: &OpenedRun,
    missing_resources: Vec<MissingResource>,
    header_probe: Option<crate::format::SegmentHeaderInfo>,
) -> CompatInspectionReport {
    let summary = run.summary();
    let mut partial_reasons = Vec::new();
    let mut dropped_tail_bytes = 0u64;

    match &summary.completeness {
        RunCompleteness::Sealed => {}
        RunCompleteness::Active => partial_reasons.push("runActiveUnsealed".to_owned()),
        RunCompleteness::Recovered {
            dropped_tail_bytes: d,
        } => {
            dropped_tail_bytes = *d;
            partial_reasons.push(format!("recoveredTruncatedTail({d} bytes)"));
        }
        RunCompleteness::Incomplete { reasons } => {
            for r in reasons {
                if let crate::types::IncompleteReason::TruncatedTail {
                    dropped_tail_bytes: d,
                } = r
                {
                    dropped_tail_bytes = dropped_tail_bytes.saturating_add(*d);
                }
                partial_reasons.push(format!("{r:?}"));
            }
        }
    }
    if !missing_resources.is_empty() {
        for m in &missing_resources {
            partial_reasons.push(format!("{m:?}"));
        }
    }
    for src in &summary.sources {
        if src.recorder_dropped > 0 || !src.capture_gaps.is_zero() {
            partial_reasons.push(format!("source {} has capture/recorder gaps", src.name));
        }
    }

    let readability = if partial_reasons.is_empty() {
        ReadabilityClass::FullRecomputable
    } else {
        ReadabilityClass::PartiallyReadable {
            reasons: partial_reasons,
            missing_resources: missing_resources.clone(),
            dropped_tail_bytes,
        }
    };

    CompatInspectionReport {
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
        reader_format_version: HLREC_V3_VERSION,
        supported_required_features: SUPPORTED_REQUIRED_FEATURES,
        artifact_kind: kind,
        detected_format_version: header_probe
            .map(|h| h.version)
            .or(Some(summary.format_version)),
        detected_required_features: header_probe.map(|h| h.required_features).or(Some(0)),
        detected_optional_features: Some(run.optional_features_seen()),
        skipped_optional_tags: run.skipped_optional_tags().to_vec(),
        readability,
        completeness: Some(summary.completeness.clone()),
        total_samples: summary.total_samples,
        segment_count: summary.segments.len(),
        missing_resources,
        input_files_blake3: BTreeMap::new(),
        input_untouched: false,
        exit_code_hint: 0,
    }
}

fn build_error_report(
    kind: ArtifactKind,
    err: &RunError,
    header_probe: Option<crate::format::SegmentHeaderInfo>,
) -> CompatInspectionReport {
    let (error_kind, detected_ver, detected_req) = match err {
        RunError::InvalidMagic => ("InvalidMagic", None, None),
        RunError::UnknownVersion(v) => ("UnknownVersion", Some(*v), None),
        RunError::UnsupportedRequiredFeatures(bits) => {
            ("UnsupportedRequiredFeatures", None, Some(*bits))
        }
        RunError::DigestMismatch { .. } => ("DigestMismatch", None, None),
        RunError::CorruptFrame(_) => ("CorruptFrame", None, None),
        RunError::CorruptManifest(_) => ("CorruptManifest", None, None),
        RunError::InvalidBundle(_) => ("InvalidBundle", None, None),
        RunError::Io(_) => ("Io", None, None),
        _ => ("RunError", None, None),
    };
    CompatInspectionReport {
        product_version: env!("CARGO_PKG_VERSION").to_owned(),
        reader_format_version: HLREC_V3_VERSION,
        supported_required_features: SUPPORTED_REQUIRED_FEATURES,
        artifact_kind: kind,
        detected_format_version: detected_ver.or_else(|| header_probe.map(|h| h.version)),
        detected_required_features: detected_req
            .or_else(|| header_probe.map(|h| h.required_features)),
        detected_optional_features: header_probe.map(|h| h.optional_features),
        skipped_optional_tags: Vec::new(),
        readability: ReadabilityClass::Unreadable {
            error_kind: error_kind.to_owned(),
            detail: err.to_string(),
        },
        completeness: None,
        total_samples: 0,
        segment_count: 0,
        missing_resources: Vec::new(),
        input_files_blake3: BTreeMap::new(),
        input_untouched: false,
        exit_code_hint: 1,
    }
}

pub(crate) fn snapshot_tree_blake3(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else if p.is_file() {
                    if let (Ok(rel), Ok(digest)) = (p.strip_prefix(base), hash_file(&p)) {
                        out.insert(rel.to_string_lossy().replace('\\', "/"), digest);
                    }
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    if root.is_file() {
        if let (Some(name), Ok(digest)) = (root.file_name(), hash_file(root)) {
            out.insert(name.to_string_lossy().into_owned(), digest);
        }
    } else if root.is_dir() {
        walk(root, root, &mut out);
    }
    out
}

pub(crate) fn manifest_file_name() -> &'static str {
    MANIFEST_FILE
}
