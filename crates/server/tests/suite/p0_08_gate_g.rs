//! P0-08 (M2b) Gate G concurrency & P0 latency integration tests:
//! - Live 10-channel x 1 kHz streaming through `Tsdb` -> `LiveRunIngestor` -> `RunEngine`
//!   with 4 concurrent consumers (3 fast + 1 stalled slow consumer): 0 recorder drops,
//!   0 capture gaps, 3 fast consumers 0 skips, 1 slow consumer skips independently.
//! - P0 P99 probe-actor latency comparison: maintenance baseline vs preview broker +
//!   active 10-channel live ingestor.

use crate::p0_05_common;

use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use haltd_run::{LossCount, OpenedRun, StorageBudget};
use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::AccessWidth;
use probe_mock::MockProbe;
use server::launch::LaunchProfile;
use server::runtime::{ExplicitRunStart, ProbeHandleExecutor, V2Runtime};
use tsdb::Tsdb;

use p0_05_common::Scratch;

fn spawn_connected_mock() -> (ProbeActor, ProbeHandle) {
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, vec![0x5Au8; 0x1000]);
    let actor = ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    handle
        .call_blocking(Priority::P0, |p| {
            p.connect(&probe_api::ConnectCfg::default())
        })
        .expect("actor connect")
        .expect("mock connect");
    (actor, handle)
}

