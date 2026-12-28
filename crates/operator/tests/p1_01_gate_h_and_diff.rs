//! M3 / P1-01 offline read-only Operator SDK, Gate H, AsOf alignment, sidecar cache,
//! security guardrails, and anchored multi-run diff integration tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use haltd_contracts::RunId;
use haltd_operator::{
    align_linear_bounded, asof_backward, compare_runs, generate_offline_fixtures, run_operator,
    run_static_pipeline, AlignMatch, AlignMissingReason, AlignQuery, AnchorBoundaryKind,
    CanFrameDecoder, DiffAnchor, DiffRejectReason, DiffRequest, DiffStatus, ExecutionLimits,
    ExtractOptions, OperatorError, OperatorInputDecl, OperatorManifest, OperatorRuntime,
    PipelineAlignMode, ProtectedAnnotation, ReferenceSample, RunOperatorRequest, SidecarCache,
    StaticPipelineConfig, SyncU16FrameDecoder, OPERATOR_SCHEMA_VERSION,
};
use haltd_run::{
    hash_file_blake3, Batch, BoundaryEvent, BoundaryKind, OpenedRun, RunConfig, RunEngine,
    RunMetadata, SamplePoint, SampleValue, SourceDesc, SourceId, TimeQuality,
};
use serde_json::json;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("haltd-p1-01-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn snapshot_tree_blake3(root: &Path) -> BTreeMap<String, String> {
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
fn gate_h_python_can_decoder_batch_invariance_cache_recompute_and_raw_immutability() {
    let tmp = Scratch::new("gate-h-can");
    let fixtures = generate_offline_fixtures(tmp.path()).unwrap();
    let before_hashes = snapshot_tree_blake3(&fixtures.run_a_dir);

    let run = OpenedRun::open(&fixtures.run_a_dir).unwrap();
    let manifest_path = repo_root().join("sdk/python/examples/can_decoder.manifest.json");
    let manifest = OperatorManifest::load(&manifest_path).unwrap();
    let manifest_dir = manifest_path.parent().unwrap();
    let cache = SidecarCache::new(tmp.path().join("sidecar-cache"));

    // Save a protected human annotation to verify derived cache eviction NEVER deletes it.
    cache
        .save_annotation(&ProtectedAnnotation {
            id: "note-1".to_owned(),
            run_id: run.summary().run_id.clone(),
            author: "reviewer".to_owned(),
            t_ns: Some(1_010_000_000),
            text: "Verified overcurrent witness".to_owned(),
            evidence: Vec::new(),
        })
        .unwrap();

    // 1. Run static pipeline (Bytes -> Python CAN Frame -> Backward AsOf with iq -> Span) at batch_size = 4096.
    let make_cfg = |batch_size: usize, use_cache: bool| StaticPipelineConfig {
        decoder_manifest: &manifest,
        decoder_manifest_dir: Some(manifest_dir),
        decoder_config: json!({"channel": 2}),
        decoded_waveform_id: "can.torque_nm".to_owned(),
        reference_signal: "iq".to_owned(),
        align_mode: PipelineAlignMode::BackwardAsOf,
        tolerance_ns: 2_000_000,
        anomaly_ref_threshold: 10.0,
        extract: ExtractOptions {
            batch_size,
            time_range_ns: None,
        },
        limits: ExecutionLimits::default(),
        cache: use_cache.then_some(&cache),
    };

    let res_4096 = run_static_pipeline(&run, &make_cfg(4096, true)).unwrap();
    assert!(!res_4096.decoder_exec.cache_hit);
    assert_eq!(res_4096.aligned_count, 4);
    assert_eq!(res_4096.missing_count, 0);
    assert_eq!(res_4096.anomaly_spans, 1);

    let can_wf = res_4096
        .output
        .waveforms
        .iter()
        .find(|w| w.id == "can.torque_nm")
        .unwrap();
    let torques: Vec<Option<f64>> = can_wf.points.iter().map(|p| p.value).collect();
    assert_eq!(torques, vec![Some(1.2), Some(4.5), Some(4.8), Some(1.5)]);
    assert_eq!(can_wf.unit.as_deref(), Some("Nm"));
    assert_eq!(can_wf.time_quality, TimeQuality::HostCaptureOnly);

    let can_table = res_4096
        .output
        .tables
        .iter()
        .find(|t| t.id == "can.frames")
        .unwrap();
    assert_eq!(can_table.rows.len(), 4);

    // Must contain CRC error span, RTT gap span, AND overcurrent anomaly span.
    assert!(res_4096
        .output
        .spans
        .iter()
        .any(|s| s.label == "CAN checksum error"));
    assert!(res_4096
        .output
        .spans
        .iter()
        .any(|s| s.label == "RTT byte gap"));
    assert!(res_4096
        .output
        .spans
        .iter()
        .any(|s| s.label == "iq over threshold"));

    // 2. Cache hit returns identical canonical digest.
    let res_cached = run_static_pipeline(&run, &make_cfg(4096, true)).unwrap();
    assert!(res_cached.decoder_exec.cache_hit);
    assert_eq!(
        res_cached.output.canonical_digest().unwrap(),
        res_4096.output.canonical_digest().unwrap()
    );

    // 3. Batch-size invariance: batch_size = 1 and 7 (without cache) produce bit-for-bit identical output!
    let res_1 = run_static_pipeline(&run, &make_cfg(1, false)).unwrap();
    let res_7 = run_static_pipeline(&run, &make_cfg(7, false)).unwrap();
    assert_eq!(
        res_1.output.canonical_digest().unwrap(),
        res_4096.output.canonical_digest().unwrap(),
        "batch_size=1 must equal batch_size=4096"
    );
    assert_eq!(
        res_7.output.canonical_digest().unwrap(),
        res_4096.output.canonical_digest().unwrap(),
        "batch_size=7 must equal batch_size=4096"
    );

    // 4. Delete derived cache and recompute -> bit-for-bit identical output & protected annotation intact!
    cache.clear_derived().unwrap();
    let annotations = cache.list_annotations(&run.summary().run_id).unwrap();
    assert_eq!(annotations.len(), 1);
    assert_eq!(annotations[0].id, "note-1");

    let res_recomputed = run_static_pipeline(&run, &make_cfg(4096, true)).unwrap();
    assert!(!res_recomputed.decoder_exec.cache_hit);
    assert_eq!(res_recomputed.output.cache_key, res_4096.output.cache_key);
    assert_eq!(
        res_recomputed.output.canonical_digest().unwrap(),
        res_4096.output.canonical_digest().unwrap()
    );

    // 5. Differential check: Python third-party CAN decoder matches official Rust CanFrameDecoder.
    let rust_manifest = CanFrameDecoder::manifest_for(2);
    let mut rust_req = RunOperatorRequest::new(&rust_manifest);
    rust_req.config = json!({"channel": 2});
    let rust_exec = run_operator(&run, &rust_req).unwrap();
    assert_eq!(
        rust_exec.output.waveforms,
        res_4096.decoder_exec.output.waveforms
    );
    assert_eq!(rust_exec.output.tables, res_4096.decoder_exec.output.tables);
    assert_eq!(rust_exec.output.spans, res_4096.decoder_exec.output.spans);

    // 6. Gate H immutability check: raw run directory is 100% byte-identical!
    let after_hashes = snapshot_tree_blake3(&fixtures.run_a_dir);
    assert_eq!(after_hashes, before_hashes);
}

#[test]
fn differential_rust_vs_python_sync_u16_across_gaps_resets_and_chunking() {
    let tmp = Scratch::new("diff-sync-u16");
    let fixtures = generate_offline_fixtures(tmp.path()).unwrap();
    let run = OpenedRun::open(&fixtures.run_a_dir).unwrap();

    let rust_manifest = SyncU16FrameDecoder::manifest_for(3);
    let py_manifest_path = repo_root().join("sdk/python/examples/sync_u16_decoder.manifest.json");
    let py_manifest = OperatorManifest::load(&py_manifest_path).unwrap();
    let py_dir = py_manifest_path.parent().unwrap();

    let mut rust_base = None;
    for batch_size in [1usize, 7, 4096] {
        let mut rreq = RunOperatorRequest::new(&rust_manifest);
        rreq.config = json!({"channel": 3});
        rreq.extract.batch_size = batch_size;
        let rout = run_operator(&run, &rreq).unwrap().output;

        let mut preq = RunOperatorRequest::new(&py_manifest);
        preq.manifest_dir = Some(py_dir);
        preq.config = json!({"channel": 3});
        preq.extract.batch_size = batch_size;
        let pout = run_operator(&run, &preq).unwrap().output;

        assert_eq!(rout.waveforms, pout.waveforms, "batch_size={batch_size}");
        assert_eq!(rout.tables, pout.tables, "batch_size={batch_size}");

        let vals: Vec<Option<f64>> = rout.waveforms[0].points.iter().map(|p| p.value).collect();
        // Fixture ch3: noise + (AA 55 00 00 -> 0) + (AA 55 34 12 -> 4660) + (AA 55 34 <GAP> 12 dropped!) + (AA 55 78 56 -> 22136) + trailing 0xAA dropped!
        assert_eq!(vals, vec![Some(0.0), Some(4660.0), Some(22136.0)]);
        assert_eq!(rout.waveforms[0].time_quality, TimeQuality::HostCaptureOnly);

        if let Some(prev) = &rust_base {
            assert_eq!(*prev, rout.canonical_digest().unwrap());
        } else {
            rust_base = Some(rout.canonical_digest().unwrap());
        }
    }
}

#[test]
fn operator_security_boundaries_reject_non_readonly_hardware_cmd_timeout_and_amplification() {
    let tmp = Scratch::new("security");
    let fixtures = generate_offline_fixtures(tmp.path()).unwrap();
    let run = OpenedRun::open(&fixtures.run_a_dir).unwrap();

    // 1. Non-read-only manifest is rejected immediately.
    let mut bad_manifest = SyncU16FrameDecoder::manifest_for(3);
    bad_manifest.read_only = false;
    let err = run_operator(&run, &RunOperatorRequest::new(&bad_manifest)).unwrap_err();
    assert!(
        matches!(err, OperatorError::NonReadOnlyRejected { .. }),
        "{err}"
    );

    // 2. Subprocess attempting forbidden hardware write command is killed & rejected.
    let evil_script = tmp.path().join("evil_hw.py");
    fs::write(
        &evil_script,
        "import json, sys\nfor _ in sys.stdin:\n    pass\nprint(json.dumps({'type':'writeMem','addr':0x20000000}))\n",
    )
    .unwrap();
    let evil_manifest = OperatorManifest {
        schema_version: OPERATOR_SCHEMA_VERSION,
        id: "test.evil_hw".to_owned(),
        version: "1.0.0".to_owned(),
        description: "attempts forbidden hardware write".to_owned(),
        runtime: OperatorRuntime::PythonSubprocess {
            script: evil_script.to_string_lossy().into_owned(),
            python: None,
        },
        read_only: true,
        inputs: vec![OperatorInputDecl::RawRtt { channel: 3 }],
        outputs: Vec::new(),
        knowledge_version: "v1".to_owned(),
    };
    let err = run_operator(&run, &RunOperatorRequest::new(&evil_manifest)).unwrap_err();
    assert!(
        matches!(err, OperatorError::HardwareActionForbidden { .. }),
        "{err}"
    );

    // 3. Slow/hanging subprocess is terminated by timeout without blocking caller.
    let slow_script = tmp.path().join("slow_op.py");
    fs::write(&slow_script, "import time\ntime.sleep(30)\n").unwrap();
    let slow_manifest = OperatorManifest {
        schema_version: OPERATOR_SCHEMA_VERSION,
        id: "test.slow".to_owned(),
        version: "1.0.0".to_owned(),
        description: "sleeps past timeout".to_owned(),
        runtime: OperatorRuntime::PythonSubprocess {
            script: slow_script.to_string_lossy().into_owned(),
            python: None,
        },
        read_only: true,
        inputs: vec![OperatorInputDecl::RawRtt { channel: 3 }],
        outputs: Vec::new(),
        knowledge_version: "v1".to_owned(),
    };
    let mut slow_req = RunOperatorRequest::new(&slow_manifest);
    slow_req.limits.timeout = Duration::from_millis(150);
    let err = run_operator(&run, &slow_req).unwrap_err();
    assert!(
        matches!(err, OperatorError::TimeoutExceeded { .. }),
        "{err}"
    );

    // 4. Runaway amplification subprocess is terminated by output amplification limit.
    let spam_script = tmp.path().join("spam_op.py");
    fs::write(
        &spam_script,
        "import json\nfor i in range(10000):\n    print(json.dumps({'type':'warning','message':'x'*500}), flush=True)\n",
    )
    .unwrap();
    let spam_manifest = OperatorManifest {
        schema_version: OPERATOR_SCHEMA_VERSION,
        id: "test.spam".to_owned(),
        version: "1.0.0".to_owned(),
        description: "exceeds output amplification".to_owned(),
        runtime: OperatorRuntime::PythonSubprocess {
            script: spam_script.to_string_lossy().into_owned(),
            python: None,
        },
        read_only: true,
        inputs: vec![OperatorInputDecl::RawRtt { channel: 3 }],
        outputs: Vec::new(),
        knowledge_version: "v1".to_owned(),
    };
    let mut spam_req = RunOperatorRequest::new(&spam_manifest);
    spam_req.limits.max_output_amplification = 2.0;
    let err = run_operator(&run, &spam_req).unwrap_err();
    assert!(
        matches!(err, OperatorError::OutputAmplificationExceeded { .. }),
        "{err}"
    );
}

#[test]
fn asof_backward_and_bounded_linear_fence_boundaries_epochs_and_tolerance() {
    let refs = vec![
        ReferenceSample {
            point: SamplePoint {
                source_seq: 1,
                host_capture_ns: 100,
                raw_tick: None,
                value: SampleValue::Value(10.0),
            },
            clock_epoch: 0,
        },
        ReferenceSample {
            point: SamplePoint {
                source_seq: 2,
                host_capture_ns: 200,
                raw_tick: None,
                value: SampleValue::Value(20.0),
            },
            clock_epoch: 0,
        },
        ReferenceSample {
            point: SamplePoint {
                source_seq: 3,
                host_capture_ns: 400,
                raw_tick: None,
                value: SampleValue::Value(40.0),
            },
            clock_epoch: 1,
        },
    ];
    let boundaries = vec![BoundaryEvent {
        seq: 1,
        host_time_ns: 250,
        kind: BoundaryKind::Gap {
            source_id: Some(SourceId(1)),
            missed_samples: Some(2),
            reason: "hss drop".to_owned(),
        },
    }];

    let queries = vec![
        // Before first sample -> NoPriorSample
        AlignQuery {
            t_ns: 50,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
        },
        // Within tolerance [100, 150] -> Matched(10.0) / Interpolated(15.0)
        AlignQuery {
            t_ns: 150,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
        },
        // After gap boundary at 250 -> CrossedBoundary
        AlignQuery {
            t_ns: 260,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
        },
        // Wrong clock epoch -> CrossedClockEpoch
        AlignQuery {
            t_ns: 210,
            clock_epoch: 1,
            time_quality: TimeQuality::HostCaptureOnly,
        },
        // Exceeded tolerance (400 -> 500 > 60) -> ExceededTolerance
        AlignQuery {
            t_ns: 500,
            clock_epoch: 1,
            time_quality: TimeQuality::HostCaptureOnly,
        },
    ];

    let asof = asof_backward(&queries, &refs, &boundaries, Some(SourceId(1)), 60);
    assert_eq!(
        asof[0],
        AlignMatch::Missing {
            reason: AlignMissingReason::NoPriorSample
        }
    );
    assert!(matches!(
        asof[1],
        AlignMatch::Matched {
            value,
            skew_ns: 50,
            ..
        } if (value - 10.0).abs() < 1e-9
    ));
    assert_eq!(
        asof[2],
        AlignMatch::Missing {
            reason: AlignMissingReason::CrossedBoundary
        }
    );
    assert_eq!(
        asof[3],
        AlignMatch::Missing {
            reason: AlignMissingReason::CrossedClockEpoch
        }
    );
    assert_eq!(
        asof[4],
        AlignMatch::Missing {
            reason: AlignMissingReason::ExceededTolerance
        }
    );

    let lin = align_linear_bounded(&queries, &refs, &boundaries, Some(SourceId(1)), 150);
    assert!(matches!(
        lin[1],
        AlignMatch::Interpolated { value, gap_ns: 100, .. } if (value - 15.0).abs() < 1e-9
    ));
    assert_eq!(
        lin[4],
        AlignMatch::Missing {
            reason: AlignMissingReason::NoFollowingSample
        }
    );
}

#[test]
fn multi_run_anchored_diff_accepts_fault_and_threshold_and_rejects_invalid_preconditions() {
    let tmp = Scratch::new("diff");
    let fixtures = generate_offline_fixtures(tmp.path()).unwrap();
    let run_a = OpenedRun::open(&fixtures.run_a_dir).unwrap();
    let run_b = OpenedRun::open(&fixtures.run_b_dir).unwrap();

    // 1. Anchored by HardFault (exception=3) despite 8.5 s difference in absolute wall-clock time!
    let fault_report = compare_runs(
        &run_a,
        &run_b,
        &DiffRequest {
            anchor: DiffAnchor::FaultCard { exception: Some(3) },
            signals: vec!["iq".to_owned()],
            tolerance_ns: 500_000,
            relative_window_ns: None,
            require_max_error_ns: Some(500_000),
        },
    );
    assert_eq!(fault_report.status, DiffStatus::Compared);
    assert!(fault_report.correlation_not_causation);
    assert_eq!(fault_report.signals.len(), 1);
    let iq = &fault_report.signals[0];
    assert_eq!(iq.unit.as_deref(), Some("A"));
    assert_eq!(iq.compared_points, 20);
    assert!(
        (iq.max_abs_delta - 2.5).abs() < 1e-6,
        "got {}",
        iq.max_abs_delta
    );
    assert_eq!(iq.peak_evidence.len(), 2);

    // 2. Anchored by external stimulus threshold crossing (`iq >= 10 A`).
    let th_report = compare_runs(
        &run_a,
        &run_b,
        &DiffRequest {
            anchor: DiffAnchor::ThresholdCrossing {
                signal: "iq".to_owned(),
                threshold: 10.0,
                rising: true,
            },
            signals: vec!["iq".to_owned()],
            tolerance_ns: 500_000,
            relative_window_ns: None,
            require_max_error_ns: None,
        },
    );
    assert_eq!(th_report.status, DiffStatus::Compared);

    // 3. Reject when no common anchor exists (never silently fall back to raw wall-clock!).
    let no_anchor = compare_runs(
        &run_a,
        &run_b,
        &DiffRequest {
            anchor: DiffAnchor::Boundary {
                boundary: AnchorBoundaryKind::Reset,
            },
            signals: vec!["iq".to_owned()],
            tolerance_ns: 500_000,
            relative_window_ns: None,
            require_max_error_ns: None,
        },
    );
    assert!(matches!(
        no_anchor.status,
        DiffStatus::Rejected {
            reason: DiffRejectReason::MissingCommonAnchor { .. }
        }
    ));

    // 4. Reject on unit mismatch ("A" vs "V") and HostCaptureOnly precision claim.
    let volt_dir = tmp.path().join("run_volt");
    let cfg = RunConfig::new(&volt_dir);
    let mut meta = RunMetadata::new(RunId::generate().unwrap(), None, 10_000_000);
    meta.time_quality = TimeQuality::HostCaptureOnly;
    let eng = RunEngine::create_with_metadata(cfg, meta).unwrap();
    eng.register_source(SourceDesc {
        id: SourceId(1),
        name: "iq".to_owned(),
        unit: Some("V".to_owned()),
        schema_rev: 1,
        time_quality: TimeQuality::HostCaptureOnly,
    })
    .unwrap();
    eng.append_batch(Batch {
        source_id: SourceId(1),
        schema_rev: 1,
        samples: vec![SamplePoint {
            source_seq: 1,
            host_capture_ns: 10_000_000,
            raw_tick: None,
            value: SampleValue::Value(12.0),
        }],
    })
    .unwrap();
    eng.seal().unwrap();
    let run_volt = OpenedRun::open(&volt_dir).unwrap();

    let unit_rej = compare_runs(
        &run_a,
        &run_volt,
        &DiffRequest {
            anchor: DiffAnchor::ExplicitTimestamp {
                left_t_ns: 1_010_000_000,
                right_t_ns: 10_000_000,
                rationale: "manual check".to_owned(),
            },
            signals: vec!["iq".to_owned()],
            tolerance_ns: 2_000_000,
            relative_window_ns: None,
            require_max_error_ns: None,
        },
    );
    assert!(matches!(
        unit_rej.status,
        DiffStatus::Rejected {
            reason: DiffRejectReason::UnitMismatch { .. }
        }
    ));

    let prec_rej = compare_runs(
        &run_a,
        &run_volt,
        &DiffRequest {
            anchor: DiffAnchor::ExplicitTimestamp {
                left_t_ns: 1_010_000_000,
                right_t_ns: 10_000_000,
                rationale: "manual check".to_owned(),
            },
            signals: vec!["iq".to_owned()],
            tolerance_ns: 2_000_000,
            relative_window_ns: None,
            require_max_error_ns: Some(2_000_000),
        },
    );
    assert!(matches!(
        prec_rej.status,
        DiffStatus::Rejected {
            reason: DiffRejectReason::InsufficientTimeEvidence { .. }
        }
    ));
}
