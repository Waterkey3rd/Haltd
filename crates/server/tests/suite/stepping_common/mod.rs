//! Shared P0-06b/c and P0-07 optimized ELF, probe-actor barriers and real preview daemon.
#![allow(dead_code)] // Each integration binary uses a different subset.

mod reload;

use std::collections::VecDeque;
use std::io::BufReader;
use std::net::TcpStream;
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::p0_05_common::{http_rpc, Scratch};
use engine::session::{LaunchOptions, Session};
use haltd_session::broker::BrokerPhase;
use probe_api::actor::ProbeHandle;
use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, ConnectCfg, Probe, ProbeCapabilities,
    ProbeError, ProbeInfo, Reg, ResetKind, Result, TargetInfo,
};
use probe_mock::{MockProbe, Op, RecordingProbe};
use serde_json::{json, Value};
use server::daemon::{start_embedded_daemon_with_sampler, RunningDaemon};
use server::launch::LaunchProfile;
use server::protocol::{read_message, write_message};
use server::runtime::V2Runtime;
use symbols::{LoadOptions, SymbolDb};

const TIMEOUT: Duration = Duration::from_secs(5);
const PID: u32 = 0x2000_0100;

const SOURCE: &str = r#"
__attribute__((noinline)) void leaf(void) {
    __asm__ volatile("nop");
    __asm__ volatile("nop");
    __asm__ volatile("nop");
}
__attribute__((noinline)) void long_line(void) {
    __asm__ volatile(".rept 80\n nop\n .endr");
    __asm__ volatile("nop");
}
__attribute__((noinline)) void flash_line(void) {
    __asm__ volatile(".rept 2064\n nop\n .endr");
    __asm__ volatile("nop");
}
void entry(void) {
    leaf();
    long_line();
    for (;;) {}
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    Placed,
    Running,
    Clearing,
    Drain,
    Program,
    Finish,
    Rebind,
}

type Trace = Arc<Mutex<RecordingProbe<MockProbe>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    ClearAck,
    ClearRejected,
    ResumeAck,
    HaltAck,
    DwtAck,
    LinkDown,
    Drain,
    Begin,
    Serial,
    Uid,
    Download,
    Verify,
    Reset,
    Place,
    Finish,
    Bind,
    Sampling,
}

#[derive(Default)]
pub struct Injection {
    pub fault: Option<Fault>,
    pub placed: Vec<(BpHandle, BpKind)>,
    pub clears: Vec<BpHandle>,
    pub phases: Vec<&'static str>,
    pub streams: Vec<u32>,
}

struct Observed {
    rtt: Option<MockProbe>,
    injection: Arc<Mutex<Injection>>,
    trace: Trace,
    plan: VecDeque<Point>,
    arrival: mpsc::Sender<Point>,
    resume: mpsc::Receiver<()>,
    limit: Option<usize>,
    raw_fpb: bool,
    reload: bool,
}

impl Observed {
    fn record(&self) -> MutexGuard<'_, RecordingProbe<MockProbe>> {
        assert_eq!(std::thread::current().name(), Some("probe-actor"));
        self.trace.lock().unwrap()
    }

    fn fail(&self, fault: Fault) -> Result<()> {
        let mut injection = self.injection.lock().unwrap();
        if injection.fault == Some(fault) {
            injection.fault = None;
            return Err(if fault == Fault::ClearRejected {
                ProbeError::Call {
                    func: "clear_bp",
                    code: -1,
                    detail: "injected rejection".into(),
                }
            } else if fault == Fault::LinkDown {
                ProbeError::NotConnected
            } else {
                ProbeError::Timeout {
                    op: format!("{fault:?}"),
                    detail: "lost ACK".into(),
                }
            });
        }
        Ok(())
    }

    fn at(&mut self, point: Point) {
        if self.plan.front() == Some(&point) {
            self.plan.pop_front();
            self.arrival.send(point).unwrap();
            self.resume.recv_timeout(TIMEOUT).expect("blocked actor");
        }
    }
}

