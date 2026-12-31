//! Test-only assembly. Record backend operations, not actor jobs.

use std::path::Path;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, ThreadId};
use std::time::Duration;

use engine::project::ProjectConfig;
use engine::session::{LaunchOptions, Session, StopReason};
use engine::step::StepKind;
use haltd_session::compat::CompatHost;
use probe_api::actor::{Priority, ProbeHandle};
use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, ConnectCfg, Probe, ProbeCapabilities,
    ProbeConfig, ProbeError, ProbeInfo, Reg, ResetKind, Result, TargetInfo,
};
use probe_mock::{MockProbe, Op, RecordingProbe};
use symbols::{LoadOptions, SymbolDb};

pub type Host = CompatHost<StepKind, StopReason>;
const TIMEOUT: Duration = Duration::from_secs(5);

// Also bound a regression that deadlocks on an engine call or joins the actor
// from its own thread. Never rely on a scheduling delay for an insertion point.
pub fn bounded(test: impl FnOnce() + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        test();
        tx.send(()).unwrap();
    });
    if let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(TIMEOUT * 2) {
        panic!("compatibility host did not finish within {:?}", TIMEOUT * 2);
    }
    worker.join().unwrap();
}

pub struct StopHere {
    arrived: mpsc::Sender<()>,
    resume: mpsc::Receiver<()>,
}

pub struct Barrier {
    arrived: mpsc::Receiver<()>,
    resume: mpsc::Sender<()>,
}

pub fn barrier() -> (Option<StopHere>, Barrier) {
    let (notify, arrived) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    (
        Some(StopHere {
            arrived: notify,
            resume: wait,
        }),
        Barrier { arrived, resume },
    )
}

impl Barrier {
    pub fn wait(&self) {
        self.arrived
            .recv_timeout(TIMEOUT)
            .expect("barrier not reached");
    }

    pub fn release(self) {
        self.resume.send(()).unwrap();
    }
}

impl StopHere {
    fn stop(self) {
        self.arrived.send(()).unwrap();
        self.resume
            .recv_timeout(TIMEOUT)
            .expect("barrier not released");
    }
}

#[derive(Default)]
pub struct Plan {
    pub p0: Option<StopHere>,
    pub after_resume: Option<StopHere>,
    pub before_clear: Option<StopHere>,
    pub before_commit: Option<StopHere>,
    pub lose_resume_ack: bool,
}

#[derive(Clone)]
pub struct Trace {
    actor: Arc<OnceLock<ThreadId>>,
    record: Arc<Mutex<RecordingProbe<MockProbe>>>,
}

impl Trace {
    pub fn ops(&self) -> Vec<Op> {
        self.record.lock().unwrap().ops().to_vec()
    }

    pub fn report(&self, label: &str) {
        let ops = self.ops();
        let mut reads = 0;
        let mut writes = 0;
        let mut control = vec![];
        for op in &ops {
            match op {
                Op::ReadMem { .. } | Op::ReadRegs { .. } => reads += 1,
                Op::WriteMem { .. } | Op::WriteReg { .. } => writes += 1,
                _ => control.push(op),
            }
        }
        eprintln!(
            "{label}: actor={:?} total={} reads={reads} writes={writes} {control:?}",
            self.actor.get().unwrap(),
            ops.len()
        );
    }
}

struct Observed {
    trace: Trace,
    plan: Plan,
    actor: Arc<OnceLock<ProbeHandle>>,
}

impl Observed {
    fn backend(&self) -> MutexGuard<'_, RecordingProbe<MockProbe>> {
        let thread = thread::current();
        assert_eq!(thread.name(), Some("probe-actor"));
        assert_eq!(*self.trace.actor.get_or_init(|| thread.id()), thread.id());
        self.trace.record.lock().unwrap()
    }
}

