//! Minimal offline readable Bundle export, redaction preview, and tamper verification.
//!
//! A bundle packages immutable raw segments, resolved plan metadata, fault cards,
//! clock segments, signal descriptions/units, explicit missing-resource markers,
//! and a redaction report. Opening a bundle requires zero hardware, zero network,
//! and executes no code.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::evidence::{ClockSegment, FaultCard, MissingResource, RawRttChunk};
use crate::format::{hash_file, MANIFEST_FILE};
use crate::plan::ResolvedPlan;
use crate::reopen::OpenedRun;
use crate::types::{Batch, BoundaryEvent, RunError, RunResult, RunSummary};

pub const BUNDLE_MANIFEST_FILE: &str = "bundle_manifest.json";
pub const BUNDLE_FORMAT_VERSION: u32 = 1;

/// Controls which sensitive host/device strings are stripped before writing a bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactionPolicy {
    /// Collapse absolute host source paths (`/home/user/...` or `C:\...`) to their basename.
    pub strip_absolute_paths: bool,
    /// Mask literal sensitive tokens (e.g. probe serials, hostnames, UIDs).
    pub redact_tokens: Vec<String>,
}

impl Default for RedactionPolicy {
    fn default() -> Self {
        Self {
            strip_absolute_paths: true,
            redact_tokens: Vec::new(),
        }
    }
}

/// One concrete redaction transformation shown in the preview and persisted in the bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactionEntry {
    pub field: String,
    pub original_preview: String,
    pub redacted_value: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactionReport {
    pub entries: Vec<RedactionEntry>,
}

/// Integrity inventory entry for every file shipped inside a bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleFileEntry {
    pub relative_path: String,
    pub bytes: u64,
    pub blake3_hex: String,
}

/// Self-describing offline bundle manifest (`bundle_manifest.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleManifest {
    pub bundle_format_version: u32,
    pub producer_version: String,
    /// Explicit guarantee: opening a bundle never executes bundled scripts or code.
    pub executes_code: bool,
    pub summary: RunSummary,
    pub resolved_plan: Option<ResolvedPlan>,
    pub fault_cards: Vec<FaultCard>,
    pub clock_segments: Vec<ClockSegment>,
    pub missing_resources: Vec<MissingResource>,
    pub redaction: RedactionReport,
    pub files: Vec<BundleFileEntry>,
}

/// Input parameters for exporting one minimal offline bundle from a run directory.
#[derive(Clone, Debug)]
pub struct BundleRequest {
    pub source_run_dir: PathBuf,
    pub output_dir: PathBuf,
    pub resolved_plan: Option<ResolvedPlan>,
    pub elf_available: bool,
    pub redaction: RedactionPolicy,
}

/// Export helper producing read-only offline bundles without mutating source runs.
pub struct BundleBuilder;

impl BundleBuilder {
    /// Preview all redactions that `export` will perform without writing any file.
    pub fn preview_redaction(req: &BundleRequest) -> RunResult<RedactionReport> {
        let opened = OpenedRun::open(&req.source_run_dir)?;
        let mut summary = opened.summary().clone();
        let mut cards = opened.fault_cards().to_vec();
        let mut report = RedactionReport::default();
        redact_fault_cards(&mut cards, &req.redaction, &mut report);
        redact_summary_paths(&mut summary, &req.redaction, &mut report);
        Ok(report)
    }

