//! P0-05a fake-launcher and single-instance isolation integration tests.
//!
//! Validates F5 (DAP) + Timeline bundled offline startup, concurrent launch
//! coalescing via real disk lockfiles, Linux/Windows path precedence, version
//! mismatch / busy daemon protection (zero kills, zero config rewrites),
//! wrong-service port rejection, and full Stable/Preview isolation.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use server::launch::{
    resolve_backend_path, BusyReason, DaemonActivity, DaemonIdentity, ExpectedDaemon,
    HandshakeProbe, LaunchBackend, LaunchCoordinator, LaunchEntry, LaunchOutcome, LaunchPolicy,
    LaunchProfile, PathOrigin, PlatformKind, ResolvedExecutable, DAEMON_CHANNEL, DEFAULT_HTTP_PORT,
    EXTENSION_ID, LAUNCH_PROTOCOL_VERSION,
};
use server::{DAP_PORT_OFFSET, DEFAULT_PORT};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(1);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("haltd-p005a-{}-{label}-{id}", std::process::id()));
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

#[derive(Default)]
struct FakeBackend {
    by_port: Mutex<BTreeMap<u16, HandshakeProbe>>,
    spawns: AtomicUsize,
    spawn_delay: Duration,
    ready_after_probes: usize,
    probe_counts: Mutex<BTreeMap<u16, usize>>,
    spawned_version: String,
    spawn_error: Option<String>,
    never_ready: bool,
}

impl FakeBackend {
    fn new(spawned_version: &str) -> Arc<Self> {
        Arc::new(Self {
            spawned_version: spawned_version.to_owned(),
            ..Default::default()
        })
    }

    fn set_probe(&self, http_port: u16, probe: HandshakeProbe) {
        self.by_port.lock().unwrap().insert(http_port, probe);
    }

    fn spawn_count(&self) -> usize {
        self.spawns.load(Ordering::SeqCst)
    }
}

impl LaunchBackend for FakeBackend {
    fn probe(&self, profile: &LaunchProfile) -> HandshakeProbe {
        let mut counts = self.probe_counts.lock().unwrap();
        let seen = counts.entry(profile.http_port).or_insert(0);
        *seen += 1;
        let seen_now = *seen;
        drop(counts);

        let mut map = self.by_port.lock().unwrap();
        match map.get_mut(&profile.http_port) {
            Some(HandshakeProbe::Identity(id)) => {
                if profile
                    .cache_dir
                    .join(format!("idle-exit-{}-{}", profile.http_port, id.pid))
                    .exists()
                {
                    assert!(!profile.lock_file.exists());
                    map.remove(&profile.http_port);
                    return HandshakeProbe::NotRunning;
                }
                if !self.never_ready && !id.ready && seen_now >= self.ready_after_probes {
                    id.ready = true;
                }
                HandshakeProbe::Identity(id.clone())
            }
            Some(other) => other.clone(),
            None => HandshakeProbe::NotRunning,
        }
    }

    fn spawn(&self, profile: &LaunchProfile, _exe: &ResolvedExecutable) -> io::Result<()> {
        if let Some(err) = &self.spawn_error {
            return Err(io::Error::other(err.clone()));
        }
        self.spawns.fetch_add(1, Ordering::SeqCst);
        if !self.spawn_delay.is_zero() {
            std::thread::sleep(self.spawn_delay);
        }
        let id = DaemonIdentity {
            product: "haltd".to_owned(),
            channel: profile.channel.clone(),
            version: self.spawned_version.clone(),
            protocol_version: LAUNCH_PROTOCOL_VERSION,
            build_id: format!("fake-{}", self.spawned_version),
            pid: 42_000 + u32::from(profile.http_port),
            http_port: profile.http_port,
            dap_port: profile.dap_port,
            ready: !self.never_ready && self.ready_after_probes == 0,
            activity: DaemonActivity::default(),
        };
        self.by_port
            .lock()
            .unwrap()
            .insert(profile.http_port, HandshakeProbe::Identity(id));
        Ok(())
    }
}

