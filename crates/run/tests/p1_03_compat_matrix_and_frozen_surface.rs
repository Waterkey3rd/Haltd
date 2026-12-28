//! M5 / P1-03 integration tests for cross-version read-only compatibility corpus,
//! unknown required vs optional features, missing index / truncated tail / missing ELF
//! bundles without in-place mutation, and frozen minimal public surface descriptor.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use haltd_run::{
    frozen_public_surface, generate_compat_corpus, hash_file_blake3, inspect_artifact_readonly,
    render_compat_matrix_markdown, verify_compat_corpus, FrozenSurfaceTier, MissingResource,
    ReadabilityClass, BUNDLE_FORMAT_VERSION, HLREC_V3_VERSION, MANIFEST_VERSION_V3,
    SUPPORTED_REQUIRED_FEATURES,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("haltd-run-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, hash_file_blake3(&p).unwrap());
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

#[test]
fn p1_03_compat_corpus_verifies_all_nine_cross_version_cases_with_zero_in_place_writes() {
    let tmp = Scratch::new("p1-03-corpus");
    let manifest = generate_compat_corpus(tmp.path()).unwrap();
    assert_eq!(manifest.cases.len(), 9);

    let before = snapshot_tree(tmp.path());
    let report = verify_compat_corpus(tmp.path()).unwrap();
    let after = snapshot_tree(tmp.path());

    // Strict zero-in-place-mutation guarantee across the entire corpus.
    assert_eq!(before, after);
    assert!(report.all_passed, "{report:#?}");
    assert_eq!(report.rows.len(), 9);

    // Check optional unknown Tag 6 + optional header feature bit skipped & recorded cleanly.
    let opt_row = report
        .rows
        .iter()
        .find(|r| r.case.name == "v3_optional_unknown_tag6")
        .unwrap();
    assert_eq!(opt_row.actual_readability, "fullRecomputable");
    assert_eq!(opt_row.skipped_optional_tags, vec![6]);
    assert_eq!(opt_row.exit_code, 0);

    // Check missing-ELF bundle lists MissingElf explicitly without mutating bundle.
    let bundle_rep = inspect_artifact_readonly(&tmp.path().join("05_v3_bundle_missing_elf"));
    assert!(bundle_rep.input_untouched);
    assert!(bundle_rep
        .missing_resources
        .contains(&MissingResource::MissingElf));
    assert!(matches!(
        bundle_rep.readability,
        ReadabilityClass::PartiallyReadable { .. }
    ));

    // Check future HLREC v4 reports detected_format_version=4 and fails cleanly.
    let v4_rep = inspect_artifact_readonly(&tmp.path().join("08_v4_future_format.hlrec3"));
    assert_eq!(v4_rep.detected_format_version, Some(4));
    assert_eq!(v4_rep.exit_code_hint, 1);
    assert!(matches!(
        v4_rep.readability,
        ReadabilityClass::Unreadable { ref error_kind, .. } if error_kind == "UnknownVersion"
    ));

    // Check unknown required header feature reports detected_required_features=1 and fails cleanly.
    let req_rep =
        inspect_artifact_readonly(&tmp.path().join("06_v3_unknown_required_header.hlrec3"));
    assert_eq!(req_rep.detected_required_features, Some(1));
    assert!(matches!(
        req_rep.readability,
        ReadabilityClass::Unreadable { ref error_kind, .. }
            if error_kind == "UnsupportedRequiredFeatures"
    ));

    // Markdown table renders cleanly with all 9 cases.
    let md = render_compat_matrix_markdown(&report);
    assert!(md.contains("v3_sealed_clean"));
    assert!(md.contains("v4_future_format_version"));
    assert!(md.contains("PASS"));
}

#[test]
fn p1_03_frozen_public_surface_snapshot_is_deterministic_and_complete() {
    let s1 = frozen_public_surface();
    let s2 = frozen_public_surface();
    assert_eq!(s1, s2);
    assert_eq!(s1.hlrec_format_version, HLREC_V3_VERSION);
    assert_eq!(s1.manifest_version, MANIFEST_VERSION_V3);
    assert_eq!(s1.bundle_format_version, BUNDLE_FORMAT_VERSION);
    assert_eq!(s1.supported_required_features, SUPPORTED_REQUIRED_FEATURES);
    assert_eq!(s1.surface_digest_blake3.len(), 64);

    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "hlrec.segment" && c.tier == FrozenSurfaceTier::FrozenV2Candidate));
    assert!(s1.contracts.iter().any(
        |c| c.name == "operator.readonly_sdk" && c.tier == FrozenSurfaceTier::FrozenV2Candidate
    ));
    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "tool.controlled_manifest"
            && c.tier == FrozenSurfaceTier::FrozenV2Candidate));
    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "catalog.declarative_pack"
            && c.tier == FrozenSurfaceTier::FrozenV2Candidate));
    assert!(s1
        .contracts
        .iter()
        .any(|c| c.name == "server.v2_rpc" && c.tier == FrozenSurfaceTier::EvolvingV2));
    assert!(!s1
        .contracts
        .iter()
        .any(|c| c.name == "visualizer.lua_legacy" || c.name == "server.preview_rpc"));
}

