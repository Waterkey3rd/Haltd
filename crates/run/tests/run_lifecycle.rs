//! P0-04 run lifecycle tests: synthetic batches, gap/quality accounting,
//! pinned pre/post windows, rolling eviction protection, two isolated views,
//! and bounded slow subscribers. Zero hardware, zero sleeps.

mod common;

use std::sync::Arc;

use common::{batch, desc, pt, Scratch, MS};
use haltd_contracts::{ManualClock, SessionId};
use haltd_run::{
    IncompleteReason, LossCount, OpenedRun, Revision, RunCompleteness, RunConfig, RunEngine,
    RunError, RunView, SamplePoint, SampleValue, SourceId, TimeQuality, ViewMode,
};

#[test]
fn t1_synthetic_batches_zero_missing_invalid_gaps_and_unpersisted_accounting() {
    let tmp = Scratch::new("t1");
    let clock = Arc::new(ManualClock::new(10 * MS));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    cfg.auto_flush = false;
    cfg.max_unpersisted_samples = 6;
    cfg.subscriber_queue_capacity = 1;

    let run = RunEngine::create(cfg, Some(SessionId::new(7).unwrap())).unwrap();
    let iq = desc(
        1,
        "iq",
        Some("A"),
        TimeQuality::TargetSynced {
            estimated_error_ns: 250,
        },
    );
    run.register_source(iq.clone()).unwrap();
    assert!(matches!(
        run.register_source(iq),
        Err(RunError::DuplicateSource(SourceId(1)))
    ));
    assert!(matches!(
        run.append_batch(batch(99, vec![pt(1, 10 * MS, SampleValue::Value(1.0))])),
        Err(RunError::UnknownSource(SourceId(99)))
    ));

    let stalled = run.subscribe();
    run.append_batch(batch(
        1,
        vec![
            SamplePoint {
                source_seq: 1,
                host_capture_ns: 10 * MS,
                raw_tick: Some(1000),
                value: SampleValue::Value(0.0),
            },
            pt(2, 11 * MS, SampleValue::Missing),
            pt(3, 12 * MS, SampleValue::Invalid),
        ],
    ))
    .unwrap();

    // Sequence jump 3 -> 7 records exact capture gap of 3 samples; still unpersisted.
    run.append_batch(batch(1, vec![pt(7, 16 * MS, SampleValue::Value(-0.0))]))
        .unwrap();
    assert!(matches!(
        run.append_batch(batch(1, vec![pt(7, 17 * MS, SampleValue::Value(1.0))])),
        Err(RunError::NonMonotonicSourceSeq {
            source_id: SourceId(1),
            expected_min: 8,
            got: 7
        })
    ));

    // Overflow write buffer (> 6 unpersisted) accounts recorder_dropped separately.
    run.append_batch(batch(
        1,
        vec![
            pt(8, 18 * MS, SampleValue::Value(1.0)),
            pt(9, 19 * MS, SampleValue::Value(2.0)),
            pt(10, 20 * MS, SampleValue::Value(3.0)),
        ],
    ))
    .unwrap();
    run.note_late_arrival(SourceId(1)).unwrap();

    let before_flush = run.quality(stalled.skipped());
    let q = &before_flush.sources[0];
    assert_eq!(q.received_samples, 7);
    assert_eq!(q.persisted_samples, 0);
    assert_eq!(q.unpersisted_samples, 4); // 7 received - 0 persisted - 3 recorder_dropped
    assert_eq!(q.recorder_dropped, 3);
    assert_eq!(q.subscriber_skipped, 1);
    assert_eq!(q.late_arrivals, 1);
    assert_eq!(q.capture_gaps, LossCount::Exact { count: 3 });

    // Explicit unknown-count gap upgrades capture_gaps to LossCount::Unknown without erasing others.
    run.record_gap(Some(SourceId(1)), None, "dma overrun")
        .unwrap();
    run.flush().unwrap();
    let after_flush = run.quality(stalled.skipped());
    let q2 = &after_flush.sources[0];
    assert_eq!(q2.persisted_samples, 4);
    assert_eq!(q2.unpersisted_samples, 0);
    assert_eq!(q2.recorder_dropped, 3);
    assert_eq!(q2.capture_gaps, LossCount::Unknown);

    let summary = run.seal().unwrap();
    assert_eq!(summary.completeness, RunCompleteness::Sealed);
    assert!(matches!(
        run.append_batch(batch(1, vec![pt(11, 21 * MS, SampleValue::Value(4.0))])),
        Err(RunError::AlreadySealed)
    ));

    let reopened = OpenedRun::open(tmp.path()).unwrap();
    let pts: Vec<_> = reopened
        .batches()
        .into_iter()
        .flat_map(|b| b.samples)
        .collect();
    assert_eq!(pts.len(), 4);
    assert_eq!(pts[0].value, SampleValue::Value(0.0));
    assert_eq!(pts[0].raw_tick, Some(1000));
    assert_eq!(pts[1].value, SampleValue::Missing);
    assert_eq!(pts[2].value, SampleValue::Invalid);
    assert!(matches!(pts[3].value, SampleValue::Value(v) if v.to_bits() == (-0.0f64).to_bits()));
}