fn expected(profile: &LaunchProfile, version: &str) -> ExpectedDaemon {
    ExpectedDaemon {
        channel: profile.channel.clone(),
        version: version.to_owned(),
        protocol_version: LAUNCH_PROTOCOL_VERSION,
        build_id: None,
        http_port: profile.http_port,
        dap_port: profile.dap_port,
    }
}

fn fast_policy() -> LaunchPolicy {
    LaunchPolicy {
        upgrade_timeout: Duration::ZERO,
        lock_timeout: Duration::from_secs(2),
        ready_timeout: Duration::from_millis(200),
        poll_interval: Duration::from_millis(5),
    }
}

#[test]
fn t1_bundled_offline_launch_for_f5_and_timeline_reuse() {
    let tmp = Scratch::new("t1");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let exp = expected(&profile, "0.10.1");
    let exe = resolve_backend_path(PlatformKind::Linux, None, "/opt/vscode/ext", None, |p| {
        p == "/opt/vscode/ext/bin/haltd"
    });
    assert_eq!(exe.origin, PathOrigin::Bundled);
    assert!(exe.exists);

    let backend = Arc::new(FakeBackend {
        spawned_version: "0.10.1".to_owned(),
        ready_after_probes: 3, // verifies readiness wait, not just spawn return
        ..Default::default()
    });
    let coordinator = LaunchCoordinator::new(Arc::clone(&backend), fast_policy());

    let first = coordinator.ensure_launched(LaunchEntry::Dap, &profile, &exp, &exe);
    assert!(matches!(
        first,
        LaunchOutcome::Started {
            entry: LaunchEntry::Dap,
            ref identity,
            ..
        } if identity.ready && identity.http_port == DEFAULT_HTTP_PORT
    ));
    assert_eq!(backend.spawn_count(), 1);
    assert!(!profile.lock_file.exists());

    // Timeline entry reuses the exact same daemon with zero additional spawns.
    let second = coordinator.ensure_launched(LaunchEntry::Timeline, &profile, &exp, &exe);
    assert!(matches!(
        second,
        LaunchOutcome::Reused {
            entry: LaunchEntry::Timeline,
            ..
        }
    ));
    assert_eq!(backend.spawn_count(), 1);
}

