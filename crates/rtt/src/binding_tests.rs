use super::*;
use probe_api::{actor::ProbeActor, ProbeCapabilities};
use probe_mock::MockProbe;
use symbols::{LoadOptions, SymbolDb};

#[test]
fn unsupported_binding_never_starts_worker_or_accesses_the_actor() {
    let rtt = Rtt::new(Arc::new(Tsdb::default()));
    let elf = PathBuf::from(env!("FIXTURE_ELF"));
    let mock = MockProbe::new();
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
