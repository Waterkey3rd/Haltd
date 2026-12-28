//! P0-08 (M2b) Gate G & legacy read-only migration / rollback integration tests:
//! - Live 10-channel x 1 kHz streaming through `Tsdb` -> `LiveRunIngestor` -> `RunEngine`
//!   with 4 concurrent consumers (3 fast + 1 stalled slow consumer): 0 recorder drops,
//!   0 capture gaps, 3 fast consumers 0 skips, 1 slow consumer skips independently.
//! - P0 P99 probe-actor latency comparison: maintenance baseline vs preview broker +
//!   active 10-channel live ingestor.
//! - Legacy 0.10.1 `.haltd/` workspace + unindexed HLREC v2 recording read-only
//!   migration inspection, `.haltd-preview/` isolation, and rollback reopen with
//!   0.10.1 `tsdb::ReplayStore` (byte-identical `blake3` on all legacy files).

mod p0_05_common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use haltd_run::{hash_file_blake3, LossCount, OpenedRun, StorageBudget};
use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::AccessWidth;
use probe_mock::MockProbe;
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::{Channel, LaunchProfile};
use server::preview::{ExplicitRunStart, PreviewRuntime, ProbeHandleExecutor};
use tsdb::{Recorder, ReplayStore, Tsdb};

use p0_05_common::{http_rpc, Scratch};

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

fn snapshot_tree_blake3(root: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, hash_file_blake3(&path).unwrap());
            }
        }
    }
    let mut map = BTreeMap::new();
    if root.is_dir() {
        walk(root, root, &mut map);
    }
    map
}

