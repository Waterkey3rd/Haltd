//! P0-05 three-line integration tests for Acceptance Gates A and B:
//! - Gate A: Offline bundled launch coalescing over real localhost `/api/identity`
//!   handshake, explicit `haltd.path` preservation, and boardless offline Run viewing.
//! - Gate B: Busy Stable daemon coexistence with Preview (zero kills, zero mutation of
//!   `.haltd/` project/recordings, wrong-service & busy-incompatible protection, rollback,
//!   and preview backend gating).

mod p0_05_common;

use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use haltd_run::{
    Batch, RunConfig, RunEngine, SamplePoint, SampleValue, SourceDesc, SourceId, TimeQuality,
};
use probe_api::ProbeKind;
use serde_json::json;
use server::daemon::{start_embedded_daemon, RunningDaemon};
use server::launch::{
    expected_daemon_for_profile, probe_http_identity, resolve_backend_path, BusyReason, Channel,
    DaemonActivity, DaemonIdentity, ExpectedDaemon, HandshakeProbe, LaunchBackend,
    LaunchCoordinator, LaunchEntry, LaunchOutcome, LaunchPolicy, LaunchProfile, PathOrigin,
    PlatformKind, ResolvedExecutable, LAUNCH_PROTOCOL_VERSION,
};
use server::preview::{preview_backend_supported, preview_opened_probe_supported, PreviewRuntime};

use p0_05_common::{http_rpc, Scratch};

/// Real-HTTP-handshake launcher that spawns an in-process embedded preview daemon
/// on demand so concurrency, lockfiles, and real TCP `/api/identity` are exercised
/// without leaking OS background processes.
struct EmbeddedPreviewLauncher {
    cache_root: std::path::PathBuf,
    spawns: AtomicUsize,
    daemon: Mutex<Option<RunningDaemon>>,
}

impl EmbeddedPreviewLauncher {
    fn new(cache_root: std::path::PathBuf) -> Arc<Self> {
        Arc::new(Self {
            cache_root,
            spawns: AtomicUsize::new(0),
            daemon: Mutex::new(None),
        })
    }

    fn spawn_count(&self) -> usize {
        self.spawns.load(Ordering::SeqCst)
    }

    fn shutdown(&self) {
        if let Some(d) = self.daemon.lock().unwrap().take() {
            d.shutdown();
        }
    }
}

impl LaunchBackend for EmbeddedPreviewLauncher {
    fn probe(&self, profile: &LaunchProfile) -> HandshakeProbe {
        probe_http_identity(profile.http_port, Duration::from_millis(200))
    }

    fn spawn(&self, profile: &LaunchProfile, _exe: &ResolvedExecutable) -> io::Result<()> {
        self.spawns.fetch_add(1, Ordering::SeqCst);
        let mut p = LaunchProfile::for_channel(Channel::Preview, &self.cache_root);
        p.http_port = profile.http_port;
        p.dap_port = profile.dap_port;
        let runtime = PreviewRuntime::default_for_profile(p, None)
            .map_err(|e| io::Error::other(e.to_string()))?;
        let started = start_embedded_daemon(profile.http_port, profile.dap_port, Some(runtime))?;
        *self.daemon.lock().unwrap() = Some(started);
        Ok(())
    }
}

fn allocate_two_free_ports() -> (u16, u16) {
    let a = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let b = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    (
        a.local_addr().unwrap().port(),
        b.local_addr().unwrap().port(),
    )
}