#[test]
fn t3_pin_window_protects_pre_segments_from_rolling_eviction_and_seals_complete_window() {
    let tmp = Scratch::new("t3");
    let clock = Arc::new(ManualClock::new(0));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    cfg.max_segment_samples = 2;
    cfg.max_retained_segments = Some(2);

    let run = RunEngine::create(cfg, None).unwrap();
    run.register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();

    // Seg 1: 0..10 ms, Seg 2: 20..30 ms, Seg 3: 40..50 ms -> Seg 1 evicted by rolling cap.
    for seg in 0..3u64 {
        let s1 = seg * 2 + 1;
        let t1 = (seg as i64) * 20 * MS;
        run.append_batch(batch(
            1,
            vec![
                pt(s1, t1, SampleValue::Value(s1 as f64)),
                pt(s1 + 1, t1 + 10 * MS, SampleValue::Value((s1 + 1) as f64)),
            ],
        ))
        .unwrap();
    }
    assert!(!tmp.path().join("seg_000001.hlrec3").exists());
    assert!(tmp.path().join("seg_000002.hlrec3").exists());

    // Pin [20 ms, 80 ms]: protects seg 2 & 3 immediately, then waits for post-window to 80 ms.
    let pin = run.pin_window(20 * MS, 80 * MS).unwrap();
    for seg in 3..7u64 {
        let s1 = seg * 2 + 1;
        let t1 = (seg as i64) * 20 * MS;
        run.append_batch(batch(
            1,
            vec![
                pt(s1, t1, SampleValue::Value(s1 as f64)),
                pt(s1 + 1, t1 + 10 * MS, SampleValue::Value((s1 + 1) as f64)),
            ],
        ))
        .unwrap();
    }

    let cov = run.pin_coverage(pin).unwrap();
    assert!(cov.complete);
    assert!(!cov.missing_pre_window);
    assert!(!cov.missing_post_window);
    assert_eq!(cov.actual_start_ns, Some(20 * MS));
    assert_eq!(cov.actual_end_ns, Some(80 * MS));
    assert!(cov.segment_seqs.contains(&2));
    assert!(tmp.path().join("seg_000002.hlrec3").exists());

    let pin_dir = cov.sealed_dir.expect("sealed pin dir");
    let pin_summary = OpenedRun::read_summary(&pin_dir).unwrap();
    assert_eq!(pin_summary.completeness, RunCompleteness::Sealed);
    assert_eq!(pin_summary.planned_window_ns, Some((20 * MS, 80 * MS)));
    let opened_pin = OpenedRun::open(&pin_dir).unwrap();
    let ts: Vec<i64> = opened_pin
        .batches()
        .into_iter()
        .flat_map(|b| b.samples)
        .map(|s| s.host_capture_ns)
        .filter(|&t| (20 * MS..=80 * MS).contains(&t))
        .collect();
    assert_eq!(
        ts,
        vec![
            20 * MS,
            30 * MS,
            40 * MS,
            50 * MS,
            60 * MS,
            70 * MS,
            80 * MS
        ]
    );

    // Pinning a range whose pre-window was already evicted flags PreWindowTruncated.
    let late_pin = run.pin_window(0, 80 * MS).unwrap();
    let late_cov = run.pin_coverage(late_pin).unwrap();
    assert!(!late_cov.complete);
    assert!(late_cov.missing_pre_window);
    assert!(!late_cov.missing_post_window);
    let late_summary = OpenedRun::read_summary(late_cov.sealed_dir.as_ref().unwrap()).unwrap();
    assert_eq!(
        late_summary.completeness,
        RunCompleteness::Incomplete {
            reasons: vec![IncompleteReason::PreWindowTruncated]
        }
    );
}

#[test]
fn t4_pin_window_early_seal_reports_incomplete_post_window_and_actual_bounds() {
    let tmp = Scratch::new("t4");
    let clock = Arc::new(ManualClock::new(10 * MS));
    let mut cfg = RunConfig::new(tmp.path());
    cfg.clock = clock;
    let run = RunEngine::create(cfg, None).unwrap();
    run.register_source(desc(1, "vbus", Some("V"), TimeQuality::Unknown))
        .unwrap();

    run.append_batch(batch(
        1,
        vec![
            pt(1, 10 * MS, SampleValue::Value(24.0)),
            pt(2, 40 * MS, SampleValue::Value(23.5)),
        ],
    ))
    .unwrap();
    let pin = run.pin_window(10 * MS, 100 * MS).unwrap();
    let summary = run.seal().unwrap();

    assert_eq!(summary.pinned_windows.len(), 1);
    let cov = &summary.pinned_windows[0];
    assert_eq!(cov.pin_id, pin);
    assert!(!cov.complete);
    assert!(!cov.missing_pre_window);
    assert!(cov.missing_post_window);
    assert_eq!(cov.planned_start_ns, 10 * MS);
    assert_eq!(cov.planned_end_ns, 100 * MS);
    assert_eq!(cov.actual_start_ns, Some(10 * MS));
    assert_eq!(cov.actual_end_ns, Some(40 * MS));

    let pin_dir = cov.sealed_dir.as_ref().unwrap();
    let pin_summary = OpenedRun::read_summary(pin_dir).unwrap();
    assert_eq!(
        pin_summary.completeness,
        RunCompleteness::Incomplete {
            reasons: vec![IncompleteReason::PostWindowTruncated]
        }
    );
    assert_eq!(pin_summary.planned_window_ns, Some((10 * MS, 100 * MS)));
    assert_eq!(pin_summary.pinned_windows[0].actual_end_ns, Some(40 * MS));
}