#[test]
fn p0_08_gate_g_10ch_1khz_four_consumers_slow_independent_zero_recorder_drop() {
    let tmp = Scratch::new("p08-gate-g");
    let tsdb = Arc::new(Tsdb::with_capacity(65_536));
    let series: Vec<_> = (0..10u32)
        .map(|i| tsdb.create_series(format!("g_hss[{i}]"), Some("hss".to_owned()), None))
        .collect();

    let profile = LaunchProfile::for_channel(Channel::Preview, &tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-f103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::new(profile, broker);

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

    runtime
        .runs()
        .attach_live_ingest(
            Some(&started.run_id),
            Arc::clone(&tsdb),
            None,
            Some(Duration::from_millis(2)),
        )
        .unwrap();

    let fast_handles: Vec<_> = fast_subs
        .into_iter()
        .map(|sub| {
            thread::spawn(move || {
                let mut batches = 0u64;
                loop {
                    if sub.try_recv().is_some() {
                        batches += 1;
                    } else if sub.is_closed() {
                        while sub.try_recv().is_some() {
                            batches += 1;
                        }
                        break;
                    } else {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                (batches, sub.skipped())
            })
        })
        .collect();

    // Feed 10 channels x 2,000 samples (20,000 total) in 200 bursts of 10 samples (simulating 10 ms @ 1 kHz).
    let samples_per_ch = 2_000usize;
    let burst = 10usize;
    for chunk_idx in 0..(samples_per_ch / burst) {
        let base_t = (chunk_idx * burst) as i64 * 1_000_000;
        for (ch_idx, s) in series.iter().enumerate() {
            let pts = (0..burst).map(|k| {
                let n = chunk_idx * burst + k;
                (base_t + (k as i64) * 1_000_000, (n + ch_idx) as f64)
            });
            s.push_all(pts);
        }
        // Small cadence yield so LiveRunIngestor produces >64 batches (exercising slow-consumer overflow).
        if chunk_idx % 5 == 0 {
            thread::sleep(Duration::from_millis(3));
        }
    }

    // Stop & drain live ingestor, then seal Run.
    let (summary, run_dir) = runtime
        .runs()
        .stop_explicit_run(Some(&started.run_id))
        .unwrap();

    // Fast consumers must have 0 skips; stalled slow consumer must skip independently.
    for (idx, h) in fast_handles.into_iter().enumerate() {
        let (batches, skipped) = h.join().unwrap();
        assert!(batches > 0, "fast consumer {idx} received no batches");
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
    let profile = LaunchProfile::for_channel(Channel::Preview, &tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-f103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::with_hardware(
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

#[test]
fn p0_08_legacy_project_readonly_migration_and_stable_rollback_roundtrip() {
    let tmp = Scratch::new("p08-migration");
    let workspace = tmp.path().join("legacy_ws");
    let legacy_dir = workspace.join(".haltd");
    let saved_dir = legacy_dir.join("recordings").join("saved");
    fs::create_dir_all(&saved_dir).unwrap();

    // Populate a realistic 0.10.1 legacy project (with missing ELF and unindexed HLREC v2 file).
    fs::write(
        legacy_dir.join("project.yaml"),
        "target:\n  device: STM32F103C8\n  elf: build/missing_app.elf\n  interface: SWD\n  speed: 4000\n",
    )
    .unwrap();
    fs::write(
        legacy_dir.join("local.yaml"),
        "target:\n  serial: 602710142\n",
    )
    .unwrap();

    // Create a genuine 0.10.1 HLREC v2 recording via tsdb::Recorder, then remove its .hlidx
    // to prove preview read-only inspection NEVER writes .hlidx into `.haltd/`.
    let legacy_hlrec = saved_dir.join("legacy.hlrec");
    {
        let tsdb = Arc::new(Tsdb::with_capacity(1024));
        let s = tsdb.create_series("iq".to_owned(), None, None);
        let rec = Recorder::start(Arc::clone(&tsdb), &legacy_hlrec).unwrap();
        s.push_all([(1_000_000, 1.25), (2_000_000, 2.50), (3_000_000, 3.75)]);
        thread::sleep(Duration::from_millis(30));
        rec.stop().unwrap();
    }
    let legacy_hlidx = legacy_hlrec.with_extension("hlidx");
    if legacy_hlidx.is_file() {
        fs::remove_file(&legacy_hlidx).unwrap();
    }
    let before_hashes = snapshot_tree_blake3(&legacy_dir);
    assert!(before_hashes.contains_key("project.yaml"));
    assert!(before_hashes.contains_key("recordings/saved/legacy.hlrec"));
    assert!(!legacy_hlidx.exists());

    // Start preview daemon and inspect legacy workspace read-only via HTTP RPC.
    let (actor, probe_handle) = spawn_connected_mock();
    let profile = LaunchProfile::for_channel(Channel::Preview, &tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "unattached"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::with_hardware(
        profile,
        broker,
        Arc::new(ProbeHandleExecutor::new(probe_handle, None)),
    );
    let daemon = start_embedded_daemon(0, 0, Some(Arc::clone(&runtime))).unwrap();

    let report = http_rpc(
        daemon.http_port(),
        "preview.migration.inspect",
        json!({"workspace": workspace.to_string_lossy()}),
    )["result"]
        .clone();
    assert_eq!(report["legacyDirPresent"], json!(true), "{report}");
    assert_eq!(report["stableFilesUntouched"], json!(true));
    assert_eq!(report["previewWriteDir"], json!(".haltd-preview"));
    assert_eq!(report["device"], json!("STM32F103C8"));
    assert_eq!(report["elfExists"], json!(false));
    assert_eq!(report["legacyRecordings"][0]["format"], json!("HLREC v2"));
    assert_eq!(report["legacyRecordings"][0]["hasIndex"], json!(false));
    assert!(report["cannotFabricate"].as_array().unwrap().len() >= 4);
    assert!(report["missingResources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["kind"] == "missingElf"));
    assert!(report["missingResources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["kind"] == "missingIndex"));

    // Run preview explicit Run inside `.haltd-preview/runs/` (never `.haltd/`).
    let started = http_rpc(
        daemon.http_port(),
        "preview.run.start",
        json!({
            "workspace": workspace.to_string_lossy(),
            "sources": [{"id": 1, "name": "iq", "unit": "A"}],
        }),
    )["result"]
        .clone();
    let run_id = started["runId"].as_str().unwrap().to_owned();
    assert!(started["dir"].as_str().unwrap().contains(".haltd-preview"));
    let _ = http_rpc(
        daemon.http_port(),
        "preview.run.append",
        json!({
            "runId": run_id,
            "sourceId": 1,
            "samples": [{"sourceSeq": 1, "hostCaptureNs": 10_000_000, "value": 5.0}],
        }),
    );
    let _ = http_rpc(
        daemon.http_port(),
        "preview.run.stop",
        json!({"runId": run_id}),
    );
    daemon.shutdown();
    actor.shutdown().unwrap();

    // Gate B + rollback check: `.haltd/` is 100% byte-identical and no `.hlidx` was written!
    assert!(!legacy_hlidx.exists());
    let after_hashes = snapshot_tree_blake3(&legacy_dir);
    assert_eq!(after_hashes, before_hashes);

    // Rollback verification: 0.10.1 ReplayStore opens a copy of the untouched legacy HLREC v2 file cleanly.
    let rollback_copy = tmp.path().join("rollback.hlrec");
    fs::copy(&legacy_hlrec, &rollback_copy).unwrap();
    let store = ReplayStore::open(&rollback_copy).unwrap();
    assert_eq!(store.total_samples(), 3);
}