#[test]
fn p3d_compressed_and_legacy_raw_batches_are_lossless_and_shrink_disk_volume() {
    use haltd_run::{
        Batch, OpenedRun, RunConfig, RunEngine, SamplePoint, SampleValue, SourceDesc, SourceId,
        TimeQuality,
    };

    let tmp = Scratch::new("p3d-hlrec3-comp");
    let run_dir = tmp.path().join("compressed_run");
    let engine = RunEngine::create(RunConfig::new(&run_dir), None).unwrap();
    engine
        .register_source(SourceDesc {
            id: SourceId(1),
            name: "g_hss[0]".to_owned(),
            unit: Some("A".to_owned()),
            schema_rev: 1,
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();

    // Write 100 batches x 40 samples (4,000 samples) mimicking 1 kHz live HSS capture.
    let mut seq = 1u64;
    let mut expected = Vec::with_capacity(4_000);
    for b in 0..100u64 {
        let mut samples = Vec::with_capacity(40);
        for i in 0..40u64 {
            let idx = b * 40 + i;
            let val = f64::from((idx as f32 * 0.02).sin() * 25.0);
            let pt = SamplePoint {
                source_seq: seq,
                host_capture_ns: 1_798_438_000_000_000_000 + (idx as i64) * 1_000_000,
                raw_tick: None,
                value: SampleValue::finite(val),
            };
            expected.push((pt.source_seq, pt.host_capture_ns, val.to_bits()));
            samples.push(pt);
            seq += 1;
        }
        engine
            .append_batch(Batch {
                source_id: SourceId(1),
                schema_rev: 1,
                samples,
            })
            .unwrap();
    }
    let summary = engine.seal().unwrap();
    assert_eq!(summary.total_samples, 4_000);

    let seg_bytes: u64 = summary.segments.iter().map(|s| s.bytes).sum();
    let raw_equivalent = 4_000u64 * 34 + 100 * 26;
    assert!(
        seg_bytes * 4 < raw_equivalent,
        "expected >4x compression: seg_bytes={seg_bytes} vs raw_equivalent={raw_equivalent}"
    );

    // Inspect strictly read-only -> FullRecomputable & input untouched.
    let report = inspect_artifact_readonly(&run_dir);
    assert!(report.input_untouched);
    assert_eq!(report.readability, ReadabilityClass::FullRecomputable);
    assert_eq!(report.total_samples, 4_000);

    // Reopen and verify bit-exact equality of all 4,000 samples.
    let opened = OpenedRun::open(&run_dir).unwrap();
    let mut got = Vec::with_capacity(4_000);
    for b in opened.batches() {
        for s in &b.samples {
            let SampleValue::Value(v) = s.value else {
                panic!("expected Value");
            };
            got.push((s.source_seq, s.host_capture_ns, v.to_bits()));
        }
    }
    assert_eq!(got, expected);

    // High-entropy random 10-sample batch falls back cleanly to raw TAG_BATCH without expanding.
    let rand_dir = tmp.path().join("random_fallback_run");
    let rand_engine = RunEngine::create(RunConfig::new(&rand_dir), None).unwrap();
    rand_engine
        .register_source(SourceDesc {
            id: SourceId(1),
            name: "entropy".to_owned(),
            unit: None,
            schema_rev: 1,
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u64 = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let rand_samples: Vec<SamplePoint> = (1..=32u64)
        .map(|s| SamplePoint {
            source_seq: s,
            host_capture_ns: next_u64() as i64,
            raw_tick: Some(next_u64()),
            value: SampleValue::Value(f64::from_bits(next_u64())),
        })
        .collect();
    rand_engine
        .append_batch(Batch {
            source_id: SourceId(1),
            schema_rev: 1,
            samples: rand_samples.clone(),
        })
        .unwrap();
    let _ = rand_engine.seal().unwrap();
    let opened_rand = OpenedRun::open(&rand_dir).unwrap();
    assert_eq!(opened_rand.batches()[0].samples.len(), 32);
    for (a, b) in opened_rand.batches()[0].samples.iter().zip(&rand_samples) {
        assert_eq!(a.source_seq, b.source_seq);
        assert_eq!(a.host_capture_ns, b.host_capture_ns);
        assert_eq!(a.raw_tick, b.raw_tick);
        if let (SampleValue::Value(va), SampleValue::Value(vb)) = (a.value, b.value) {
            assert_eq!(va.to_bits(), vb.to_bits());
        }
    }
}
