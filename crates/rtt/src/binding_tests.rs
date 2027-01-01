use super::*;
use probe_api::{actor::ProbeActor, ProbeCapabilities};
use probe_mock::MockProbe;
use std::path::PathBuf;
use symbols::{LoadOptions, SymbolDb};

fn mock_binding(mock: MockProbe) -> (ProbeActor, Binding, ProbeCapabilities) {
    let elf = PathBuf::from(env!("FIXTURE_ELF"));
    let native = mock.capabilities();
    let info = mock.info();
    let actor = ProbeActor::spawn(Box::new(mock));
    let binding = Binding {
        handle: actor.handle(),
        db: Arc::new(SymbolDb::load(&elf, &LoadOptions::default()).unwrap()),
        device: "test".into(),
        elf,
        speed_khz: 1000,
        probe: info,
        memory: vec![],
        visualizer_files: vec![],
        config: Default::default(),
        rtt_config: None,
        rtt_auto: Default::default(),
        workspace: None,
    };
    (actor, binding, native)
}

#[test]
fn switching_from_active_native_rtt_stops_reads_and_removes_old_channels() {
    let rtt = Rtt::new(Arc::new(Tsdb::default()));
    let mut mock = MockProbe::new();
    mock.push_rtt_up(0, b"ready\n");
    let (actor, mut binding, native) = mock_binding(mock);
    binding.rtt_config =
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native-terminal.yaml"));
    rtt.clone().bound(&binding, &native);
    let deadline = Instant::now() + Duration::from_secs(3);
    while rtt.terminal_tail(0) < 6 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rtt.status().state, "running");
    assert_eq!(
        rtt.terminal_read(0, 0).unwrap(),
        Some((b"ready\n".to_vec(), 6))
    );
    assert!(rtt.channels().iter().any(|ch| ch.name == "Console"));
    assert_eq!(rtt.write(0, b"ack".to_vec()).unwrap(), 3);
    rtt.clone().bound(&binding, &ProbeCapabilities::default());
    assert_eq!(rtt.status().state, "unsupported");
    assert!(rtt.channels().is_empty());
    assert_eq!(rtt.terminal_tail(0), 0);
    assert!(rtt.write(0, b"no".to_vec()).is_err());
    let mut probe = actor.shutdown().unwrap();
    assert!(!probe.rtt().unwrap().rtt_status().unwrap().running);
}

#[test]
fn unsupported_binding_never_starts_worker_or_accesses_the_actor() {
    let rtt = Rtt::new(Arc::new(Tsdb::default()));
    let (actor, binding, native) = mock_binding(MockProbe::new());
    assert!(native.supports_native_rtt);
    rtt.clone().bound(&binding, &native);
    assert!(rtt.running.lock().unwrap().is_some());
    rtt.shared
        .terminals
        .lock()
        .unwrap()
        .entry(0)
        .or_default()
        .push(b"old");
    let unsupported = ProbeCapabilities::default();
    rtt.clone().bound(&binding, &unsupported);
    assert!(rtt.running.lock().unwrap().is_none());
    assert_eq!(rtt.status().state, "unsupported");
    assert!(rtt
        .terminal_read(0, 0)
        .unwrap_err()
        .contains("not supported"));
    assert!(rtt.write(0, vec![1]).unwrap_err().contains("not supported"));
    assert!(binding.handle.stats().iter().all(|s| s.executed == 0));
    rtt.clone().bound(&binding, &native);
    assert!(rtt.running.lock().unwrap().is_some());
    assert!(rtt.terminal_read(0, 0).unwrap().is_none());
    rtt.clone().unbound();
    actor.shutdown().unwrap();
}