#[test]
fn t2_concurrent_launches_coalesce_via_single_instance_lock_to_one_spawn() {
    let tmp = Scratch::new("t2");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let exp = expected(&profile, "0.10.1");
    let exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/ext/bin/haltd".to_owned(),
        origin: PathOrigin::Bundled,
        exists: true,
    };

    let backend = Arc::new(FakeBackend {
        spawned_version: "0.10.1".to_owned(),
        spawn_delay: Duration::from_millis(25),
        ..Default::default()
    });
    let coordinator = Arc::new(LaunchCoordinator::new(Arc::clone(&backend), fast_policy()));
    let start_gate = Arc::new(Barrier::new(8));

    let outcomes: Vec<LaunchOutcome> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let coord = Arc::clone(&coordinator);
                let gate = Arc::clone(&start_gate);
                let prof = profile.clone();
                let exp = exp.clone();
                let exe = exe.clone();
                let entry = if i % 2 == 0 {
                    LaunchEntry::Dap
                } else {
                    LaunchEntry::Timeline
                };
                scope.spawn(move || {
                    gate.wait();
                    coord.ensure_launched(entry, &prof, &exp, &exe)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert_eq!(backend.spawn_count(), 1);
    let started = outcomes
        .iter()
        .filter(|o| matches!(o, LaunchOutcome::Started { .. }))
        .count();
    let reused = outcomes
        .iter()
        .filter(|o| matches!(o, LaunchOutcome::Reused { .. }))
        .count();
    assert_eq!((started, reused), (1, 7));
    assert!(!profile.lock_file.exists());
}

#[test]
fn t3_platform_path_precedence_linux_and_windows_preserves_explicit_path() {
    // Explicit incompatible/custom path on Linux is preserved, never rewritten to bundled.
    let explicit_linux = resolve_backend_path(
        PlatformKind::Linux,
        Some("/custom/old/haltd"),
        "/ext",
        Some("/home/user"),
        |p| p == "/ext/bin/haltd" || p == "/custom/old/haltd",
    );
    assert_eq!(explicit_linux.origin, PathOrigin::Explicit);
    assert_eq!(explicit_linux.path, "/custom/old/haltd");
    assert!(explicit_linux.exists);

    // Windows bundled takes precedence over cargo bin and PATH.
    let bundled_win = resolve_backend_path(
        PlatformKind::Windows,
        Some("haltd.exe"),
        r"C:\Users\dev\.vscode\extensions\haltd",
        Some(r"C:\Users\dev"),
        |p| p == r"C:\Users\dev\.vscode\extensions\haltd\bin\haltd.exe",
    );
    assert_eq!(bundled_win.origin, PathOrigin::Bundled);
    assert_eq!(
        bundled_win.path,
        r"C:\Users\dev\.vscode\extensions\haltd\bin\haltd.exe"
    );

    // Windows ~/.cargo/bin fallback when bundled binary absent.
    let cargo_win = resolve_backend_path(
        PlatformKind::Windows,
        None,
        r"C:\ext",
        Some(r"C:\Users\dev"),
        |p| p == r"C:\Users\dev\.cargo\bin\haltd.exe",
    );
    assert_eq!(cargo_win.origin, PathOrigin::CargoBin);
    assert_eq!(cargo_win.path, r"C:\Users\dev\.cargo\bin\haltd.exe");

    // Missing explicit path reports MissingExecutable without falling back or spawning.
    let tmp = Scratch::new("t3-missing");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let missing_exe = resolve_backend_path(
        PlatformKind::Linux,
        Some("/nonexistent/haltd"),
        "/ext",
        None,
        |p| p == "/ext/bin/haltd",
    );
    assert_eq!(missing_exe.origin, PathOrigin::Explicit);
    assert!(!missing_exe.exists);
    let backend = FakeBackend::new("0.10.1");
    let coord = LaunchCoordinator::new(Arc::clone(&backend), fast_policy());
    let out = coord.ensure_launched(
        LaunchEntry::Dap,
        &profile,
        &expected(&profile, "0.10.1"),
        &missing_exe,
    );
    assert!(matches!(
        out,
        LaunchOutcome::MissingExecutable { ref executable, .. }
            if executable.origin == PathOrigin::Explicit && executable.path == "/nonexistent/haltd"
    ));
    assert_eq!(backend.spawn_count(), 0);
}

#[test]
fn t4_busy_flashing_or_incompatible_daemon_never_killed_or_preempted() {
    let tmp = Scratch::new("t4");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let exp = expected(&profile, "0.11.0");
    let exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/custom/haltd".to_owned(),
        origin: PathOrigin::Explicit,
        exists: true,
    };

    let backend = FakeBackend::new("0.11.0");
    // Existing 0.10.1 daemon is actively flashing & recording.
    backend.set_probe(
        profile.http_port,
        HandshakeProbe::Identity(DaemonIdentity {
            product: "haltd".to_owned(),
            channel: DAEMON_CHANNEL.to_owned(),
            version: "0.10.1".to_owned(),
            protocol_version: LAUNCH_PROTOCOL_VERSION,
            build_id: "old-build".to_owned(),
            pid: 9999,
            http_port: profile.http_port,
            dap_port: profile.dap_port,
            ready: true,
            activity: DaemonActivity {
                active_debug_session: false,
                active_recording: true,
                flashing: true,
                flushing_disk: false,
            },
        }),
    );

    let coord = LaunchCoordinator::new(Arc::clone(&backend), fast_policy());
    let busy = coord.ensure_launched(LaunchEntry::Dap, &profile, &exp, &exe);
    assert!(matches!(
        busy,
        LaunchOutcome::BusyConflict {
            ref reasons,
            ref executable,
            ..
        } if reasons == &[BusyReason::Recording, BusyReason::Flashing]
            && executable.origin == PathOrigin::Explicit
    ));
    assert_eq!(backend.spawn_count(), 0);

    // Once idle, incompatible version still refuses silent kill and reports VersionIncompatible.
    backend.set_probe(
        profile.http_port,
        HandshakeProbe::Identity(DaemonIdentity {
            product: "haltd".to_owned(),
            channel: DAEMON_CHANNEL.to_owned(),
            version: "0.10.1".to_owned(),
            protocol_version: LAUNCH_PROTOCOL_VERSION,
            build_id: "old-build".to_owned(),
            pid: 9999,
            http_port: profile.http_port,
            dap_port: profile.dap_port,
            ready: true,
            activity: DaemonActivity::default(),
        }),
    );
    let incompat = coord.ensure_launched(LaunchEntry::Timeline, &profile, &exp, &exe);
    assert!(matches!(
        incompat,
        LaunchOutcome::VersionIncompatible {
            ref expected_version,
            ref identity,
            ..
        } if expected_version == "0.11.0" && identity.version == "0.10.1"
    ));
    assert_eq!(backend.spawn_count(), 0);
}