#[test]
fn gate_a_offline_bundled_coalesced_launch_handshake_and_boardless_history_view() {
    let tmp = Scratch::new("gate-a");
    let cache_root = tmp.path().join("cache");
    let (http_port, dap_port) = allocate_two_free_ports();

    let mut profile = LaunchProfile::for_channel(Channel::Preview, &cache_root);
    profile.http_port = http_port;
    profile.dap_port = dap_port;

    // 1. Offline bundled path resolution (no PATH required) + explicit path preserved.
    let bundled = resolve_backend_path(
        PlatformKind::Linux,
        None,
        "/opt/vscode-preview/ext",
        None,
        |p| p == "/opt/vscode-preview/ext/bin/haltd",
    );
    assert_eq!(bundled.origin, PathOrigin::Bundled);
    assert!(bundled.exists);

    let explicit = resolve_backend_path(
        PlatformKind::Windows,
        Some(r"C:\custom\haltd.exe"),
        r"C:\ext",
        Some(r"C:\Users\dev"),
        |p| p == r"C:\ext\bin\haltd.exe",
    );
    assert_eq!(explicit.origin, PathOrigin::Explicit);
    assert_eq!(explicit.path, r"C:\custom\haltd.exe");
    assert!(!explicit.exists);

    // 2. Concurrent F5 + Timeline launches coalesce behind real disk daemon.lock
    //    and complete real HTTP GET /api/identity handshake -> strictly 1 spawn, 7 reuses.
    let launcher = EmbeddedPreviewLauncher::new(cache_root);
    let policy = LaunchPolicy {
        lock_timeout: Duration::from_secs(5),
        ready_timeout: Duration::from_secs(5),
        poll_interval: Duration::from_millis(10),
    };
    let expected = expected_daemon_for_profile(&profile);
    let coord = Arc::new(LaunchCoordinator::new(Arc::clone(&launcher), policy));
    let gate = Arc::new(Barrier::new(8));

    let outcomes: Vec<LaunchOutcome> = thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let c = Arc::clone(&coord);
                let g = Arc::clone(&gate);
                let prof = profile.clone();
                let exp = expected.clone();
                let exe = bundled.clone();
                let entry = if i % 2 == 0 {
                    LaunchEntry::Dap
                } else {
                    LaunchEntry::Timeline
                };
                scope.spawn(move || {
                    g.wait();
                    c.ensure_launched(entry, &prof, &exp, &exe)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert_eq!(launcher.spawn_count(), 1);
    let started = outcomes
        .iter()
        .filter(|o| matches!(o, LaunchOutcome::Started { identity, .. } if identity.channel == Channel::Preview && identity.ready))
        .count();
    let reused = outcomes
        .iter()
        .filter(|o| matches!(o, LaunchOutcome::Reused { identity, .. } if identity.channel == Channel::Preview && identity.ready))
        .count();
    assert_eq!((started, reused), (1, 7));
    assert!(!profile.lock_file.exists());

    // 3. Boardless offline viewing over real HTTP /api/rpc without any probe attached.
    let offline_dir = tmp.path().join("sealed-history");
    let engine = RunEngine::create(RunConfig::new(&offline_dir), None).unwrap();
    engine
        .register_source(SourceDesc {
            id: SourceId(1),
            name: "iq_a".to_owned(),
            unit: Some("A".to_owned()),
            schema_rev: 1,
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();
    engine
        .append_batch(Batch {
            source_id: SourceId(1),
            schema_rev: 1,
            samples: vec![
                SamplePoint {
                    source_seq: 1,
                    host_capture_ns: 1_000_000,
                    raw_tick: None,
                    value: SampleValue::Value(1.25),
                },
                SamplePoint {
                    source_seq: 2,
                    host_capture_ns: 2_000_000,
                    raw_tick: None,
                    value: SampleValue::Value(0.0),
                },
            ],
        })
        .unwrap();
    let expected_summary = engine.seal().unwrap();

    let summary_reply = http_rpc(
        http_port,
        "preview.run.summary",
        json!({"dir": offline_dir.to_string_lossy()}),
    );
    assert_eq!(
        summary_reply["result"]["runId"],
        json!(expected_summary.run_id)
    );
    assert_eq!(summary_reply["result"]["totalSamples"], json!(2));

    let opened = http_rpc(
        http_port,
        "preview.view.open",
        json!({"dir": offline_dir.to_string_lossy()}),
    );
    let view_id = opened["result"]["viewId"].as_u64().expect("viewId");
    assert_eq!(opened["result"]["source"], json!("offline"));

    let snap = http_rpc(
        http_port,
        "preview.view.snapshot",
        json!({"viewId": view_id}),
    );
    assert_eq!(snap["result"]["runId"], json!(expected_summary.run_id));
    assert_eq!(
        snap["result"]["batches"][0]["samples"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        snap["result"]["batches"][0]["samples"][1]["value"],
        json!(0.0)
    );

    launcher.shutdown();
}

/// Tiny one-shot / multi-request raw TCP responder for simulating a wrong service
/// or an older busy daemon on a real localhost port.
struct MockHttpResponder {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHttpResponder {
    fn start(response_bytes: Vec<u8>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let mut req_buf = [0u8; 512];
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(&response_bytes);
                let _ = stream.flush();
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockHttpResponder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn gate_b_stable_preview_coexistence_preserves_workspace_and_refuses_kills() {
    let tmp = Scratch::new("gate-b");
    let cache_root = tmp.path().join("cache");
    let workspace = tmp.path().join("workspace");
    let stable_dir = workspace.join(".haltd");
    let stable_rec_dir = stable_dir.join("recordings");
    fs::create_dir_all(&stable_rec_dir).unwrap();

    // Existing stable project files whose bytes must never be modified by preview.
    let project_yaml_path = stable_dir.join("project.yaml");
    let project_yaml_bytes = b"target:\n  device: STM32H723VG\n  elf: build/app.elf\n".to_vec();
    fs::write(&project_yaml_path, &project_yaml_bytes).unwrap();
    let stable_rec_path = stable_rec_dir.join("baseline.hlrec");
    let stable_rec_bytes = b"HLREC-STABLE-BASELINE-BYTES-UNCHANGED".to_vec();
    fs::write(&stable_rec_path, &stable_rec_bytes).unwrap();

    // 1. Static profile isolation check: zero shared resources.
    let stable_profile = LaunchProfile::for_channel(Channel::Stable, &cache_root);
    let preview_profile = LaunchProfile::for_channel(Channel::Preview, &cache_root);
    assert!(stable_profile.conflicts_with(&preview_profile).is_empty());

    // 2. Start a real Stable daemon alongside a real Preview daemon.
    let stable_daemon = start_embedded_daemon(0, 0, None).unwrap();
    let preview_runtime =
        PreviewRuntime::default_for_profile(preview_profile.clone(), None).unwrap();
    let preview_daemon = start_embedded_daemon(0, 0, Some(preview_runtime)).unwrap();

    // Verify both respond with distinct isolated identities over real HTTP /api/identity.
    let stable_id = probe_http_identity(stable_daemon.http_port(), Duration::from_millis(500));
    let status = http_rpc(preview_daemon.http_port(), "preview.status", json!({}));
    let mut expected = vec!["jlink", "probe-rs"];
    if cfg!(feature = "xrdap") {
        expected.push("xrdap");
    }
    assert_eq!(status["result"]["supportedBackends"], json!(expected));

    let preset_path = stable_dir.join("timeline-presets.json");
    let append = |port, expr| {
        http_rpc(
            port,
            "timeline.presets.appendSignals",
            json!({"workspace": workspace, "exprs": [expr]}),
        )
    };
    let stable_preset = append(stable_daemon.http_port(), "stable_signal");
    assert_eq!(
        stable_preset["result"]["file"]["presets"][0]["signals"][0]["mode"],
        "hss"
    );
    let stable_bytes = fs::read(&preset_path).unwrap();
    let draft = append(preview_daemon.http_port(), "preview_signal");
    assert_eq!(
        draft["result"]["file"]["presets"][0]["signals"][0]["mode"],
        "auto"
    );
    assert!(workspace
        .join(".haltd-preview/timeline-presets.json")
        .is_file());
    assert_eq!(fs::read(&preset_path).unwrap(), stable_bytes);

    let preview_id = probe_http_identity(preview_daemon.http_port(), Duration::from_millis(500));
    assert!(matches!(
        stable_id,
        HandshakeProbe::Identity(ref id) if id.channel == Channel::Stable && id.ready
    ));
    assert!(matches!(
        preview_id,
        HandshakeProbe::Identity(ref id) if id.channel == Channel::Preview && id.ready
    ));

    // 3. Preview starts and stops an explicit Run inside `workspace`: writes strictly to
    //    `.haltd-preview/runs/...` and never modifies `.haltd/project.yaml` or `.haltd/recordings/`.
    let started = http_rpc(
        preview_daemon.http_port(),
        "preview.run.start",
        json!({
            "workspace": workspace.to_string_lossy(),
            "sources": [{"id": 1, "name": "vbus", "unit": "V"}],
        }),
    );
    let run_dir = started["result"]["dir"].as_str().expect("run dir");
    assert!(
        run_dir.contains(".haltd-preview"),
        "preview run must write inside .haltd-preview, got {run_dir}"
    );
    let history = || {
        http_rpc(
            preview_daemon.http_port(),
            "preview.run.list",
            json!({"workspace":workspace}),
        )["result"]["runs"]
            .clone()
    };
    assert_eq!(history(), json!([]));
    let stopped = http_rpc(preview_daemon.http_port(), "preview.run.stop", json!({}));
    let listed = history();
    assert_eq!(listed[0]["dir"], run_dir);
    assert_eq!(listed[0]["runId"], started["result"]["runId"]);
    assert_eq!(stopped["result"]["keepalive"], json!(false));

    assert_eq!(fs::read(&project_yaml_path).unwrap(), project_yaml_bytes);
    assert_eq!(fs::read(&stable_rec_path).unwrap(), stable_rec_bytes);

    // 4. Wrong service occupying a port is rejected via real TCP handshake (0 spawns, 0 kills).
    let wrong_srv = MockHttpResponder::start(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot haltd"
            .to_vec(),
    );
    let mut wrong_profile = preview_profile.clone();
    wrong_profile.http_port = wrong_srv.port;
    let launcher = EmbeddedPreviewLauncher::new(cache_root.clone());
    let coord = LaunchCoordinator::new(
        Arc::clone(&launcher),
        LaunchPolicy {
            lock_timeout: Duration::from_millis(300),
            ready_timeout: Duration::from_millis(300),
            poll_interval: Duration::from_millis(10),
        },
    );
    let dummy_exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/ext/bin/haltd".to_owned(),
        origin: PathOrigin::Bundled,
        exists: true,
    };
    let wrong_out = coord.ensure_launched(
        LaunchEntry::Timeline,
        &wrong_profile,
        &expected_daemon_for_profile(&wrong_profile),
        &dummy_exe,
    );
    assert!(matches!(wrong_out, LaunchOutcome::WrongService { .. }));
    assert_eq!(launcher.spawn_count(), 0);

    // 5. Busy incompatible daemon on a port returns BusyConflict (0 spawns, 0 kills).
    let busy_body = serde_json::to_vec(&DaemonIdentity {
        product: "haltd".to_owned(),
        channel: Channel::Preview,
        version: "0.9.9".to_owned(),
        protocol_version: LAUNCH_PROTOCOL_VERSION,
        build_id: "old".to_owned(),
        pid: 44444,
        http_port: 0,
        dap_port: 0,
        ready: true,
        activity: DaemonActivity {
            active_debug_session: false,
            active_recording: true,
            flashing: true,
            flushing_disk: false,
        },
    })
    .unwrap();
    let mut busy_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        busy_body.len()
    )
    .into_bytes();
    busy_resp.extend_from_slice(&busy_body);
    let busy_srv = MockHttpResponder::start(busy_resp);
    let mut busy_profile = preview_profile.clone();
    busy_profile.http_port = busy_srv.port;
    let busy_out = coord.ensure_launched(
        LaunchEntry::Dap,
        &busy_profile,
        &ExpectedDaemon {
            channel: Channel::Preview,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol_version: LAUNCH_PROTOCOL_VERSION,
            build_id: Some(server::BUILD_ID.to_owned()),
            http_port: busy_srv.port,
            dap_port: busy_profile.dap_port,
        },
        &dummy_exe,
    );
    assert!(matches!(
        busy_out,
        LaunchOutcome::BusyConflict { ref reasons, .. }
            if reasons == &[BusyReason::Recording, BusyReason::Flashing]
    ));
    assert_eq!(launcher.spawn_count(), 0);

    // 6. Preview exits cleanly while Stable daemon continues working unaffected (rollback).
    preview_daemon.shutdown();
    let stable_status = http_rpc(stable_daemon.http_port(), "session.status", json!({}));
    assert_eq!(stable_status["result"]["connected"], json!(false));
    stable_daemon.shutdown();
}

#[test]
fn explicit_and_discovered_preview_probes_share_admission() {
    for (kind, allowed) in [
        (ProbeKind::JLink, true),
        (ProbeKind::ProbeRs, true),
        (ProbeKind::XrDap, cfg!(feature = "xrdap")),
        (ProbeKind::Mock, false),
    ] {
        assert_eq!(preview_backend_supported(kind).is_ok(), allowed);
        assert_eq!(preview_opened_probe_supported(kind).is_ok(), allowed);
    }
    assert!(preview_backend_supported(ProbeKind::Auto).is_ok());
    assert!(preview_opened_probe_supported(ProbeKind::Auto).is_err());
}
