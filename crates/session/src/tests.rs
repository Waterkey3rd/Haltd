use super::*;
use haltd_contracts::Generation;
use probe_api::{AccessWidth, ProbeCapabilities, ProbeInfo, Reg, ResetKind, TargetInfo};
use probe_mock::{MockProbe, Op, RecordingProbe};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

// Observe calls at the backend, not merely the number of actor jobs. Even a
// rejected stale command runs an actor job, but it must not call the driver.
type Trace = Arc<Mutex<RecordingProbe<MockProbe>>>;
const TIMEOUT: Duration = Duration::from_secs(5);

struct Observed {
    trace: Trace,
    halt_barrier: Option<(Sender<()>, Receiver<()>)>,
}

impl Probe for Observed {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        probe_api::CoreArchitecture::CortexM
    }
    fn info(&self) -> ProbeInfo {
        self.trace.lock().unwrap().info()
    }

    fn capabilities(&self) -> ProbeCapabilities {
        self.trace.lock().unwrap().capabilities()
    }

    fn connect(&mut self, cfg: &ConnectCfg) -> probe_api::Result<TargetInfo> {
        self.trace.lock().unwrap().connect(cfg)
    }

    fn disconnect(&mut self) -> probe_api::Result<()> {
        self.trace.lock().unwrap().disconnect()
    }

    fn halt(&mut self) -> probe_api::Result<()> {
        if let Some((entered, release)) = self.halt_barrier.take() {
            entered.send(()).unwrap();
            release.recv_timeout(TIMEOUT).unwrap();
        }
        self.trace.lock().unwrap().halt()
    }

    fn resume(&mut self) -> probe_api::Result<()> {
        self.trace.lock().unwrap().resume()
    }

    fn step_instr(&mut self) -> probe_api::Result<()> {
        self.trace.lock().unwrap().step_instr()
    }

    fn is_halted(&mut self) -> probe_api::Result<bool> {
        self.trace.lock().unwrap().is_halted()
    }

    fn reset(&mut self, _: ResetKind, _: bool) -> probe_api::Result<()> {
        panic!("unexpected reset")
    }
    fn read_core_regs(&mut self, _: &[Reg], _: &mut [u32]) -> probe_api::Result<()> {
        panic!("unexpected register read")
    }
    fn write_core_reg(&mut self, _: Reg, _: u32) -> probe_api::Result<()> {
        panic!("unexpected register write")
    }
    fn read_mem(&mut self, _: u32, _: &mut [u8], _: AccessWidth) -> probe_api::Result<()> {
        panic!("unexpected memory read")
    }
    fn write_mem(&mut self, _: u32, _: &[u8], _: AccessWidth) -> probe_api::Result<()> {
        panic!("unexpected memory write")
    }
}

fn session(barrier: Option<(Sender<()>, Receiver<()>)>) -> (SessionKernel, Trace) {
    let trace = Arc::new(Mutex::new(RecordingProbe::new(MockProbe::new())));
    let probe = Observed {
        trace: Arc::clone(&trace),
        halt_barrier: barrier,
    };
    let kernel = SessionKernel::connect(Box::new(probe), ConnectCfg::default()).unwrap();
    assert!(matches!(trace.lock().unwrap().ops(), [Op::Connect { .. }]));
    (kernel, trace)
}

// FIFO fence on the actual probe thread. No sleeps, polling or driver calls.
fn pause_actor(kernel: &SessionKernel) -> Sender<()> {
    let (release, wait) = mpsc::channel();
    let _barrier = kernel
        .actor
        .handle()
        .call(Priority::P0, move |_| {
            wait.recv_timeout(TIMEOUT).unwrap();
        })
        .unwrap();
    release
}

#[test]
fn concurrent_claims_produce_exactly_one_controller() {
    let (kernel, trace) = session(None);
    let barrier = std::sync::Barrier::new(2);
    let claim = || {
        barrier.wait();
        kernel.acquire()
    };
    let (a, b) = std::thread::scope(|scope| {
        let first = scope.spawn(claim);
        let second = scope.spawn(claim);
        (first.join().unwrap(), second.join().unwrap())
    });
    // Keep both results alive until both claims have completed.
    assert!(matches!(
        (&a, &b),
        (Ok(_), Err(SessionError::Occupied)) | (Err(SessionError::Occupied), Ok(_))
    ));
    assert_eq!(trace.lock().unwrap().ops().len(), 1);
}

#[test]
fn handoff_fences_an_admitted_command_before_it_reaches_the_driver() {
    let (kernel, trace) = session(None);
    let dap = kernel.acquire().unwrap();
    assert!(matches!(kernel.acquire(), Err(SessionError::Occupied)));
    let old = dap.stamp();
    let release = pause_actor(&kernel);
    let pending = dap.submit(old, Command::Halt).unwrap();

    let cli = kernel.handoff(&dap).unwrap();
    let current = cli.stamp();
    assert_eq!(old.session_id, current.session_id);
    assert_eq!(current.generation.get(), old.generation.get() + 1);
    // Knowing the new stamp does not upgrade the old capability, or vice versa.
    assert!(dap.submit(current, Command::Resume).is_err());
    assert!(cli.submit(old, Command::Resume).is_err());
    assert!(kernel.handoff(&dap).is_err());
    drop(dap);
    release.send(()).unwrap();
    assert!(matches!(
        pending.wait(),
        Err(SessionError::Identity(IdentityError::GenerationMismatch { current: g, received }))
            if g == current.generation && received == old.generation
    ));
    assert!(matches!(trace.lock().unwrap().ops(), [Op::Connect { .. }]));
    assert_eq!(
        cli.submit(current, Command::Halt).unwrap().wait().unwrap(),
        Reply::Done
    );
    assert!(matches!(
        trace.lock().unwrap().ops(),
        [Op::Connect { .. }, Op::Halt { .. }]
    ));
}