#[test]
fn t5_wrong_service_on_port_is_rejected_without_spawning_or_assuming_ready() {
    let tmp = Scratch::new("t5");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let backend = FakeBackend::new("0.10.1");
    backend.set_probe(
        profile.http_port,
        HandshakeProbe::WrongService {
            detail: "HTTP 404 from unrelated local server".to_owned(),
        },
    );
    let exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/ext/bin/haltd".to_owned(),
        origin: PathOrigin::Bundled,
        exists: true,
    };
    let coord = LaunchCoordinator::new(Arc::clone(&backend), fast_policy());
    let out = coord.ensure_launched(
        LaunchEntry::Timeline,
        &profile,
        &expected(&profile, "0.10.1"),
        &exe,
    );
    assert!(!out.is_ready());
    assert!(matches!(
        out,
        LaunchOutcome::WrongService { http_port, .. } if http_port == DEFAULT_HTTP_PORT
    ));
    assert_eq!(backend.spawn_count(), 0);
}

#[test]
fn t6_v2_profile_uses_canonical_paths_and_rejects_legacy_channel_daemon_without_killing() {
    let tmp = Scratch::new("t6");
    let profile = LaunchProfile::for_cache_root(tmp.path());

    assert_eq!(profile.channel, DAEMON_CHANNEL);
    assert_eq!(profile.extension_id, EXTENSION_ID);
    assert_eq!(profile.http_port, DEFAULT_PORT);
    assert_eq!(profile.dap_port, DEFAULT_PORT + DAP_PORT_OFFSET);
    assert_eq!(profile.project_write_dir, ".haltd");
    assert_eq!(profile.log_file, tmp.path().join("serve.log"));
    assert_eq!(profile.lock_file, tmp.path().join("daemon.lock"));

    // A legacy-channel daemon occupying the port must never be killed and returns ChannelConflict.
    let backend = FakeBackend::new("0.10.1");
    backend.set_probe(
        profile.http_port,
        HandshakeProbe::Identity(DaemonIdentity {
            product: "haltd".to_owned(),
            channel: "preview".to_owned(),
            version: "0.10.1".to_owned(),
            protocol_version: LAUNCH_PROTOCOL_VERSION,
            build_id: "old-preview".to_owned(),
            pid: 1111,
            http_port: profile.http_port,
            dap_port: profile.dap_port,
            ready: true,
            activity: DaemonActivity {
                active_debug_session: true,
                active_recording: true,
                flashing: false,
                flushing_disk: false,
            },
        }),
    );

    let coord = LaunchCoordinator::new(Arc::clone(&backend), fast_policy());
    let exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/ext/bin/haltd".to_owned(),
        origin: PathOrigin::Bundled,
        exists: true,
    };
    let conflict = coord.ensure_launched(
        LaunchEntry::Dap,
        &profile,
        &expected(&profile, "0.10.1"),
        &exe,
    );
    assert!(matches!(
        conflict,
        LaunchOutcome::ChannelConflict {
            ref expected,
            ref actual,
            ..
        } if expected == DAEMON_CHANNEL && actual == "preview"
    ));
    assert_eq!(backend.spawn_count(), 0);
    // Existing daemon identity remains completely untouched.
    assert!(matches!(
        backend.probe(&profile),
        HandshakeProbe::Identity(id) if id.pid == 1111 && id.activity.active_recording
    ));
}