impl Probe for Observed {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        probe_api::CoreArchitecture::CortexM
    }
    fn info(&self) -> ProbeInfo {
        self.backend().info()
    }
    fn capabilities(&self) -> ProbeCapabilities {
        self.backend().capabilities()
    }
    fn connect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        self.backend().connect(cfg)
    }
    fn disconnect(&mut self) -> Result<()> {
        self.backend().disconnect()
    }
    fn halt(&mut self) -> Result<()> {
        self.backend().halt()
    }
    fn resume(&mut self) -> Result<()> {
        self.backend().resume()?;
        if let Some(point) = self.plan.after_resume.take() {
            // Post, never wait here. The barrier runs as a separate P0 job
            // *after* resume returns and before the engine can poll the core.
            let _barrier = self
                .actor
                .get()
                .unwrap()
                .call(Priority::P0, move |_| point.stop())?;
        }
        if self.plan.lose_resume_ack {
            return Err(ProbeError::Timeout {
                op: "resume".into(),
                detail: "lost ACK".into(),
            });
        }
        Ok(())
    }
    fn step_instr(&mut self) -> Result<()> {
        self.backend().step_instr()
    }
    fn reset(&mut self, kind: ResetKind, halt: bool) -> Result<()> {
        self.backend().reset(kind, halt)
    }
    fn is_halted(&mut self) -> Result<bool> {
        self.backend().is_halted()
    }
    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        self.backend().read_core_regs(ids, out)
    }
    fn write_core_reg(&mut self, id: Reg, value: u32) -> Result<()> {
        self.backend().write_core_reg(id, value)
    }
    fn read_mem(&mut self, addr: u32, out: &mut [u8], width: AccessWidth) -> Result<()> {
        self.backend().read_mem(addr, out, width)
    }
    fn write_mem(&mut self, addr: u32, bytes: &[u8], width: AccessWidth) -> Result<()> {
        self.backend().write_mem(addr, bytes, width)
    }
    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        Some(self)
    }
}

impl BreakpointHook for Observed {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> Result<BpHandle> {
        self.backend().set_bp(addr, kind)
    }
    fn clear_bp(&mut self, handle: BpHandle) -> Result<()> {
        if let Some(point) = self.plan.before_clear.take() {
            point.stop();
        }
        self.backend().clear_bp(handle)
    }
}

fn prepare(plan: Plan) -> (Observed, LaunchOptions, Trace, Arc<OnceLock<ProbeHandle>>) {
    let elf = Path::new(env!("FIXTURE_SYNC"));
    let db = SymbolDb::load(elf, &LoadOptions::default()).unwrap();
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, vec![0; 0x4000]);
    mock.mock_external_halt(db.functions("inner_b")[0].low, 0);
    mock.set_reg(Reg::SP, 0x2000_1f00);
    mock.set_reg(Reg::Msp, 0x2000_1f00);
    mock.set_reg(Reg::LR, (db.functions("outer_a")[0].low + 8) | 1);
    mock.set_reg(Reg::Xpsr, 0x0100_0000);
    let trace = Trace {
        actor: Arc::default(),
        record: Arc::new(Mutex::new(RecordingProbe::new(mock))),
    };
    let options = LaunchOptions {
        connect: ConnectCfg {
            device: "Cortex-M3".into(),
            ..Default::default()
        },
        probe: ProbeConfig::default(),
        elf: elf.into(),
        project: ProjectConfig::default(),
        workspace: None,
    };
    let actor = Arc::new(OnceLock::new());
    let probe = Observed {
        trace: trace.clone(),
        plan,
        actor: Arc::clone(&actor),
    };
    (probe, options, trace, actor)
}

pub fn start_session(plan: Plan) -> (Session, Trace) {
    let (probe, options, trace, actor) = prepare(plan);
    let session = Session::start(Box::new(probe), options).unwrap();
    assert!(actor.set(session.probe_handle()).is_ok());
    (session, trace)
}

pub fn setup(mut plan: Plan) -> (Host, Trace) {
    let p0 = plan.p0.take();
    let mut before_commit = plan.before_commit.take();
    let (probe, options, trace, actor) = prepare(plan);
    let host = CompatHost::start(
        Box::new(probe),
        |probe| {
            let session = Session::start(probe, options)?;
            let handle = session.probe_handle();
            assert!(actor.set(handle.clone()).is_ok());
            if let Some(point) = p0 {
                let _barrier = handle.call(Priority::P0, move |_| point.stop())?;
            }
            Ok((session, handle))
        },
        move |session, kind, cancel| {
            assert_eq!(thread::current().name(), Some("session-coordinator"));
            let stop = session.step_blocking(kind, cancel)?;
            assert_ne!(stop, StopReason::StillRunning);
            if let Some(point) = before_commit.take() {
                point.stop();
            }
            Ok::<_, engine::session::EngineError>(stop)
        },
    )
    .unwrap();
    (host, trace)
}