impl Probe for Observed {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        probe_api::CoreArchitecture::CortexM
    }
    fn info(&self) -> ProbeInfo {
        self.record().info()
    }
    fn live_info(&mut self) -> Result<ProbeInfo> {
        let mut info = self.info();
        if self.injection.lock().unwrap().fault == Some(Fault::Serial) {
            info.serial = Some("replacement".to_owned());
        }
        Ok(info)
    }
    fn hardware_sampler(&mut self) -> Option<&mut dyn probe_api::HardwareSampler> {
        if self.reload {
            Some(self)
        } else {
            None
        }
    }
    fn flash_backend(&mut self) -> Option<&mut dyn probe_api::FlashBackend> {
        if self.reload {
            Some(self)
        } else {
            None
        }
    }
    fn rtt(&mut self) -> Option<&mut dyn probe_api::RttApi> {
        self.rtt.as_mut().and_then(|probe| probe.rtt())
    }
    fn capabilities(&self) -> ProbeCapabilities {
        self.record().capabilities()
    }
    fn connect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        self.record().connect(cfg)
    }
    fn disconnect(&mut self) -> Result<()> {
        self.record().disconnect()
    }
    fn halt(&mut self) -> Result<()> {
        self.record().halt()?;
        self.fail(Fault::HaltAck)
    }
    fn resume(&mut self) -> Result<()> {
        self.record().resume()?;
        self.at(Point::Running);
        self.fail(Fault::ResumeAck)
    }
    fn step_instr(&mut self) -> Result<()> {
        self.record().step_instr()
    }
    fn reset(&mut self, kind: ResetKind, halt: bool) -> Result<()> {
        self.record().reset(kind, halt)?;
        self.phase("reset");
        self.fail(Fault::Reset)
    }
    fn is_halted(&mut self) -> Result<bool> {
        self.fail(Fault::LinkDown)?;
        self.record().is_halted()
    }
    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        self.record().read_core_regs(ids, out)
    }
    fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
        self.record().write_core_reg(id, v)
    }
    fn read_mem(&mut self, addr: u32, out: &mut [u8], w: AccessWidth) -> Result<()> {
        self.record().read_mem(addr, out, w)?;
        let fault = self.injection.lock().unwrap().fault;
        if (addr == 0x1fff_f7e8 && fault == Some(Fault::Uid))
            || (addr == 0x0800_2000 && fault == Some(Fault::Verify))
        {
            out[0] ^= 1;
        }
        Ok(())
    }
    fn write_mem(&mut self, addr: u32, data: &[u8], w: AccessWidth) -> Result<()> {
        self.record().write_mem(addr, data, w)?;
        if addr == engine::coresight::dwt::DWT_COMP0 {
            self.fail(Fault::DwtAck)?;
        }
        Ok(())
    }
    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        if self.raw_fpb {
            None
        } else {
            Some(self)
        }
    }
}

impl BreakpointHook for Observed {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> Result<BpHandle> {
        if let Some(left) = &mut self.limit {
            if *left == 0 {
                return Err(ProbeError::BreakpointLimit {
                    kind: "hardware breakpoints",
                });
            }
            *left -= 1;
        }
        let h = self.record().set_bp(addr, kind)?;
        self.injection.lock().unwrap().placed.push((h, kind));
        self.at(Point::Placed);
        self.phase("place");
        self.fail(Fault::Place)?;
        Ok(h)
    }

    fn clear_bp(&mut self, handle: BpHandle) -> Result<()> {
        self.phase("unplace");
        self.at(Point::Clearing);
        self.injection.lock().unwrap().clears.push(handle);
        self.fail(Fault::ClearRejected)?;
        self.record().clear_bp(handle)?;
        self.fail(Fault::ClearAck)
    }
}

pub struct Rig {
    pub injection: Arc<Mutex<Injection>>,
    _tmp: Scratch,
    pub daemon: RunningDaemon,
    pub preview: Arc<V2Runtime>,
    pub handle: ProbeHandle,
    pub ret: u32,
    trace: Trace,
    arrival: mpsc::Receiver<Point>,
    resume: mpsc::Sender<()>,
    pub socket: BufReader<TcpStream>,
    pub seq: u64,
    pub events: Vec<Value>,
}