#[test]
fn t5_two_views_isolated_across_sealed_history_and_live_run() {
    let tmp1 = Scratch::new("t5-r1");
    let tmp2 = Scratch::new("t5-r2");

    // R1: sealed historical run.
    let r1_live = RunEngine::create(RunConfig::new(tmp1.path()), None).unwrap();
    r1_live
        .register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();
    r1_live
        .append_batch(batch(1, vec![pt(1, 10 * MS, SampleValue::Value(1.5))]))
        .unwrap();
    r1_live.seal().unwrap();
    let r1 = OpenedRun::open(tmp1.path()).unwrap();

    // R2: live rolling run with eviction cap.
    let mut cfg2 = RunConfig::new(tmp2.path());
    cfg2.max_segment_samples = 1;
    cfg2.max_retained_segments = Some(2);
    let r2 = RunEngine::create(cfg2, None).unwrap();
    r2.register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();

    let view_a = RunView::open_offline(Arc::clone(&r1), ViewMode::LiveTail);
    let view_b = RunView::open_live(Arc::clone(&r2), ViewMode::LiveTail);

    let rev1 = r2
        .append_batch(batch(1, vec![pt(1, 100 * MS, SampleValue::Value(10.0))]))
        .unwrap();
    let view_c = RunView::open_live(Arc::clone(&r2), ViewMode::Pinned(rev1));
    let rev2 = r2
        .append_batch(batch(1, vec![pt(2, 200 * MS, SampleValue::Value(20.0))]))
        .unwrap();

    let snap_a = view_a.snapshot().unwrap();
    let snap_b = view_b.snapshot().unwrap();
    let snap_c = view_c.snapshot().unwrap();
    assert_ne!(snap_a.view_id, snap_b.view_id);
    assert_eq!(snap_a.run_id, r1.summary().run_id);
    assert_eq!(snap_b.run_id, r2.run_id());
    assert_eq!(snap_b.revision, rev2);
    assert_eq!(snap_c.revision, rev1);
    assert_eq!(snap_c.batches.len(), 1);
    assert_eq!(snap_b.batches.len(), 2);

    // Dropping View A does not affect View B or R2.
    drop(view_a);
    let rev3 = r2
        .append_batch(batch(1, vec![pt(3, 300 * MS, SampleValue::Value(30.0))]))
        .unwrap();
    assert_eq!(view_b.snapshot().unwrap().revision, rev3);
    assert_eq!(r1.summary().total_samples, 1);

    // Trigger rolling eviction of seg 1 (rev1): View C must report RevisionEvicted.
    r2.append_batch(batch(1, vec![pt(4, 400 * MS, SampleValue::Value(40.0))]))
        .unwrap();
    assert!(matches!(
        view_c.snapshot(),
        Err(RunError::RevisionEvicted { requested, .. }) if requested == rev1
    ));
}

#[test]
fn t9_slow_subscriber_skips_independently_without_affecting_fast_subscriber_or_recorder() {
    let tmp = Scratch::new("t9");
    let mut cfg = RunConfig::new(tmp.path());
    cfg.subscriber_queue_capacity = 2;
    let run = RunEngine::create(cfg, None).unwrap();
    run.register_source(desc(1, "iq", Some("A"), TimeQuality::HostCaptureOnly))
        .unwrap();

    let fast = run.subscribe();
    let slow = run.subscribe();
    let mut fast_seen = 0u64;
    for i in 1..=20u64 {
        run.append_batch(batch(
            1,
            vec![pt(i, (i as i64) * MS, SampleValue::Value(i as f64))],
        ))
        .unwrap();
        while fast.try_recv().is_some() {
            fast_seen += 1;
        }
    }

    assert_eq!(fast_seen, 20);
    assert_eq!(fast.skipped(), 0);
    assert_eq!(slow.skipped(), 18);
    let mut slow_remaining = Vec::new();
    while let Some(item) = slow.try_recv() {
        slow_remaining.push(item.revision);
    }
    assert_eq!(slow_remaining, vec![Revision(19), Revision(20)]);

    let summary = run.seal().unwrap();
    assert_eq!(summary.total_samples, 20);
    assert_eq!(summary.sources[0].recorder_dropped, 0);
    assert!(fast.is_closed());
    assert!(slow.is_closed());
}
