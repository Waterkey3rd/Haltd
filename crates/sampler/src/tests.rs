use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use probe_api::actor::Priority;
use probe_api::{ProbeCapabilities, SampleSourceKind};
use symbols::SymbolDb;
use tsdb::{EventKind, Tsdb};

use crate::{BatchSignal, BindListener, Binding, Mode, RttAuto, Sampler, SamplingConfig};

#[test]
fn apply_batch_handles_disconnected_signals_and_clear() {
    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb.clone());
    let added = sampler
        .timeline_apply_batch(
            true,
            Some(200),
            &[BatchSignal {
                expr: "g_val".to_owned(),
                mode: Mode::Hss,
                group: Some("Motor".to_owned()),
                color: Some("#4dabf7".to_owned()),
                priority: 0,
            }],
        )
        .unwrap();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].mode, Mode::Hss);
    assert_eq!(added[0].actual_mode, "none");
    assert!(added[0].error.is_some());
    assert_eq!(sampler.rate().rate_hz, 200);

    sampler.timeline_apply_batch(true, None, &[]).unwrap();
    assert!(sampler.timeline_list().is_empty());
    assert!(tsdb.list().is_empty());
}

fn minimal_arm_elf() -> Vec<u8> {
    let mut hdr = vec![0u8; 52];
    hdr[0..4].copy_from_slice(b"\x7fELF");
    hdr[4] = 1; // ELFCLASS32
    hdr[5] = 1; // ELFDATA2LSB
    hdr[6] = 1; // EV_CURRENT
    hdr[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    hdr[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
    hdr[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
    hdr[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
    hdr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stats_json_does_not_block_inside_tokio_runtime() {
    let elf_path = std::env::temp_dir().join(format!(
        "haltd-sampler-stats-test-{}.elf",
        std::process::id()
    ));
    std::fs::write(&elf_path, minimal_arm_elf()).expect("write minimal ELF");
    let db = Arc::new(
        SymbolDb::load(
            &elf_path,
            &symbols::LoadOptions {
                cache_dir: None,
                no_cache: true,
            },
        )
        .expect("load minimal ELF"),
    );
    let _ = std::fs::remove_file(&elf_path);

    let actor = probe_api::actor::ProbeActor::spawn(Box::new(probe_mock::MockProbe::new()));
    let handle = actor.handle();
    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb);

    // Binding talks synchronously to the probe actor (just like DAP's dedicated thread).
    tokio::task::spawn_blocking({
        let sampler = sampler.clone();
        let handle = handle.clone();
        let elf_path = elf_path.clone();
        move || {
            let probe = handle
                .call_blocking(Priority::P0, |p| p.info())
                .expect("probe info");
            sampler.bind(Binding {
                handle,
                db,
                device: "STM32F103C8".to_owned(),
                elf: elf_path,
                speed_khz: 4000,
                probe,
                memory: Vec::new(),
                visualizer_files: Vec::new(),
                config: SamplingConfig::default(),
                rtt_config: None,
                rtt_auto: RttAuto::default(),
                workspace: None,
            });
        }
    })
    .await
    .expect("bind join");

    // `stats_json` must run cleanly inline inside a Tokio worker thread without blocking/panicking.
    let stats = tokio::spawn({
        let sampler = sampler.clone();
        async move { sampler.stats_json() }
    })
    .await
    .expect("tokio task join");
    assert!(stats["queues"].is_array());
    assert!(stats["calls"].is_null());

    tokio::task::spawn_blocking(move || {
        sampler.unbind();
        let _ = actor.shutdown();
    })
    .await
    .expect("unbind join");
}

fn compile_test_elf(tag: &str, c_source: &str) -> Option<(PathBuf, PathBuf, Arc<SymbolDb>)> {
    let dir = std::env::temp_dir().join(format!("haltd-sampler-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("fw.c");
    let elf = dir.join("fw.elf");
    std::fs::write(&src, c_source).unwrap();
    let compiled = std::process::Command::new("arm-none-eabi-gcc")
        .args([
            "-mcpu=cortex-m4",
            "-mthumb",
            "-O0",
            "-g",
            "-gdwarf-5",
            "-nostdlib",
            "-Wl,-e,entry",
            "-Wl,-Ttext=0x08000000",
            "-Wl,-Tdata=0x20000000",
        ])
        .arg(&src)
        .arg("-o")
        .arg(&elf)
        .status()
        .is_ok_and(|s| s.success());
    if !compiled {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let db = Arc::new(
        SymbolDb::load(
            &elf,
            &symbols::LoadOptions {
                cache_dir: None,
                no_cache: true,
            },
        )
        .expect("load compiled ELF"),
    );
    Some((dir, elf, db))
}

#[test]
fn probe_disconnect_emits_event_stops_tasks_notifies_listener_and_preserves_tsdb() {
    struct RecordingListener {
        disconnected: Mutex<Option<String>>,
    }
    impl BindListener for RecordingListener {
        fn bound(self: Arc<Self>, _binding: &Binding, _caps: &probe_api::ProbeCapabilities) {}
        fn unbound(self: Arc<Self>) {}
        fn disconnected(self: Arc<Self>, reason: &str) {
            *self.disconnected.lock().unwrap() = Some(reason.to_owned());
        }
    }

    let Some((dir, elf, db)) = compile_test_elf("disc", "int g_val = 42;\nvoid entry(void) {}\n")
    else {
        return;
    };

    let mut mock = probe_mock::MockProbe::new();
    mock.add_region(0x2000_0000, 42u32.to_le_bytes().to_vec());
    let inject_disconnect = mock.mock_disconnect_handle();
    let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    let probe = handle
        .call_blocking(Priority::P0, |p| p.info())
        .expect("probe info");

    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb.clone());
    let listener = Arc::new(RecordingListener {
        disconnected: Mutex::new(None),
    });
    sampler.add_listener(listener.clone());
    let binding = Binding {
        handle,
        db,
        device: "STM32F103C8".to_owned(),
        elf,
        speed_khz: 4000,
        probe,
        memory: vec![(0x2000_0000, 0x2000_1000, true)],
        visualizer_files: Vec::new(),
        config: SamplingConfig {
            hss_period_us: 10_000, // 100 Hz
            watch_rate_hz: 5,
        },
        rtt_config: None,
        rtt_auto: RttAuto::default(),
        workspace: None,
    };
    sampler.bind(binding.clone());
    let added = sampler
        .timeline_apply_batch(
            true,
            None,
            &[BatchSignal {
                expr: "g_val".to_owned(),
                mode: Mode::Poll,
                group: None,
                color: None,
                priority: 0,
            }],
        )
        .expect("add g_val");
    let series_id = added[0].series_id;

    // Wait until at least one sample arrives in Tsdb.
    let started = std::time::Instant::now();
    while tsdb.get(series_id).map_or(0, |s| s.total()) < 2
        && started.elapsed() < Duration::from_secs(2)
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    let samples_before = tsdb.get(series_id).unwrap().total();
    assert!(samples_before >= 2, "expected initial samples in Tsdb");

    // Trigger simulated probe disconnect while polling.
    inject_disconnect.store(true, Ordering::SeqCst);

    let wait = std::time::Instant::now();
    while (sampler.bound_symbols().is_some() || listener.disconnected.lock().unwrap().is_none())
        && wait.elapsed() < Duration::from_secs(2)
    {
        std::thread::sleep(Duration::from_millis(15));
    }

    assert!(sampler.bound_symbols().is_none(), "expected bound cleared");
    assert!(
        listener.disconnected.lock().unwrap().is_some(),
        "expected disconnected callback"
    );
    assert!(
        tsdb.events_since(0)
            .iter()
            .any(|e| e.kind == EventKind::Disconnected),
        "expected EventKind::Disconnected in Tsdb"
    );
    assert!(
        tsdb.get(series_id).unwrap().total() >= samples_before,
        "existing Tsdb samples must be preserved on disconnect"
    );

    let limit = std::time::Instant::now();
    while !sampler.take_recovery() {
        assert!(limit.elapsed() < Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!sampler.take_recovery());
    inject_disconnect.store(false, Ordering::SeqCst);
    sampler.bind(binding);
    sampler.handle_probe_disconnected(1, "stale disconnect".into());
    assert!(sampler.bound_symbols().is_some());
    assert!(!sampler.take_recovery());
    sampler.unbind();

    let _ = actor.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn poll_only_probe_falls_back_in_auto_clamps_max_hz_and_rejects_explicit_hss() {
    let Some((dir, elf, db)) = compile_test_elf(
        "poll-only",
        "int g_val = 42;\nint g_hss = 99;\nvoid entry(void) {}\n",
    ) else {
        return;
    };

    let mut mock = probe_mock::MockProbe::new();
    mock.set_capabilities(ProbeCapabilities {
        supports_hw_sampler: false,
        max_sample_rate_hz: 60,
        ..ProbeCapabilities::default()
    });
    let mut ram = vec![0u8; 8];
    ram[0..4].copy_from_slice(&42u32.to_le_bytes());
    ram[4..8].copy_from_slice(&99u32.to_le_bytes());
    mock.add_region(0x2000_0000, ram);

    let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    let probe = handle
        .call_blocking(Priority::P0, |p| p.info())
        .expect("probe info");

    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb.clone());
    sampler.bind(Binding {
        handle,
        db,
        device: "STM32F407VG".to_owned(),
        elf,
        speed_khz: 4000,
        probe,
        memory: vec![(0x2000_0000, 0x2000_1000, true)],
        visualizer_files: Vec::new(),
        config: SamplingConfig::default(), // 1000 us -> must clamp to 60 Hz
        rtt_config: None,
        rtt_auto: RttAuto::default(),
        workspace: None,
    });

    let rate = sampler.rate();
    let target = sampler.capture_target().unwrap();
    assert_eq!(target.caps.max_blocks, 0);
    assert_eq!(target.caps.max_freq_hz, 60);
    assert_eq!(rate.max_hz, 60);
    assert_eq!(rate.rate_hz, 60);
    assert!(sampler.set_rate(100).is_err());
    let updated = sampler.set_rate(50).expect("set 50 Hz");
    assert_eq!(updated.rate_hz, 50);
    assert_eq!(updated.max_hz, 60);

    let auto_added = sampler
        .timeline_apply_batch(
            true,
            None,
            &[BatchSignal {
                expr: "g_val".to_owned(),
                mode: Mode::Auto,
                group: None,
                color: None,
                priority: 0,
            }],
        )
        .expect("add g_val");
    assert_eq!(auto_added[0].actual_mode, "poll");
    assert_eq!(auto_added[0].rate_hz, 50.0);
    assert!(auto_added[0].error.is_none());

    let hss_added = sampler
        .timeline_apply_batch(
            false,
            None,
            &[BatchSignal {
                expr: "g_hss".to_owned(),
                mode: Mode::Hss,
                group: None,
                color: None,
                priority: 0,
            }],
        )
        .expect("add g_hss");
    let hss_status = hss_added
        .iter()
        .find(|s| s.root == "g_hss")
        .expect("g_hss status");
    assert_eq!(hss_status.actual_mode, "none");
    assert_eq!(
        hss_status.error.as_deref(),
        Some("hardware sampling is not supported by this probe")
    );

    let started = std::time::Instant::now();
    let series_id = auto_added[0].series_id;
    while tsdb.get(series_id).map_or(0, |s| s.total()) == 0
        && started.elapsed() < Duration::from_secs(2)
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    let chunk = tsdb.get(series_id).unwrap().read_since(0, 8);
    assert!(!chunk.v.is_empty());
    assert_eq!(chunk.v[0], 42.0);

    sampler.unbind();
    let _ = actor.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_timed_stream_anchors_timestamps_writes_tsdb_and_counts_dropped_frames() {
    let Some((dir, elf, db)) =
        compile_test_elf("probe-timed", "int g_val = 42;\nvoid entry(void) {}\n")
    else {
        return;
    };

    let mut mock = probe_mock::MockProbe::new();
    mock.set_sample_source_kind(SampleSourceKind::ProbeTimed);
    mock.set_capabilities(ProbeCapabilities {
        supports_hw_sampler: true,
        max_sample_rate_hz: 10_000,
        ..ProbeCapabilities::default()
    });
    mock.add_region(0x2000_0000, 42u32.to_le_bytes().to_vec());
    mock.queue_timed_frame(1_000, 100i32.to_le_bytes().to_vec());
    mock.queue_timed_frame(2_000, 200i32.to_le_bytes().to_vec());
    mock.queue_timed_frame(10_000, 300i32.to_le_bytes().to_vec());
    mock.queue_timed_dropped(5);

    let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    let probe = handle
        .call_blocking(Priority::P0, |p| p.info())
        .expect("probe info");

    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb.clone());
    sampler.bind(Binding {
        handle,
        db,
        device: "STM32F407VG".to_owned(),
        elf,
        speed_khz: 4000,
        probe,
        memory: vec![(0x2000_0000, 0x2000_1000, true)],
        visualizer_files: Vec::new(),
        config: SamplingConfig::default(),
        rtt_config: None,
        rtt_auto: RttAuto::default(),
        workspace: None,
    });

    let added = sampler
        .timeline_apply_batch(
            true,
            None,
            &[BatchSignal {
                expr: "g_val".to_owned(),
                mode: Mode::Auto,
                group: None,
                color: None,
                priority: 0,
            }],
        )
        .expect("add g_val");
    assert_eq!(added[0].actual_mode, "probe-timed");
    assert_eq!(added[0].rate_hz, 1000.0);
    assert_eq!(sampler.rate().max_hz, 10_000);
    let status = sampler.status_json();
    assert_eq!(status["hss"]["kind"], "probe-timed");
    assert_eq!(status["hssRunning"], true);

    let series_id = added[0].series_id;
    let started = std::time::Instant::now();
    while tsdb.get(series_id).map_or(0, |s| s.total()) < 3
        && started.elapsed() < Duration::from_secs(2)
    {
        std::thread::sleep(Duration::from_millis(10));
    }

    let chunk = tsdb.get(series_id).unwrap().read_since(0, 16);
    assert_eq!(chunk.v, vec![100.0, 200.0, 300.0]);
    assert_eq!(chunk.t[1] - chunk.t[0], 1_000_000);
    assert_eq!(chunk.t[2] - chunk.t[1], 8_000_000);

    let stats = sampler.stats_json();
    assert_eq!(stats["hss"]["records"], 3);
    assert_eq!(stats["hss"]["lost"], 5);

    sampler.unbind();
    let _ = actor.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unbind_cannot_forget_a_failed_hardware_stop_on_retry() {
    let Some((dir, elf, db)) =
        compile_test_elf("stop-failure", "int g_val = 42;\nvoid entry(void) {}\n")
    else {
        return;
    };
    let mut mock = probe_mock::MockProbe::new();
    mock.set_capabilities(ProbeCapabilities {
        supports_hw_sampler: false,
        ..Default::default()
    });
    let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    let probe = handle
        .call_blocking(Priority::P0, |p| p.info())
        .expect("probe info");

    let tsdb = Arc::new(Tsdb::default());
    let sampler = Sampler::new(tsdb.clone());
    sampler.bind(Binding {
        handle,
        db,
        device: "STM32F407VG".to_owned(),
        elf,
        speed_khz: 4000,
        probe,
        memory: vec![(0x2000_0000, 0x2000_1000, true)],
        visualizer_files: Vec::new(),
        config: SamplingConfig::default(),
        rtt_config: None,
        rtt_auto: RttAuto::default(),
        workspace: None,
    });

    // The previously advertised hardware sampler disappeared before STOP.
    sampler.state.lock().unwrap().hss_running = true;
    for _ in 0..2 {
        assert!(matches!(
            sampler.try_unbind(),
            Err(probe_api::ProbeError::NotConnected)
        ));
        assert!(sampler.bound().is_some());
        assert!(sampler.state.lock().unwrap().hss_running);
    }
    let _ = actor.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