#[test]
fn p0_08_gate_g_10ch_1khz_four_consumers_slow_independent_zero_recorder_drop() {
    let tmp = Scratch::new("p08-gate-g");
    let tsdb = Arc::new(Tsdb::with_capacity(65_536));
    let series: Vec<_> = (0..10u32)
        .map(|i| tsdb.create_series(format!("g_hss[{i}]"), Some("hss".to_owned()), None))
        .collect();

    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-f103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = V2Runtime::new(profile, broker);

    let started = runtime
        .runs()
        .start_explicit_run(ExplicitRunStart {
            dir: tmp.path().join("runs"),
            session_id: None,
            firmware_digest: Some("fw-blake3-f103".to_owned()),
            sources: Vec::new(),
            rtt_channels: Vec::new(),
            resolved_plan: None,
            storage_budget: StorageBudget::default(),
            clock: None,
            max_segment_samples: Some(10_000),
            max_retained_segments: None,
        })
        .unwrap();

    // Open 4 independent consumers: 3 fast consumers draining continuously + 1 stalled slow consumer.
    let fast_subs: Vec<_> = (0..3)
        .map(|_| {
            runtime
                .runs()
                .subscribe_active_run(Some(&started.run_id))
                .unwrap()
        })
        .collect();
    let slow_sub = runtime
        .runs()
        .subscribe_active_run(Some(&started.run_id))
        .unwrap();

    // Recording starts after this history, even if channel cursors differ.
    series[0].push(-2, 0.0);
    tsdb.push_native_batch(series.iter().map(|s| (s.as_ref(), [(-1, 0.0)])));

    runtime
        .runs()
        .attach_live_ingest(
            Some(&started.run_id),
            Arc::clone(&tsdb),
            None,
            Some(Duration::from_millis(2)),
        )
        .unwrap();

    let fast_consumers: Vec<_> = fast_subs
        .into_iter()
        .map(|sub| {
            let (progress, received) = mpsc::channel();
            let handle = thread::spawn(move || {
                let mut samples = 0;
                loop {
                    if let Some(batch) = sub.try_recv() {
                        let count = batch.batch.samples.len();
                        samples += count;
                        if progress.send(count).is_err() {
                            break;
                        }
                    } else if sub.is_closed() {
                        break;
                    } else {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                (samples, sub.skipped())
            });
            (handle, received)
        })
        .collect();

    // Feed five 10-sample bursts per round. Each round produces 10 to 50 batches,
    // depending on how the ingestor groups polls, within each fast consumer's 64 slots.
    // Waiting for all three readers between rounds guarantees the stalled queue overflows.
    let samples_per_ch = 2_000;
    let burst = 10;
    let bursts_per_round = 5;
    let samples_per_round = burst * bursts_per_round;
    let feed_result = (0..samples_per_ch / samples_per_round).try_for_each(|round| {
        for chunk_idx in round * bursts_per_round..(round + 1) * bursts_per_round {
            tsdb.push_native_batch(series.iter().enumerate().map(|(ch_idx, s)| {
                let pts = (0..burst).map(move |k| {
                    let n = chunk_idx * burst + k;
                    (n as i64 * 1_000_000, (n + ch_idx) as f64)
                });
                (s.as_ref(), pts)
            }));
        }
        for (idx, (_, progress)) in fast_consumers.iter().enumerate() {
            let mut received = 0;
            while received < samples_per_round * series.len() {
                received += progress
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(|err| (idx, round, err))?;
            }
        }
        Ok(())
    });

    // Stop & drain live ingestor, then seal Run.
    let (summary, run_dir) = runtime
        .runs()
        .stop_explicit_run(Some(&started.run_id))
        .unwrap();
    feed_result.unwrap_or_else(|(idx, round, err)| {
        panic!("fast consumer {idx} did not receive all samples in round {round}: {err}")
    });

    // Fast consumers must have 0 skips; stalled slow consumer must skip independently.
    for (idx, (handle, _)) in fast_consumers.into_iter().enumerate() {
        let (samples, skipped) = handle.join().unwrap();
        assert_eq!(
            samples,
            samples_per_ch * series.len(),
            "fast consumer {idx}"
        );
        assert_eq!(skipped, 0, "fast consumer {idx} must not skip");
    }
    assert!(
        slow_sub.skipped() > 0,
        "stalled slow consumer must skip independently once its bounded queue fills"
    );

    // Recorder & reopened offline run must have ZERO drops and all 20,000 samples intact.
    assert_eq!(summary.total_samples, 20_000);
    assert_eq!(summary.sources.len(), 10);
    for src in &summary.sources {
        assert_eq!(src.samples, 2_000, "source {} count mismatch", src.name);
        assert_eq!(src.recorder_dropped, 0);
        assert_eq!(src.capture_gaps, LossCount::Exact { count: 0 });
    }

    let reopened = OpenedRun::open(&run_dir).unwrap();
    assert_eq!(reopened.summary().total_samples, 20_000);
}

#[test]
fn p0_08_gate_g_p0_latency_baseline_vs_preview_under_10ch_load() {
    let measure_p0 = |handle: &ProbeHandle, iters: usize| -> (u128, u128, u128) {
        let mut samples_us = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t0 = Instant::now();
            handle
                .call_blocking(Priority::P0, |p| {
                    let mut buf = [0u8; 4];
                    p.read_mem(0x2000_0000, &mut buf, AccessWidth::Auto)?;
                    Ok::<_, probe_api::ProbeError>(buf)
                })
                .unwrap()
                .unwrap();
            samples_us.push(t0.elapsed().as_micros());
        }
        samples_us.sort_unstable();
        let p50 = samples_us[iters / 2];
        let p95 = samples_us[(iters * 95) / 100];
        let p99 = samples_us[(iters * 99) / 100];
        (p50, p95, p99)
    };

    // Maintenance baseline: bare ProbeActor without preview broker or live ingestor.
    let (base_actor, base_handle) = spawn_connected_mock();
    let (base_p50, base_p95, base_p99) = measure_p0(&base_handle, 400);
    base_actor.shutdown().unwrap();

    // Preview mode with active 10-channel LiveRunIngestor + broker on the same mock workload.
    let tmp = Scratch::new("p08-latency");
    let (prev_actor, prev_handle) = spawn_connected_mock();
    let tsdb = Arc::new(Tsdb::with_capacity(32_768));
    let series: Vec<_> = (0..10u32)
        .map(|i| tsdb.create_series(format!("g_hss[{i}]"), None, None))
        .collect();
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-f103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = V2Runtime::with_hardware(
        profile,
        broker,
        Arc::new(ProbeHandleExecutor::new(prev_handle.clone(), None)),
    );
    let started = runtime
        .runs()
        .start_explicit_run(ExplicitRunStart {
            dir: tmp.path().join("runs"),
            session_id: None,
            firmware_digest: Some("fw-blake3-f103".to_owned()),
            sources: Vec::new(),
            rtt_channels: Vec::new(),
            resolved_plan: None,
            storage_budget: StorageBudget::default(),
            clock: None,
            max_segment_samples: Some(8_192),
            max_retained_segments: None,
        })
        .unwrap();
    runtime
        .runs()
        .attach_live_ingest(
            Some(&started.run_id),
            Arc::clone(&tsdb),
            None,
            Some(Duration::from_millis(2)),
        )
        .unwrap();

    let stop_feed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let feed_flag = Arc::clone(&stop_feed);
    let feeder = thread::spawn(move || {
        let mut tick = 0i64;
        while !feed_flag.load(std::sync::atomic::Ordering::Relaxed) {
            for s in &series {
                s.push(tick * 1_000_000, tick as f64);
            }
            tick += 1;
            thread::sleep(Duration::from_millis(1));
        }
    });

    let (prev_p50, prev_p95, prev_p99) = measure_p0(&prev_handle, 400);

    stop_feed.store(true, std::sync::atomic::Ordering::Relaxed);
    feeder.join().unwrap();
    let _ = runtime.runs().stop_explicit_run(Some(&started.run_id));
    prev_actor.shutdown().unwrap();

    eprintln!(
        "P0 latency (us): baseline p50={base_p50} p95={base_p95} p99={base_p99} | preview+10ch-ingest p50={prev_p50} p95={prev_p95} p99={prev_p99}"
    );
    // Non-blocking background ingestor must keep P0 P99 well below 5 ms in CI/dev builds.
    assert!(
        prev_p99 < 5_000,
        "preview P0 P99 latency unexpectedly high: {prev_p99} us (baseline {base_p99} us)"
    );
}
