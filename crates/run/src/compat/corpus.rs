//! Public synthetic cross-version & fault corpus generator and matrix verifier (M5/P1-03).
//!
//! Produces 9 self-contained offline test cases (zero personal paths, zero device serials)
//! and verifies every case read-only against expected readability classes and `blake3` invariance.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use haltd_contracts::{ManualClock, RunId};
use serde::{Deserialize, Serialize};

use crate::bundle::{BundleBuilder, BundleRequest, RedactionPolicy};
use crate::compat::{inspect_artifact_readonly, manifest_file_name, CompatInspectionReport};
use crate::engine::{RunConfig, RunEngine};
use crate::evidence::{ClockDomain, ClockReanchorReason, ClockSegment};
use crate::format::{HLREC_MAGIC_V3, HLREC_V3_VERSION, RECORD_FLAG_REQUIRED};
use crate::types::{
    Batch, RunError, RunMetadata, RunResult, SamplePoint, SampleValue, SourceDesc, SourceId,
    TimeQuality,
};

pub const COMPAT_CORPUS_SCHEMA_VERSION: u32 = 1;
const CORPUS_MANIFEST_FILE: &str = "compat_corpus_manifest.json";

/// Declarative entry describing one synthetic compatibility test case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatCorpusCase {
    pub name: String,
    pub relative_path: String,
    pub writer_product_version: String,
    pub writer_format_version: u32,
    pub required_features: u32,
    pub optional_features: u32,
    pub expected_readability: String,
    pub description: String,
}

/// Top-level manifest written alongside generated compatibility cases.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatCorpusManifest {
    pub schema_version: u32,
    pub generator_product_version: String,
    pub cases: Vec<CompatCorpusCase>,
}

/// Verification result for one case in the cross-version matrix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatMatrixRow {
    pub case: CompatCorpusCase,
    pub actual_readability: String,
    pub exit_code: i32,
    pub input_untouched: bool,
    pub passed: bool,
    pub skipped_optional_tags: Vec<u8>,
    pub detail: String,
}

/// Complete offline cross-version compatibility matrix report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatMatrixReport {
    pub reader_product_version: String,
    pub reader_format_version: u32,
    pub all_passed: bool,
    pub rows: Vec<CompatMatrixRow>,
    pub uncovered_note: String,
}