    /// Export a self-contained read-only offline bundle into `req.output_dir`.
    pub fn export(req: &BundleRequest) -> RunResult<BundleManifest> {
        let opened = OpenedRun::open(&req.source_run_dir)?;
        let run_dir_out = req.output_dir.join("run");
        fs::create_dir_all(&run_dir_out)?;

        let mut summary = opened.summary().clone();
        let mut fault_cards = opened.fault_cards().to_vec();
        let mut redaction = RedactionReport::default();
        redact_fault_cards(&mut fault_cards, &req.redaction, &mut redaction);
        redact_summary_paths(&mut summary, &req.redaction, &mut redaction);

        let mut missing_resources = summary.missing_resources.clone();
        if !req.elf_available && !missing_resources.contains(&MissingResource::MissingElf) {
            missing_resources.push(MissingResource::MissingElf);
            for card in &mut fault_cards {
                if !card
                    .missing_resources
                    .contains(&MissingResource::MissingElf)
                {
                    card.missing_resources.push(MissingResource::MissingElf);
                }
            }
        }
        summary.fault_cards = fault_cards.clone();
        summary.missing_resources = missing_resources.clone();

        let mut files = Vec::new();
        // Copy raw segments byte-for-byte without touching source files.
        for seg in &opened.summary().segments {
            let src = req.source_run_dir.join(&seg.file);
            if !src.is_file() {
                continue;
            }
            let dst = run_dir_out.join(&seg.file);
            fs::copy(&src, &dst)?;
            let bytes = fs::metadata(&dst)?.len();
            let blake3_hex = hash_file(&dst)?;
            files.push(BundleFileEntry {
                relative_path: format!("run/{}", seg.file),
                bytes,
                blake3_hex,
            });
        }
        // Write a redacted run manifest (never leak raw host `sealedDir` or
        // unredacted fault-card paths inside `run/run_manifest.json`).
        let src_manifest = req.source_run_dir.join(MANIFEST_FILE);
        if src_manifest.is_file() {
            let dst_manifest = run_dir_out.join(MANIFEST_FILE);
            let raw_text = fs::read_to_string(&src_manifest)?;
            let mut run_manifest: crate::format::RunManifest = serde_json::from_str(&raw_text)
                .map_err(|e| RunError::InvalidBundle(e.to_string()))?;
            run_manifest.pinned_windows = summary.pinned_windows.clone();
            run_manifest.fault_cards = fault_cards.clone();
            run_manifest.missing_resources = missing_resources.clone();
            let mut mf = File::create(&dst_manifest)?;
            let mf_bytes = serde_json::to_vec_pretty(&run_manifest)
                .map_err(|e| RunError::InvalidBundle(e.to_string()))?;
            mf.write_all(&mf_bytes)?;
            mf.write_all(b"\n")?;
            mf.sync_data()?;
            let bytes = fs::metadata(&dst_manifest)?.len();
            let blake3_hex = hash_file(&dst_manifest)?;
            files.push(BundleFileEntry {
                relative_path: format!("run/{MANIFEST_FILE}"),
                bytes,
                blake3_hex,
            });
        }

        // Scrub raw pre-redaction secrets/paths before persisting `bundle_manifest.json`.
        for entry in &mut redaction.entries {
            let digest = blake3::hash(entry.original_preview.as_bytes()).to_hex();
            entry.original_preview = format!("<redacted:blake3:{}>", &digest[..12]);
        }

        let resolved_plan = req
            .resolved_plan
            .clone()
            .or_else(|| opened.resolved_plan().cloned());
        let manifest = BundleManifest {
            bundle_format_version: BUNDLE_FORMAT_VERSION,
            producer_version: env!("CARGO_PKG_VERSION").to_owned(),
            executes_code: false,
            summary,
            resolved_plan,
            fault_cards,
            clock_segments: opened.clock_segments().to_vec(),
            missing_resources,
            redaction,
            files,
        };

        let manifest_path = req.output_dir.join(BUNDLE_MANIFEST_FILE);
        let tmp_path = req.output_dir.join("bundle_manifest.json.tmp");
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| RunError::InvalidBundle(e.to_string()))?;
        let mut file = File::create(&tmp_path)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_data()?;
        fs::rename(tmp_path, manifest_path)?;
        Ok(manifest)
    }
}

/// Verified, boardless, read-only offline bundle handle.
#[derive(Clone, Debug)]
pub struct OpenedBundle {
    manifest: BundleManifest,
    run: Arc<OpenedRun>,
}