#[test]
fn same_generation_other_session_and_future_stamp_are_rejected_at_admission() {
    let (kernel, trace) = session(None);
    let (second, other_trace) = session(None);
    let a = kernel.acquire().unwrap();
    let b = second.acquire().unwrap();
    assert_eq!(a.stamp().generation, b.stamp().generation);
    assert!(matches!(
        a.submit(b.stamp(), Command::Halt),
        Err(SessionError::Identity(IdentityError::WrongSession { .. }))
    ));
    assert!(kernel.handoff(&b).is_err());
    let mut future = a.stamp();
    future.generation.advance().unwrap();
    assert!(matches!(
        a.submit(future, Command::Resume),
        Err(SessionError::Identity(
            IdentityError::GenerationMismatch { .. }
        ))
    ));
    assert_eq!(trace.lock().unwrap().ops().len(), 1);
    assert_eq!(other_trace.lock().unwrap().ops().len(), 1);
}

#[test]
fn disconnecting_a_controller_revokes_queued_work_without_disconnect_or_resume() {
    let (kernel, trace) = session(None);
    let a = kernel.acquire().unwrap();
    let stamp = a.stamp();
    let release = pause_actor(&kernel);
    let queued = a.submit(stamp, Command::Resume).unwrap();
    drop(a);
    let b = kernel.acquire().unwrap();
    assert_ne!(stamp.generation, b.stamp().generation);
    release.send(()).unwrap();
    assert!(matches!(
        queued.wait(),
        Err(SessionError::Identity(
            IdentityError::GenerationMismatch { .. }
        ))
    ));
    assert_eq!(trace.lock().unwrap().ops().len(), 1);
    kernel.shutdown().unwrap();
    assert!(matches!(
        b.submit(b.stamp(), Command::Halt),
        Err(SessionError::Retired)
    ));
    assert!(matches!(
        trace.lock().unwrap().ops(),
        [Op::Connect { .. }, Op::Disconnect]
    ));
}

#[test]
fn in_flight_operation_is_not_cancelled_and_blocks_transfer() {
    let (entered, started) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let (kernel, trace) = session(Some((entered, wait)));
    let a = kernel.acquire().unwrap();
    let pending = a.submit(a.stamp(), Command::Halt).unwrap();
    started.recv_timeout(TIMEOUT).unwrap();
    assert!(matches!(kernel.handoff(&a), Err(SessionError::InFlight)));
    assert_eq!(kernel.stamp(), a.stamp());
    drop(a);
    assert!(matches!(kernel.acquire(), Err(SessionError::InFlight)));
    resume.send(()).unwrap();
    assert_eq!(pending.wait().unwrap(), Reply::Done);
    let b = kernel.acquire().unwrap();
    assert_eq!(
        b.submit(b.stamp(), Command::IsHalted)
            .unwrap()
            .wait()
            .unwrap(),
        Reply::Halted(true)
    );
    assert_eq!(trace.lock().unwrap().ops().len(), 3);
}

#[test]
fn dropped_receivers_and_handoffs_do_not_bypass_the_queue_bound() {
    let (kernel, trace) = session(None);
    let a = kernel.acquire().unwrap();
    let release = pause_actor(&kernel);
    let mut last = None;
    for _ in 0..MAX_PENDING {
        last = Some(a.submit(a.stamp(), Command::Halt).unwrap());
    }
    let b = kernel.handoff(&a).unwrap();
    assert!(matches!(
        b.submit(b.stamp(), Command::Resume),
        Err(SessionError::QueueFull)
    ));
    release.send(()).unwrap();
    assert!(matches!(
        last.unwrap().wait(),
        Err(SessionError::Identity(_))
    ));
    b.submit(b.stamp(), Command::Resume)
        .unwrap()
        .wait()
        .unwrap();
    assert!(matches!(
        trace.lock().unwrap().ops(),
        [Op::Connect { .. }, Op::Go { .. }]
    ));
}

#[test]
fn generation_exhaustion_permanently_retires_the_session() {
    let (kernel, trace) = session(None);
    kernel.gate.lock().current.generation = Generation::new(u64::MAX).unwrap();
    let a = kernel.acquire().unwrap();
    let release = pause_actor(&kernel);
    let pending = a.submit(a.stamp(), Command::Halt).unwrap();
    assert!(matches!(
        kernel.handoff(&a),
        Err(SessionError::Identity(IdentityError::GenerationExhausted))
    ));
    release.send(()).unwrap();
    assert!(matches!(pending.wait(), Err(SessionError::Retired)));
    assert!(matches!(kernel.acquire(), Err(SessionError::Retired)));
    assert_eq!(trace.lock().unwrap().ops().len(), 1);
}

#[test]
fn driver_failure_is_propagated_once_and_releases_execution_fence() {
    let (kernel, trace) = session(None);
    let a = kernel.acquire().unwrap();
    let request = a.submit(a.stamp(), Command::StepInstruction).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    assert!(matches!(
        rt.block_on(request.resolve()),
        Err(SessionError::Probe(ProbeError::Other(_)))
    ));
    let b = kernel.handoff(&a).unwrap();
    assert!(matches!(
        trace.lock().unwrap().ops(),
        [Op::Connect { .. }, Op::Step { result: Err(_) }]
    ));
    let next = b.submit(b.stamp(), Command::Halt).unwrap();
    assert_eq!(rt.block_on(next.resolve()).unwrap(), Reply::Done);
}