/// Generate the canonical 9-case offline cross-version compatibility corpus under `out_dir`.
pub fn generate_compat_corpus(out_dir: &Path) -> RunResult<CompatCorpusManifest> {
    fs::create_dir_all(out_dir)?;
    let prod = env!("CARGO_PKG_VERSION").to_owned();
    let mut cases = Vec::new();

    // 1. Clean sealed HLREC v3 run -> fullRecomputable.
    let c1 = out_dir.join("01_v3_sealed_clean");
    write_sealed_v3_run(&c1, 101)?;
    cases.push(CompatCorpusCase {
        name: "v3_sealed_clean".to_owned(),
        relative_path: "01_v3_sealed_clean".to_owned(),
        writer_product_version: prod.clone(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0,
        expected_readability: "fullRecomputable".to_owned(),
        description: "Sealed HLREC v3 run with intact blake3 digests and clock segment".to_owned(),
    });

    // 2. HLREC v3 segment with optional unknown Tag 6 (flags=0) + optional_features=0x1 -> fullRecomputable.
    let c2 = out_dir.join("02_v3_optional_tag6.hlrec3");
    write_segment_with_custom_frame(&c2, HLREC_V3_VERSION, 0, 0x0001, 6, 0, b"optional-ext")?;
    cases.push(CompatCorpusCase {
        name: "v3_optional_unknown_tag6".to_owned(),
        relative_path: "02_v3_optional_tag6.hlrec3".to_owned(),
        writer_product_version: "2.1.0-synthetic".to_owned(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0x0001,
        expected_readability: "fullRecomputable".to_owned(),
        description: "Optional unknown Tag 6 and optional_features bit skipped safely by length"
            .to_owned(),
    });

    // 3. Missing run_manifest.json index -> partiallyReadable (read-only recovery, 0 writes).
    let c3 = out_dir.join("03_v3_missing_index");
    write_sealed_v3_run(&c3, 103)?;
    fs::remove_file(c3.join(manifest_file_name()))?;
    cases.push(CompatCorpusCase {
        name: "v3_missing_index".to_owned(),
        relative_path: "03_v3_missing_index".to_owned(),
        writer_product_version: prod.clone(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0,
        expected_readability: "partiallyReadable".to_owned(),
        description: "Missing run_manifest.json reconstructed read-only without mutating disk"
            .to_owned(),
    });

    // 4. Unsealed segment with truncated partial trailing frame -> partiallyReadable.
    let c4 = out_dir.join("04_v3_truncated_tail");
    write_unsealed_truncated_run(&c4, 104)?;
    cases.push(CompatCorpusCase {
        name: "v3_truncated_tail_unsealed".to_owned(),
        relative_path: "04_v3_truncated_tail".to_owned(),
        writer_product_version: prod.clone(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0,
        expected_readability: "partiallyReadable".to_owned(),
        description: "Unsealed HLREC v3 run with truncated trailing bytes; intact prefix readable"
            .to_owned(),
    });

    // 5. Minimal offline Bundle v1 with missing ELF -> partiallyReadable (lists MissingElf).
    let c5 = out_dir.join("05_v3_bundle_missing_elf");
    BundleBuilder::export(&BundleRequest {
        source_run_dir: c1.clone(),
        output_dir: c5,
        resolved_plan: None,
        elf_available: false,
        redaction: RedactionPolicy::default(),
    })?;
    cases.push(CompatCorpusCase {
        name: "v3_bundle_missing_elf".to_owned(),
        relative_path: "05_v3_bundle_missing_elf".to_owned(),
        writer_product_version: prod.clone(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0,
        expected_readability: "partiallyReadable".to_owned(),
        description: "Bundle v1 on empty-cache host without ELF explicitly reports MissingElf"
            .to_owned(),
    });

    // 6. Unknown header required_features bit -> unreadable.
    let c6 = out_dir.join("06_v3_unknown_required_header.hlrec3");
    write_segment_with_custom_frame(&c6, HLREC_V3_VERSION, 0x0001, 0, 6, 0, b"")?;
    cases.push(CompatCorpusCase {
        name: "v3_unknown_required_header_feature".to_owned(),
        relative_path: "06_v3_unknown_required_header.hlrec3".to_owned(),
        writer_product_version: "2.2.0-synthetic".to_owned(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0x0001,
        optional_features: 0,
        expected_readability: "unreadable".to_owned(),
        description: "Unknown required_features bit in header fails fast cleanly".to_owned(),
    });

    // 7. Unknown frame tag carrying RECORD_FLAG_REQUIRED -> unreadable.
    let c7 = out_dir.join("07_v3_unknown_required_tag6.hlrec3");
    write_segment_with_custom_frame(
        &c7,
        HLREC_V3_VERSION,
        0,
        0,
        6,
        RECORD_FLAG_REQUIRED,
        b"required-ext",
    )?;
    cases.push(CompatCorpusCase {
        name: "v3_unknown_required_frame_tag6".to_owned(),
        relative_path: "07_v3_unknown_required_tag6.hlrec3".to_owned(),
        writer_product_version: "2.2.0-synthetic".to_owned(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0,
        expected_readability: "unreadable".to_owned(),
        description: "Unknown Tag 6 with RECORD_FLAG_REQUIRED fails fast cleanly".to_owned(),
    });

    // 8. Future HLREC v4 format version -> unreadable.
    let c8 = out_dir.join("08_v4_future_format.hlrec3");
    write_segment_with_custom_frame(&c8, 4, 0, 0, 6, 0, b"")?;
    cases.push(CompatCorpusCase {
        name: "v4_future_format_version".to_owned(),
        relative_path: "08_v4_future_format.hlrec3".to_owned(),
        writer_product_version: "3.0.0-synthetic".to_owned(),
        writer_format_version: 4,
        required_features: 0,
        optional_features: 0,
        expected_readability: "unreadable".to_owned(),
        description: "Future HLREC v4 container version rejected cleanly".to_owned(),
    });

    // 9. Sealed HLREC v3 run with tampered segment byte -> unreadable (DigestMismatch).
    let c9 = out_dir.join("09_v3_tampered_digest");
    write_sealed_v3_run(&c9, 109)?;
    let seg_path = c9.join("seg_000001.hlrec3");
    let mut raw = fs::read(&seg_path)?;
    if let Some(last) = raw.last_mut() {
        *last ^= 0xFF;
    }
    fs::write(&seg_path, raw)?;
    cases.push(CompatCorpusCase {
        name: "v3_tampered_segment_digest".to_owned(),
        relative_path: "09_v3_tampered_digest".to_owned(),
        writer_product_version: prod.clone(),
        writer_format_version: HLREC_V3_VERSION,
        required_features: 0,
        optional_features: 0,
        expected_readability: "unreadable".to_owned(),
        description: "Tampered raw segment detected by blake3 digest verification".to_owned(),
    });

    let manifest = CompatCorpusManifest {
        schema_version: COMPAT_CORPUS_SCHEMA_VERSION,
        generator_product_version: prod,
        cases,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| RunError::CorruptManifest(e.to_string()))?;
    fs::write(out_dir.join(CORPUS_MANIFEST_FILE), bytes)?;
    Ok(manifest)
}

/// Run read-only compatibility inspection across every case in a generated corpus directory.
pub fn verify_compat_corpus(corpus_dir: &Path) -> RunResult<CompatMatrixReport> {
    let raw = fs::read_to_string(corpus_dir.join(CORPUS_MANIFEST_FILE))?;
    let manifest: CompatCorpusManifest =
        serde_json::from_str(&raw).map_err(|e| RunError::CorruptManifest(e.to_string()))?;

    let mut rows = Vec::with_capacity(manifest.cases.len());
    let mut all_passed = true;
    for case in manifest.cases {
        let target = corpus_dir.join(&case.relative_path);
        let report = inspect_artifact_readonly(&target);
        let actual = report.readability.label().to_owned();
        let passed = actual == case.expected_readability && report.input_untouched;
        if !passed {
            all_passed = false;
        }
        rows.push(CompatMatrixRow {
            detail: summarize_report(&report),
            skipped_optional_tags: report.skipped_optional_tags,
            exit_code: report.exit_code_hint,
            input_untouched: report.input_untouched,
            actual_readability: actual,
            passed,
            case,
        });
    }

    Ok(CompatMatrixReport {
        reader_product_version: env!("CARGO_PKG_VERSION").to_owned(),
        reader_format_version: HLREC_V3_VERSION,
        all_passed,
        rows,
        uncovered_note: "Covers synthetic HLREC v3/v4 & Bundle v1 read-only matrix only; \
                         does not substitute for 2.0 release freeze sign-off or Windows host VSIX tests."
            .to_owned(),
    })
}

/// Render a Markdown compatibility matrix table suitable for `DOC-52` verification logs.
pub fn render_compat_matrix_markdown(report: &CompatMatrixReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Cross-Version Read-Only Compatibility Matrix (Reader {} / HLREC v{})\n\n",
        report.reader_product_version, report.reader_format_version
    ));
    out.push_str(
        "| Case | Writer Product | Format | ReqFeat | OptFeat | Expected | Actual | Exit | Untouched | Pass |\n",
    );
    out.push_str("|---|---|---:|---:|---:|---|---|---:|---|---|\n");
    for row in &report.rows {
        out.push_str(&format!(
            "| `{}` | `{}` | v{} | `{:#x}` | `{:#x}` | `{}` | `{}` | {} | {} | {} |\n",
            row.case.name,
            row.case.writer_product_version,
            row.case.writer_format_version,
            row.case.required_features,
            row.case.optional_features,
            row.case.expected_readability,
            row.actual_readability,
            row.exit_code,
            row.input_untouched,
            if row.passed { "PASS" } else { "FAIL" }
        ));
    }
    out.push_str(&format!("\nNote: {}\n", report.uncovered_note));
    out
}

fn summarize_report(report: &CompatInspectionReport) -> String {
    match &report.readability {
        crate::compat::ReadabilityClass::FullRecomputable => format!(
            "samples={}, segments={}, skippedOptTags={:?}",
            report.total_samples, report.segment_count, report.skipped_optional_tags
        ),
        crate::compat::ReadabilityClass::PartiallyReadable { reasons, .. } => {
            format!(
                "samples={}, reasons={}",
                report.total_samples,
                reasons.join("; ")
            )
        }
        crate::compat::ReadabilityClass::Unreadable { error_kind, detail } => {
            format!("{error_kind}: {detail}")
        }
    }
}

fn write_sealed_v3_run(dir: &Path, seed: u128) -> RunResult<()> {
    let clock = Arc::new(ManualClock::new(1_000_000));
    let mut cfg = RunConfig::new(dir);
    cfg.clock = clock;
    let run_id = RunId::new(seed)
        .ok_or_else(|| RunError::CorruptManifest("seed must be non-zero".into()))?;
    let mut meta = RunMetadata::new(run_id, None, 1_000_000);
    meta.firmware_digest = Some("synthetic-fw-blake3".to_owned());
    meta.time_quality = TimeQuality::TargetSynced {
        estimated_error_ns: 100_000,
    };
    let engine = RunEngine::create_with_metadata(cfg, meta)?;
    engine.register_source(SourceDesc {
        id: SourceId(1),
        name: "iq".to_owned(),
        unit: Some("A".to_owned()),
        schema_rev: 1,
        time_quality: TimeQuality::TargetSynced {
            estimated_error_ns: 100_000,
        },
    })?;
    engine.record_clock_segment(ClockSegment {
        clock_domain: ClockDomain::TargetCycleCounter {
            core_hz: 72_000_000,
        },
        epoch: 0,
        mapping_version: 1,
        anchor_host_ns: 1_000_000,
        anchor_raw_tick: 0,
        ns_per_tick: 1_000_000_000.0 / 72_000_000.0,
        estimated_error_ns: Some(100_000),
        time_quality: TimeQuality::TargetSynced {
            estimated_error_ns: 100_000,
        },
        reason: ClockReanchorReason::Initial,
    })?;
    engine.append_batch(Batch {
        source_id: SourceId(1),
        schema_rev: 1,
        samples: vec![
            SamplePoint {
                source_seq: 1,
                host_capture_ns: 1_000_000,
                raw_tick: Some(0),
                value: SampleValue::Value(1.5),
            },
            SamplePoint {
                source_seq: 2,
                host_capture_ns: 2_000_000,
                raw_tick: Some(72_000),
                value: SampleValue::Value(2.5),
            },
        ],
    })?;
    engine.seal()?;
    Ok(())
}

fn write_unsealed_truncated_run(dir: &Path, seed: u128) -> RunResult<()> {
    let clock = Arc::new(ManualClock::new(1_000_000));
    let mut cfg = RunConfig::new(dir);
    cfg.clock = clock;
    let run_id = RunId::new(seed)
        .ok_or_else(|| RunError::CorruptManifest("seed must be non-zero".into()))?;
    let meta = RunMetadata::new(run_id, None, 1_000_000);
    let engine = RunEngine::create_with_metadata(cfg, meta)?;
    engine.register_source(SourceDesc {
        id: SourceId(1),
        name: "iq".to_owned(),
        unit: Some("A".to_owned()),
        schema_rev: 1,
        time_quality: TimeQuality::HostCaptureOnly,
    })?;
    engine.append_batch(Batch {
        source_id: SourceId(1),
        schema_rev: 1,
        samples: vec![SamplePoint {
            source_seq: 1,
            host_capture_ns: 1_000_000,
            raw_tick: None,
            value: SampleValue::Value(3.25),
        }],
    })?;
    drop(engine);
    // Append an incomplete partial frame header+payload to simulate mid-write power loss.
    let mut f = OpenOptions::new()
        .append(true)
        .open(dir.join("seg_000001.hlrec3"))?;
    f.write_all(&[3, 1, 0x40, 0x00, 0x00, 0x00, 0xDE, 0xAD, 0xBE])?;
    f.sync_data()?;
    Ok(())
}

fn write_segment_with_custom_frame(
    path: &Path,
    version: u32,
    required_features: u32,
    optional_features: u32,
    extra_tag: u8,
    extra_flags: u8,
    extra_payload: &[u8],
) -> RunResult<()> {
    let mut buf = Vec::new();
    let mut header = [0u8; 20];
    header[0..8].copy_from_slice(HLREC_MAGIC_V3);
    header[8..12].copy_from_slice(&version.to_le_bytes());
    header[12..16].copy_from_slice(&required_features.to_le_bytes());
    header[16..20].copy_from_slice(&optional_features.to_le_bytes());
    buf.extend_from_slice(&header);

    let run_id =
        RunId::new(200).ok_or_else(|| RunError::CorruptManifest("seed must be non-zero".into()))?;
    let meta = RunMetadata::new(run_id, None, 1_000_000);
    append_raw_frame(
        &mut buf,
        1,
        RECORD_FLAG_REQUIRED,
        &serde_json::to_vec(&meta).unwrap_or_default(),
    );
    if !extra_payload.is_empty() || extra_flags != 0 {
        append_raw_frame(&mut buf, extra_tag, extra_flags, extra_payload);
    }
    let content_blake3 = blake3::hash(&buf).to_hex().to_string();
    let seal = serde_json::json!({
        "seq": 1,
        "samples": 0,
        "tMinNs": null,
        "tMaxNs": null,
        "minRevision": 0,
        "maxRevision": 0,
        "contentBlake3": content_blake3,
    });
    append_raw_frame(
        &mut buf,
        5,
        RECORD_FLAG_REQUIRED,
        &serde_json::to_vec(&seal).unwrap_or_default(),
    );
    fs::write(path, buf)?;
    Ok(())
}

fn append_raw_frame(buf: &mut Vec<u8>, tag: u8, flags: u8, payload: &[u8]) {
    buf.push(tag);
    buf.push(flags);
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
}