impl Rig {
    pub fn new(plan: &[Point]) -> Option<Self> {
        Self::with_target(plan, "leaf", None, false)
    }

    pub fn with_target(
        plan: &[Point],
        function: &str,
        limit: Option<usize>,
        raw_fpb: bool,
    ) -> Option<Self> {
        Self::build(plan, function, limit, raw_fpb, false, None)
    }

    pub fn with_rtt() -> Option<Self> {
        Self::build(&[], "leaf", None, false, true, Some(MockProbe::new()))
    }

    fn build(
        plan: &[Point],
        function: &str,
        limit: Option<usize>,
        raw_fpb: bool,
        reload: bool,
        rtt: Option<MockProbe>,
    ) -> Option<Self> {
        let tmp = Scratch::new("step-reload");
        let elf = tmp.path().join("step.elf");
        let src = tmp.path().join("step.c");
        let source = if reload {
            format!("{SOURCE}\nvolatile unsigned g_watch;\nvolatile float g_gain;\nstruct Encoder {{ unsigned counts[30]; }} *g_encoder;\nvolatile unsigned g_static[40];\nenum __attribute__((packed)) Mode {{ Low = 0, High = 240 }};\nvolatile enum Mode g_mode;\nvolatile unsigned long long g_wide;\nstruct Flags {{ unsigned first:3; unsigned second:3; }} g_flags;\n")
        } else {
            SOURCE.to_string()
        };
        std::fs::write(&src, source).unwrap();
        let status = Command::new("arm-none-eabi-gcc")
            .args([
                "-mcpu=cortex-m3",
                "-mthumb",
                "-O2",
                "-g",
                "-gdwarf-5",
                "-nostdlib",
                "-Wl,-e,entry",
                "-Wl,-Ttext=0x08000000",
            ])
            .args(reload.then_some("-fno-toplevel-reorder"))
            .args(reload.then_some("-Wl,-Tbss=0x20000100"))
            .arg(src)
            .arg("-o")
            .arg(&elf)
            .status();
        if matches!(&status, Err(err) if err.kind() == std::io::ErrorKind::NotFound) {
            eprintln!("SKIP: P0-06 requires arm-none-eabi-gcc");
            return None;
        }
        assert!(status.unwrap().success());
        let db = SymbolDb::load(
            &elf,
            &LoadOptions {
                cache_dir: None,
                no_cache: true,
            },
        )
        .unwrap();
        let pc = db.functions(function)[0].low;
        let ret = db.functions("entry")[0].low;
        assert!(db.line_at(pc).unwrap().is_some());
        let mut mock = MockProbe::new();
        mock.add_region(0x2000_0000, vec![0; 0x5000]);
        if reload {
            mock.add_region(0xe004_2000, vec![0; 16]);
            mock.add_region(0x1fff_f7e8, vec![0x37; 12]);
            mock.add_region(0xe000_ed00, 0x411f_c271_u32.to_le_bytes().to_vec());
            mock.add_region(0x0800_0000, vec![0xff; 64 * 1024]);
        }
        mock.mock_external_halt(pc, 0);
        mock.set_reg(Reg::SP, 0x2000_1f00);
        mock.set_reg(Reg::Msp, 0x2000_1f00);
        mock.set_reg(Reg::LR, ret | 1);
        mock.set_reg(Reg::Xpsr, 0x0100_0000);
        let trace = Arc::new(Mutex::new(RecordingProbe::new(mock)));
        let (tx, arrival) = mpsc::channel();
        let (resume, rx) = mpsc::channel();
        let injection = Arc::new(Mutex::new(Injection::default()));
        let probe = Observed {
            rtt,
            injection: injection.clone(),
            trace: trace.clone(),
            plan: plan.iter().copied().collect(),
            arrival: tx,
            resume: rx,
            limit,
            raw_fpb,
            reload,
        };
        let mut project = engine::project::ProjectConfig::default();
        if function == "flash_line" {
            project.debug.flash_breakpoints = engine::project::FlashBreakpoints::Always;
        }
        let session = Session::start(
            Box::new(probe),
            LaunchOptions {
                connect: ConnectCfg {
                    device: if reload { "STM32F103C8" } else { "Cortex-M3" }.into(),
                    ..Default::default()
                },
                probe: Default::default(),
                elf,
                project,
                workspace: None,
            },
        )
        .unwrap();
        let handle = session.probe_handle();
        let profile = LaunchProfile::for_cache_root(tmp.path());
        let preview = V2Runtime::default_for_profile(profile, None).unwrap();
        let sampler = sampler::Sampler::new(Arc::new(tsdb::Tsdb::default()));
        if reload {
            sampler
                .timeline_apply_batch(
                    true,
                    None,
                    &[sampler::BatchSignal {
                        expr: "g_watch".to_owned(),
                        mode: sampler::Mode::Hss,
                        group: None,
                        color: None,
                        priority: 1,
                    }],
                )
                .unwrap();
        }
        let daemon =
            start_embedded_daemon_with_sampler(0, 0, preview.clone(), Some(session), sampler)
                .unwrap();
        let stream = TcpStream::connect(("127.0.0.1", daemon.dap_port())).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        stream.set_nodelay(true).unwrap();
        let mut rig = Self {
            injection,
            _tmp: tmp,
            daemon,
            preview,
            handle,
            ret,
            trace,
            arrival,
            resume,
            socket: BufReader::new(stream),
            seq: 0,
            events: vec![],
        };
        assert_eq!(
            rig.ok("initialize", json!({}))["supportsCancelRequest"],
            true
        );
        rig.ok("configurationDone", json!({}));
        assert_eq!(rig.event("stopped")["haltdStopId"], 1);
        assert_eq!(rig.status()["activeStopId"], 1);
        rig.events.clear();
        Some(rig)
    }