#[test]
fn t7_never_ready_daemon_times_out_and_releases_single_instance_lock() {
    let tmp = Scratch::new("t7");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/ext/bin/haltd".to_owned(),
        origin: PathOrigin::Bundled,
        exists: true,
    };
    let backend = Arc::new(FakeBackend {
        spawned_version: "0.10.1".to_owned(),
        never_ready: true,
        ..Default::default()
    });
    let policy = LaunchPolicy {
        upgrade_timeout: Duration::ZERO,
        lock_timeout: Duration::from_millis(80),
        ready_timeout: Duration::from_millis(30),
        poll_interval: Duration::from_millis(5),
    };
    let coord = LaunchCoordinator::new(Arc::clone(&backend), policy);
    let out = coord.ensure_launched(
        LaunchEntry::Dap,
        &profile,
        &expected(&profile, "0.10.1"),
        &exe,
    );
    assert!(matches!(out, LaunchOutcome::TimedOut { .. }));
    assert!(!profile.lock_file.exists());
}

#[test]
fn t8_same_semver_different_build_id_refuses_silent_reuse_and_reclaims_dead_lock() {
    let tmp = Scratch::new("t8");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let exe = ResolvedExecutable {
        platform: PlatformKind::Linux,
        path: "/ext/bin/haltd".to_owned(),
        origin: PathOrigin::Bundled,
        exists: true,
    };
    let backend = Arc::new(FakeBackend {
        spawned_version: "0.10.1".to_owned(),
        ..Default::default()
    });
    // Simulate a leftover stale lockfile from a dead PID (999999999) -> reclaimed immediately.
    std::fs::create_dir_all(profile.lock_file.parent().unwrap()).unwrap();
    std::fs::write(&profile.lock_file, "pid=999999999 channel=Preview\n").unwrap();
    let coord = LaunchCoordinator::new(Arc::clone(&backend), fast_policy());
    let mut exp = expected(&profile, "0.10.1");
    exp.build_id = Some("fake-0.10.1".to_owned());
    let launched = coord.ensure_launched(LaunchEntry::Dap, &profile, &exp, &exe);
    assert!(matches!(launched, LaunchOutcome::Started { .. }));
    assert!(!profile.lock_file.exists());

    // Now an upgraded build at the SAME semver ("0.10.1") with a new build_id must NOT reuse it.
    exp.build_id = Some("0.10.1+newsha99".to_owned());
    let upgraded = coord.ensure_launched(LaunchEntry::Timeline, &profile, &exp, &exe);
    let message = upgraded.failure_message().unwrap();
    assert!(message.contains("0.10.1+newsha99"));
    assert!(message.contains("fake-0.10.1"));
    assert!(message.contains("reload"));
    assert_eq!(serde_json::json!(&upgraded)["kind"], "versionIncompatible");
    assert!(matches!(
        upgraded,
        LaunchOutcome::VersionIncompatible {
            expected_build_id: Some(ref b),
            ref identity,
            ..
        } if b == "0.10.1+newsha99" && identity.build_id == "fake-0.10.1"
    ));
}

#[test]
fn idle_upgrade_waits_outside_launch_lock_then_starts_once() {
    let tmp = Scratch::new("upgrade");
    let profile = LaunchProfile::for_cache_root(tmp.path());
    let exe = resolve_backend_path(PlatformKind::Linux, None, "/ext", None, |_| true);
    let backend = FakeBackend::new("0.10.2");
    let mut policy = fast_policy();
    policy.upgrade_timeout = Duration::from_millis(20);
    let coord = LaunchCoordinator::new(backend.clone(), policy);
    backend.spawn(&profile, &exe).unwrap();
    let HandshakeProbe::Identity(mut old) = backend.probe(&profile) else {
        unreachable!()
    };
    old.build_id = "0.10.2+old".into();
    backend.set_probe(profile.http_port, HandshakeProbe::Identity(old));
    let mut exp = expected(&profile, "0.10.2");
    exp.build_id = Some("fake-0.10.2".into());
    assert!(matches!(
        coord.ensure_launched(LaunchEntry::Dap, &profile, &exp, &exe),
        LaunchOutcome::Started { .. }
    ));
    assert!(matches!(
        coord.ensure_launched(LaunchEntry::Timeline, &profile, &exp, &exe),
        LaunchOutcome::Reused { .. }
    ));
    assert_eq!(backend.spawn_count(), 2);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}
