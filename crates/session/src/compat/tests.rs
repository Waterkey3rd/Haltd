use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use probe_api::actor::{Priority, ProbeActor};
use probe_api::{BpHandle, BpKind, ConnectCfg, Probe, ProbeError};
use probe_mock::{MockProbe, Op, RecordingProbe};

use super::{CompatHost, Gate, Phase, SessionError};
use crate::compat::probe::GuardedProbe;

fn start_stub(
    probe: Box<dyn Probe>,
) -> std::result::Result<(ProbeActor, probe_api::actor::ProbeHandle), ProbeError> {
    let actor = ProbeActor::spawn(probe);
    let handle = actor.handle();
    handle.call_blocking(Priority::P0, |p| p.connect(&ConnectCfg::default()))??;
    Ok((actor, handle))
}

#[test]
fn coordinator_panic_latches_recovery_required_and_clears_binding() {
    let host = CompatHost::<(), ()>::start(Box::new(MockProbe::new()), start_stub, |_, (), _| {
        panic!("simulated engine panic");
    })
    .unwrap();
    let dap = host.acquire().unwrap();
    let original = dap.stamp();
    let pending = host.submit(&dap, original, ()).unwrap();
    let id = pending.id();

    assert!(matches!(
        pending.wait(),
        Err(SessionError::RecoveryRequired(reason)) if reason.contains("coordinator panicked")
    ));
    assert_ne!(host.stamp(), original);
    assert!(matches!(
        host.acquire(),
        Err(SessionError::RecoveryRequired(_))
    ));
    assert!(matches!(
        host.handoff(&dap),
        Err(SessionError::RecoveryRequired(_))
    ));
    assert!(matches!(
        host.submit(&dap, original, ()),
        Err(SessionError::RecoveryRequired(_))
    ));
    assert!(matches!(
        host.cancel(&dap, id),
        Err(SessionError::RecoveryRequired(_))
    ));
    assert!(matches!(
        host.shutdown(),
        Err(SessionError::Probe(ProbeError::ActorStopped))
    ));
}

#[test]
fn shutdown_after_recovery_does_not_advance_generation_again() {
    let host = CompatHost::<(), ()>::start(Box::new(MockProbe::new()), start_stub, |_, (), _| {
        Ok::<(), ProbeError>(())
    })
    .unwrap();
    let gate = Arc::clone(&host.gate);
    let initial = host.stamp();

    host.transport_lost();
    let retired = host.stamp();
    assert_eq!(retired.generation.get(), initial.generation.get() + 1);

    host.shutdown().unwrap();
    let state = gate.lock();
    assert_eq!(state.current, retired);
    assert!(matches!(state.phase, Phase::RecoveryRequired(_)));
}

#[test]
fn revoked_guarded_probe_keeps_breakpoint_hook_capability_and_rejects_bp_io() {
    struct Shared(Arc<Mutex<RecordingProbe<MockProbe>>>);

    impl Probe for Shared {
        fn architecture(&self) -> probe_api::CoreArchitecture {
            probe_api::CoreArchitecture::CortexM
        }
        fn info(&self) -> probe_api::ProbeInfo {
            self.0.lock().unwrap().info()
        }
        fn capabilities(&self) -> probe_api::ProbeCapabilities {
            self.0.lock().unwrap().capabilities()
        }
        fn connect(&mut self, cfg: &ConnectCfg) -> probe_api::Result<probe_api::TargetInfo> {
            self.0.lock().unwrap().connect(cfg)
        }
        fn disconnect(&mut self) -> probe_api::Result<()> {
            self.0.lock().unwrap().disconnect()
        }
        fn halt(&mut self) -> probe_api::Result<()> {
            self.0.lock().unwrap().halt()
        }
        fn resume(&mut self) -> probe_api::Result<()> {
            self.0.lock().unwrap().resume()
        }
        fn step_instr(&mut self) -> probe_api::Result<()> {
            self.0.lock().unwrap().step_instr()
        }
        fn reset(&mut self, kind: probe_api::ResetKind, halt: bool) -> probe_api::Result<()> {
            self.0.lock().unwrap().reset(kind, halt)
        }
        fn is_halted(&mut self) -> probe_api::Result<bool> {
            self.0.lock().unwrap().is_halted()
        }
        fn read_core_regs(
            &mut self,
            ids: &[probe_api::Reg],
            out: &mut [u32],
        ) -> probe_api::Result<()> {
            self.0.lock().unwrap().read_core_regs(ids, out)
        }
        fn write_core_reg(&mut self, id: probe_api::Reg, v: u32) -> probe_api::Result<()> {
            self.0.lock().unwrap().write_core_reg(id, v)
        }
        fn read_mem(
            &mut self,
            addr: u32,
            buf: &mut [u8],
            width: probe_api::AccessWidth,
        ) -> probe_api::Result<()> {
            self.0.lock().unwrap().read_mem(addr, buf, width)
        }
        fn write_mem(
            &mut self,
            addr: u32,
            data: &[u8],
            width: probe_api::AccessWidth,
        ) -> probe_api::Result<()> {
            self.0.lock().unwrap().write_mem(addr, data, width)
        }
        fn breakpoint_hook(&mut self) -> Option<&mut dyn probe_api::BreakpointHook> {
            Some(self)
        }
    }

    impl probe_api::BreakpointHook for Shared {
        fn set_bp(&mut self, addr: u32, kind: BpKind) -> probe_api::Result<BpHandle> {
            self.0.lock().unwrap().set_bp(addr, kind)
        }
        fn clear_bp(&mut self, handle: BpHandle) -> probe_api::Result<()> {
            self.0.lock().unwrap().clear_bp(handle)
        }
    }

    let gate = Gate::new(Phase::Starting).unwrap();
    let binding = Arc::new(AtomicU64::new(0));
    let trace = Arc::new(Mutex::new(RecordingProbe::new(MockProbe::new())));
    let mut guarded = GuardedProbe::new(
        Box::new(Shared(Arc::clone(&trace))),
        Arc::clone(&gate),
        binding,
    );
    guarded.connect(&ConnectCfg::default()).unwrap();
    gate.lock().recovery_required("transport lost");

    // Capability stays visible so callers hit NotConnected instead of falling
    // back to FPB registers or misreporting Flash BP as unsupported.
    let hook = guarded
        .breakpoint_hook()
        .expect("native hook capability must remain visible after revocation");
    assert!(matches!(
        hook.set_bp(0x0800_0000, BpKind::Flash),
        Err(ProbeError::NotConnected)
    ));
    assert!(matches!(
        hook.clear_bp(BpHandle(1)),
        Err(ProbeError::NotConnected)
    ));
    assert!(matches!(trace.lock().unwrap().ops(), [Op::Connect { .. }]));
}