    pub fn send(&mut self, command: &str, args: Value) {
        self.seq += 1;
        write_message(
            self.socket.get_mut(),
            &json!({
                "seq": self.seq, "type": "request", "command": command, "arguments": args,
            }),
        )
        .unwrap();
    }

    pub fn receive(&mut self) -> Value {
        let msg = read_message(&mut self.socket)
            .unwrap()
            .expect("DAP message");
        if msg["type"] == "event" {
            self.events.push(msg.clone());
        }
        msg
    }

    pub fn response(&mut self) -> Value {
        loop {
            let msg = self.receive();
            if msg["type"] == "response" {
                assert_eq!(msg["request_seq"], self.seq, "{msg}");
                return msg;
            }
        }
    }

    pub fn request(&mut self, command: &str, args: Value) -> Value {
        self.send(command, args);
        self.response()
    }

    pub fn ok(&mut self, command: &str, args: Value) -> Value {
        let msg = self.request(command, args);
        assert_eq!(msg["success"], true, "{msg}");
        msg["body"].clone()
    }

    pub fn event(&mut self, name: &str) -> Value {
        loop {
            let msg = self.receive();
            assert_eq!(msg["type"], "event", "{msg}");
            if msg["event"] == name {
                return msg["body"].clone();
            }
        }
    }

    pub fn status(&mut self) -> Value {
        self.ok("haltd/brokerStatus", json!({}))
    }

    pub fn stops(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter(|m| m["event"] == "stopped")
            .map(|m| m["body"]["haltdStopId"].clone())
            .collect()
    }

