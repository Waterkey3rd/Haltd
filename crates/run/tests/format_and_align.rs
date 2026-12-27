//! P0-04 format & alignment tests: BASE-01 99/100/121 ms live vs recompute,
//! batch-size 1/7/4096 invariance, O(1) summary, blake3 immutability/tamper,
//! unsealed/truncated recovery, and optional vs required unknown frames.

mod common;

use std::fs;
use std::io::Write;
use std::sync::Arc;

use common::{batch, desc, hash_bytes, pt, Scratch, MS};
use haltd_contracts::{ManualClock, RunId};
use haltd_run::{
    recompute_aligned, AlignedCell, BoundaryEvent, BoundaryKind, IncompleteReason, LateDisposition,
    LiveWatermarkAligner, OpenedRun, RunCompleteness, RunConfig, RunEngine, RunError, RunMetadata,
    SampleValue, SourceId, TimeQuality, HLREC_MAGIC_V3, HLREC_V3_VERSION, MANIFEST_FILE,
    RECORD_FLAG_REQUIRED,
};

#[test]
fn t2_base01_late_arrival_99_100_121_live_vs_recompute_and_batch_invariance() {
    let tmp = Scratch::new("t2");
    let clock = Arc::new(ManualClock::new(0));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    let run = RunEngine::create(cfg, None).unwrap();
    run.register_source(desc(1, "a", None, TimeQuality::HostCaptureOnly))
        .unwrap();
    run.register_source(desc(2, "b", None, TimeQuality::HostCaptureOnly))
        .unwrap();

    let mut live = LiveWatermarkAligner::new(vec![SourceId(1), SourceId(2)], 20 * MS, true);
    let batch_a = batch(
        1,
        vec![
            pt(1, 100 * MS, SampleValue::Value(1.0)),
            pt(2, 121 * MS, SampleValue::Value(2.0)),
        ],
    );
    run.append_batch(batch_a.clone()).unwrap();
    live.push_batch(&batch_a);
    let emitted_1 = live.drain(false);
    assert_eq!(emitted_1.len(), 1);
    assert_eq!(emitted_1[0].t_ns, 100 * MS);
    assert_eq!(
        emitted_1[0].columns,
        vec![AlignedCell::Sample(1.0), AlignedCell::Missing]
    );

    // Late arrival B = 99 ms after 100 ms already emitted.
    let batch_b = batch(2, vec![pt(1, 99 * MS, SampleValue::Value(42.0))]);
    run.append_batch(batch_b.clone()).unwrap();
    live.push_batch(&batch_b);
    let emitted_2 = live.drain(true);
    assert_eq!(emitted_2.len(), 1);
    assert_eq!(emitted_2[0].t_ns, 121 * MS);
    assert_eq!(
        emitted_2[0].columns,
        vec![AlignedCell::Sample(2.0), AlignedCell::Missing]
    );
    assert_eq!(live.late_events().len(), 1);
    let late = live.late_events()[0];
    assert_eq!(late.source_id, SourceId(2));
    assert_eq!(late.event_t_ns, 99 * MS);
    assert_eq!(late.published_t_ns, 100 * MS);
    assert_eq!(late.disposition, LateDisposition::RejectedAndRecorded);

    // Seal and reopen boardlessly: raw evidence keeps B=99 ms intact for recompute.
    run.seal().unwrap();
    let reopened = OpenedRun::open(tmp.path()).unwrap();
    let recomputed = recompute_aligned(
        &reopened.batches(),
        &reopened.boundaries(),
        &[SourceId(1), SourceId(2)],
        true,
    );
    assert_eq!(recomputed.len(), 3);
    assert_eq!(recomputed[0].t_ns, 99 * MS);
    assert_eq!(
        recomputed[0].columns,
        vec![AlignedCell::Missing, AlignedCell::Sample(42.0)]
    );
    assert_eq!(recomputed[1].t_ns, 100 * MS);
    assert_eq!(
        recomputed[1].columns,
        vec![AlignedCell::Sample(1.0), AlignedCell::Held(42.0)]
    );
    assert_eq!(recomputed[2].t_ns, 121 * MS);
    assert_eq!(
        recomputed[2].columns,
        vec![AlignedCell::Sample(2.0), AlignedCell::Held(42.0)]
    );

    // Batch-size invariance (1 / 7 / 4096) + Reset boundary breaks ZOH.
    let mut src1_pts = Vec::new();
    let mut src2_pts = Vec::new();
    for i in 1..=30u64 {
        src1_pts.push(pt(i, (i as i64) * 10 * MS, SampleValue::Value(i as f64)));
        if i % 3 == 0 {
            src2_pts.push(pt(
                i / 3,
                (i as i64) * 10 * MS - 5 * MS,
                SampleValue::Value((i * 10) as f64),
            ));
        }
    }
    let boundaries = vec![BoundaryEvent {
        seq: 1,
        host_time_ns: 150 * MS,
        kind: BoundaryKind::Reset,
    }];
    let mut outputs = Vec::new();
    for chunk_size in [1usize, 7, 4096] {
        let mut batches = Vec::new();
        for c in src1_pts.chunks(chunk_size) {
            batches.push(batch(1, c.to_vec()));
        }
        for c in src2_pts.chunks(chunk_size) {
            batches.push(batch(2, c.to_vec()));
        }
        outputs.push(recompute_aligned(
            &batches,
            &boundaries,
            &[SourceId(1), SourceId(2)],
            true,
        ));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(outputs[1], outputs[2]);
    let at_reset = outputs[0].iter().find(|r| r.t_ns == 150 * MS).unwrap();
    assert_eq!(
        at_reset.columns,
        vec![AlignedCell::Sample(15.0), AlignedCell::Missing]
    );

    // Single-source Gap resets only the affected source's ZOH, keeping the other intact.
    let gap_batches = vec![
        batch(
            1,
            vec![
                pt(1, 10 * MS, SampleValue::Value(1.0)),
                pt(2, 30 * MS, SampleValue::Value(2.0)),
            ],
        ),
        batch(2, vec![pt(1, 10 * MS, SampleValue::Value(100.0))]),
    ];
    let single_gap = vec![BoundaryEvent {
        seq: 1,
        host_time_ns: 20 * MS,
        kind: BoundaryKind::Gap {
            source_id: Some(SourceId(2)),
            missed_samples: Some(1),
            reason: "drop on src2".to_owned(),
        },
    }];
    let gap_rows = recompute_aligned(&gap_batches, &single_gap, &[SourceId(1), SourceId(2)], true);
    assert_eq!(gap_rows[1].t_ns, 30 * MS);
    assert_eq!(
        gap_rows[1].columns,
        vec![AlignedCell::Sample(2.0), AlignedCell::Missing]
    );
}

#[test]
fn t6_boardless_reopen_o1_summary_blake3_immutability_and_tamper_detection() {
    let tmp = Scratch::new("t6");
    let clock = Arc::new(ManualClock::new(500));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    cfg.max_segment_samples = 2;

    let mut meta = RunMetadata::new(RunId::new(42).unwrap(), None, 500);
    meta.firmware_digest = None;
    meta.time_quality = TimeQuality::Unknown;

    let run = RunEngine::create_with_metadata(cfg, meta).unwrap();
    run.register_source(desc(1, "speed", Some("rpm"), TimeQuality::Unknown))
        .unwrap();
    run.append_batch(batch(
        1,
        vec![
            pt(1, MS, SampleValue::Value(100.0)),
            pt(2, 2 * MS, SampleValue::Value(200.0)),
        ],
    ))
    .unwrap();
    run.append_batch(batch(1, vec![pt(3, 3 * MS, SampleValue::Value(300.0))]))
        .unwrap();
    let sealed_summary = run.seal().unwrap();
    assert_eq!(sealed_summary.segments.len(), 2);

    let seg1 = tmp.path().join("seg_000001.hlrec3");
    let seg2 = tmp.path().join("seg_000002.hlrec3");
    let mf = tmp.path().join(MANIFEST_FILE);
    let before = (hash_bytes(&seg1), hash_bytes(&seg2), hash_bytes(&mf));

    let summary_only = OpenedRun::read_summary(tmp.path()).unwrap();
    assert_eq!(summary_only.run_id, sealed_summary.run_id);
    assert_eq!(summary_only.firmware_digest, None);
    assert_eq!(summary_only.time_quality, TimeQuality::Unknown);
    assert_eq!(summary_only.total_samples, 3);

    let opened = OpenedRun::open(tmp.path()).unwrap();
    assert_eq!(opened.summary().completeness, RunCompleteness::Sealed);
    assert_eq!(opened.batches().len(), 2);
    assert_eq!(
        before,
        (hash_bytes(&seg1), hash_bytes(&seg2), hash_bytes(&mf))
    );

    // Tamper 1 byte in a sealed segment -> DigestMismatch.
    let mut corrupted = fs::read(&seg1).unwrap();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0x01;
    fs::write(&seg1, &corrupted).unwrap();
    assert!(matches!(
        OpenedRun::open(tmp.path()),
        Err(RunError::DigestMismatch { segment: 1, .. })
    ));

    // Unknown manifest format_version -> UnknownVersion.
    let mut mf_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mf).unwrap()).unwrap();
    mf_json["formatVersion"] = serde_json::json!(99);
    fs::write(&mf, serde_json::to_vec_pretty(&mf_json).unwrap()).unwrap();
    assert!(matches!(
        OpenedRun::read_summary(tmp.path()),
        Err(RunError::UnknownVersion(99))
    ));
}