impl OpenedBundle {
    /// Open and integrity-check a minimal offline bundle without hardware or code execution.
    pub fn open(dir: &Path) -> RunResult<Self> {
        let text = fs::read_to_string(dir.join(BUNDLE_MANIFEST_FILE))?;
        let manifest: BundleManifest =
            serde_json::from_str(&text).map_err(|e| RunError::InvalidBundle(e.to_string()))?;
        if manifest.bundle_format_version != BUNDLE_FORMAT_VERSION {
            return Err(RunError::UnknownVersion(manifest.bundle_format_version));
        }
        if manifest.executes_code {
            return Err(RunError::InvalidBundle(
                "bundles must never require code execution".to_owned(),
            ));
        }
        for entry in &manifest.files {
            if entry.relative_path.contains("..") || Path::new(&entry.relative_path).is_absolute() {
                return Err(RunError::InvalidBundle(format!(
                    "unsafe bundle path {:?}",
                    entry.relative_path
                )));
            }
            let path = dir.join(&entry.relative_path);
            if !path.is_file() {
                return Err(RunError::InvalidBundle(format!(
                    "missing bundled file {}",
                    entry.relative_path
                )));
            }
            let actual = hash_file(&path)?;
            if actual != entry.blake3_hex {
                return Err(RunError::InvalidBundle(format!(
                    "digest mismatch on {}: expected {}, actual {}",
                    entry.relative_path, entry.blake3_hex, actual
                )));
            }
        }
        let run = OpenedRun::open(&dir.join("run"))?;
        Ok(Self { manifest, run })
    }

    pub fn manifest(&self) -> &BundleManifest {
        &self.manifest
    }

    pub fn run(&self) -> &Arc<OpenedRun> {
        &self.run
    }

    pub fn batches(&self) -> Vec<Batch> {
        self.run.batches()
    }

    pub fn boundaries(&self) -> Vec<BoundaryEvent> {
        self.run.boundaries()
    }

    pub fn rtt_chunks(&self) -> Vec<RawRttChunk> {
        self.run.rtt_chunks()
    }
}

fn redact_fault_cards(
    cards: &mut [FaultCard],
    policy: &RedactionPolicy,
    report: &mut RedactionReport,
) {
    for card in cards {
        for (idx, frame) in card.frames.iter_mut().enumerate() {
            if let Some(file) = frame.file.as_mut() {
                let original = file.clone();
                if let Some((redacted, reason)) = redact_path_or_tokens(file, policy) {
                    *file = redacted.clone();
                    report.entries.push(RedactionEntry {
                        field: format!("faultCards[{}].frames[{idx}].file", card.card_id),
                        original_preview: original,
                        redacted_value: redacted,
                        reason,
                    });
                }
            }
        }
        if let Some((redacted, reason)) = redact_tokens_only(&card.summary, policy) {
            let original = card.summary.clone();
            card.summary = redacted.clone();
            report.entries.push(RedactionEntry {
                field: format!("faultCards[{}].summary", card.card_id),
                original_preview: original,
                redacted_value: redacted,
                reason,
            });
        }
    }
}

fn redact_summary_paths(
    summary: &mut RunSummary,
    policy: &RedactionPolicy,
    report: &mut RedactionReport,
) {
    for pin in &mut summary.pinned_windows {
        if let Some(dir) = pin.sealed_dir.as_ref() {
            let raw = dir.to_string_lossy().into_owned();
            if let Some((redacted, reason)) = redact_path_or_tokens(&raw, policy) {
                pin.sealed_dir = Some(PathBuf::from(&redacted));
                report.entries.push(RedactionEntry {
                    field: format!("pinnedWindows[{}].sealedDir", pin.pin_id.0),
                    original_preview: raw,
                    redacted_value: redacted,
                    reason,
                });
            }
        }
    }
}

fn redact_path_or_tokens(input: &str, policy: &RedactionPolicy) -> Option<(String, String)> {
    let mut current = input.to_owned();
    let mut reasons = Vec::new();
    if policy.strip_absolute_paths && is_absolute_host_path(&current) {
        let base = current
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("redacted");
        current = format!("<redacted-path>/{base}");
        reasons.push("absolute host path stripped");
    }
    if let Some((masked, _)) = redact_tokens_only(&current, policy) {
        current = masked;
        reasons.push("sensitive token masked");
    }
    if current != input {
        Some((current, reasons.join("; ")))
    } else {
        None
    }
}

fn redact_tokens_only(input: &str, policy: &RedactionPolicy) -> Option<(String, String)> {
    let mut current = input.to_owned();
    for token in &policy.redact_tokens {
        if !token.is_empty() && current.contains(token) {
            current = current.replace(token, "<redacted>");
        }
    }
    (current != input).then(|| (current, "sensitive token masked".to_owned()))
}

fn is_absolute_host_path(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && matches!(path.as_bytes()[2], b'\\' | b'/'))
}