    pub fn rpc(&self, method: &str, args: Value) -> Value {
        let msg = http_rpc(self.daemon.http_port(), method, args);
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    pub fn barrier(&self, point: Point) {
        assert_eq!(self.arrival.recv_timeout(TIMEOUT).unwrap(), point);
    }

    pub fn wait(&self, point: Point) {
        self.barrier(point);
        assert!(matches!(
            self.preview.broker().phase(),
            BrokerPhase::Stepping { .. }
        ));
    }

    pub fn release(&self) {
        self.resume.send(()).unwrap();
    }

    pub fn ops(&self) -> Vec<Op> {
        self.trace.lock().unwrap().ops().to_vec()
    }

    pub fn controls(&self) -> Vec<Op> {
        let calls: Vec<_> = self
            .ops()
            .into_iter()
            .filter(|op| {
                !matches!(
                    op,
                    Op::ReadRegs { .. }
                        | Op::ReadMem { .. }
                        | Op::WriteMem { .. }
                        | Op::IsHalted { .. }
                        | Op::WriteReg { .. }
                        | Op::Step { .. }
                )
            })
            .collect();
        eprintln!("control: {calls:?} stops={:?}", self.stops());
        calls
    }

    pub fn start_run(&mut self) {
        self.ok(
            "haltd/runStart",
            json!({
                "dir": self._tmp.path().join("runs"), "sources":[{"id":1,"name":"pid"}],
            }),
        );
        self.rpc(
            "run.append",
            json!({"sourceId":1,
            "samples":[{"sourceSeq":1,"hostCaptureNs":100,"value":1.5}]}),
        );
        let grant = self.preview.broker().grant_param(
            haltd_session::broker::RequestId(1),
            self.preview.dap_owner().expect("dap owner"),
            haltd_session::broker::ParamGrantSpec {
                grantee: haltd_session::broker::Requester::new(
                    "pid",
                    haltd_session::broker::ClientRole::WebUi,
                ),
                symbol: "g_pid.kp".into(),
                type_name: "f32".into(),
                place: haltd_session::broker::ParamPlaceSpec::FixedPlainRam {
                    addr: PID,
                    size_bytes: 4,
                },
                min_value: 0.0,
                max_value: 10.0,
                min_interval_ns: 0,
                ttl_ns: 60_000_000_000,
                initial_value: Some(1.5),
            },
            "test grant",
        );
        assert!(
            matches!(
                grant.outcome,
                haltd_session::broker::FeedbackOutcome::ParamGranted { .. }
            ),
            "{grant:?}"
        );
    }

    pub fn conflicts(&self) {
        let grant = self.preview.broker().active_grants()[0].grant_id;
        for (method, params) in [
            (
                "param.write",
                json!({"_clientId":"pid","_clientRole":"webui",
                "grantId":grant.0,"expectedVersion":0,"value":2.25}),
            ),
            (
                "control.request",
                json!({"_clientId":"agent","_clientRole":"agent",
                "intent":"reset","halt":true}),
            ),
            (
                "read.ram",
                json!({"_clientId":"cli","_clientRole":"cli","addr":PID,"len":4}),
            ),
            (
                "control.claim",
                json!({"_clientId":"cli","_clientRole":"cli"}),
            ),
        ] {
            let fb = self.rpc(method, params);
            assert_eq!(fb["outcome"]["kind"], "busy", "{method}: {fb}");
            assert_eq!(fb["outcome"]["queued"], false);
        }
    }

    pub fn seal(&self) {
        let pin = self.rpc("run.pin", json!({"plannedStartNs":50,"plannedEndNs":200}));
        assert_eq!(pin["plannedEndNs"], 200);
        let stopped = self.rpc("run.stop", json!({}));
        assert_eq!(stopped["keepalive"], false);
        let reopened = self.rpc("run.summary", json!({"dir":stopped["dir"]}));
        assert_eq!(reopened, stopped["summary"]);
        assert_eq!(reopened["pinnedWindows"][0]["missingPostWindow"], true);
        eprintln!("pin 50..200; sealed & reopened, missingPostWindow=true");
    }

    pub fn check_stop(&mut self, reason: &str) {
        if self.stops().is_empty() {
            self.event("stopped");
        }
        // A FIFO round trip after the stop also drains any duplicate events.
        let status = self.status();
        assert_eq!(status["phase"], "idle");
        assert_eq!(status["activeStopId"], 2);
        assert_eq!(self.stops(), [2]);
        assert_eq!(
            self.events
                .iter()
                .find(|m| m["event"] == "stopped")
                .unwrap()["body"]["reason"],
            reason
        );
        assert!(self.preview.broker().pending_approvals().is_empty());
        assert!(!self
            .ops()
            .iter()
            .any(|op| matches!(op, Op::Reset { .. } | Op::WriteMem { addr: PID, .. })));
    }
}