#[test]
fn t7_unsealed_crash_truncated_tail_and_optional_vs_required_unknown_frames() {
    let tmp = Scratch::new("t7-unsealed");
    let run = RunEngine::create(RunConfig::new(tmp.path()), None).unwrap();
    run.register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();
    run.append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(5.0))]))
        .unwrap();
    drop(run);

    let seg = tmp.path().join("seg_000001.hlrec3");
    let before = hash_bytes(&seg);
    let summary = OpenedRun::read_summary(tmp.path()).unwrap();
    assert!(matches!(
        summary.completeness,
        RunCompleteness::Incomplete { ref reasons }
            if reasons.contains(&IncompleteReason::MissingSealMarker)
    ));
    let opened = OpenedRun::open(tmp.path()).unwrap();
    assert!(matches!(
        opened.summary().completeness,
        RunCompleteness::Incomplete { ref reasons }
            if reasons.contains(&IncompleteReason::MissingSealMarker)
    ));
    assert_eq!(opened.batches().len(), 1);
    assert_eq!(hash_bytes(&seg), before);

    // Append truncated trailing bytes -> recovered without modifying file.
    let mut f = fs::OpenOptions::new().append(true).open(&seg).unwrap();
    f.write_all(&[3, RECORD_FLAG_REQUIRED, 0xff, 0xff, 0, 0, 0xde, 0xad])
        .unwrap();
    drop(f);
    let before_trunc = hash_bytes(&seg);
    let opened_trunc = OpenedRun::open(tmp.path()).unwrap();
    assert!(matches!(
        opened_trunc.summary().completeness,
        RunCompleteness::Incomplete { ref reasons }
            if reasons.contains(&IncompleteReason::TruncatedTail { dropped_tail_bytes: 8 })
    ));
    assert_eq!(opened_trunc.batches().len(), 1);
    assert_eq!(hash_bytes(&seg), before_trunc);

    // Unknown optional frame (Tag 6, flags=0) between two valid batches must be skipped;
    // required Tag 6 and unknown header required feature bits must fail explicitly.
    let tmp_opt = Scratch::new("t7-opt");
    let run_opt = RunEngine::create(RunConfig::new(tmp_opt.path()), None).unwrap();
    run_opt
        .register_source(desc(1, "iq", None, TimeQuality::HostCaptureOnly))
        .unwrap();
    run_opt
        .append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(1.0))]))
        .unwrap();
    let seg_opt = tmp_opt.path().join("seg_000001.hlrec3");
    let mut raw_first = fs::read(&seg_opt).unwrap();
    run_opt
        .append_batch(batch(1, vec![pt(2, 20 * MS, SampleValue::Value(2.0))]))
        .unwrap();
    let raw_both = fs::read(&seg_opt).unwrap();
    let second_frame = &raw_both[raw_first.len()..];
    drop(run_opt);

    let payload = b"future-optional-metadata";
    raw_first.push(6);
    raw_first.push(0);
    raw_first.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    raw_first.extend_from_slice(payload);
    raw_first.extend_from_slice(second_frame);
    fs::write(&seg_opt, &raw_first).unwrap();

    let opened_opt = OpenedRun::open(tmp_opt.path()).unwrap();
    let vals: Vec<_> = opened_opt
        .batches()
        .into_iter()
        .flat_map(|b| b.samples)
        .map(|s| s.value)
        .collect();
    assert_eq!(vals, vec![SampleValue::Value(1.0), SampleValue::Value(2.0)]);

    let flag_pos = raw_first.len() - second_frame.len() - payload.len() - 5;
    raw_first[flag_pos] = RECORD_FLAG_REQUIRED;
    fs::write(&seg_opt, &raw_first).unwrap();
    assert!(matches!(
        OpenedRun::open(tmp_opt.path()),
        Err(RunError::UnsupportedRequiredFeatures(6))
    ));

    let mut hdr = Vec::new();
    hdr.extend_from_slice(HLREC_MAGIC_V3);
    hdr.extend_from_slice(&HLREC_V3_VERSION.to_le_bytes());
    hdr.extend_from_slice(&0x0000_0004u32.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    fs::write(&seg_opt, &hdr).unwrap();
    assert!(matches!(
        OpenedRun::open(tmp_opt.path()),
        Err(RunError::UnsupportedRequiredFeatures(0x4))
    ));
}
