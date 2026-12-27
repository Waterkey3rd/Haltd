//! P0-06b: real DAP reader + controller + HTTP broker + engine + one actor.
//! A Cortex-M3 -O2 DWARF image supplies the lines and return address. MockProbe
//! advances NOPs; the test supplies a return PC for a natural detached hit.

mod p0_05_common;

use std::collections::VecDeque;
use std::io::BufReader;
use std::net::{Shutdown, TcpStream};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Duration;

use engine::session::{LaunchOptions, Session};
use haltd_session::broker::{BrokerPhase, FeedbackOutcome};
use p0_05_common::{http_rpc, Scratch};
use probe_api::actor::{Priority, ProbeHandle};
use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, ConnectCfg, Probe, ProbeCapabilities,
    ProbeError, ProbeInfo, Reg, ResetKind, Result, TargetInfo,
};
use probe_mock::{MockProbe, Op, RecordingProbe};
use serde_json::{json, Value};
use server::daemon::{start_embedded_daemon_with_session, RunningDaemon};
use server::launch::{Channel, LaunchProfile};
use server::preview::PreviewRuntime;
use server::protocol::{read_message, write_message};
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
void entry(void) {
    leaf();
    long_line();
    for (;;) {}
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Point {
    Placed,
    Running,
    Clearing,
}

type Trace = Arc<Mutex<RecordingProbe<MockProbe>>>;

struct Observed {
    trace: Trace,
    plan: VecDeque<Point>,
    arrival: mpsc::Sender<Point>,
    resume: mpsc::Receiver<()>,
    limit: Option<usize>,
    raw_fpb: bool,
}

impl Observed {
    fn record(&self) -> MutexGuard<'_, RecordingProbe<MockProbe>> {
        assert_eq!(std::thread::current().name(), Some("probe-actor"));
        self.trace.lock().unwrap()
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
    fn info(&self) -> ProbeInfo {
        self.record().info()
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
        self.record().halt()
    }
    fn resume(&mut self) -> Result<()> {
        self.record().resume()?;
        self.at(Point::Running);
        Ok(())
    }
    fn step_instr(&mut self) -> Result<()> {
        self.record().step_instr()
    }
    fn reset(&mut self, kind: ResetKind, halt: bool) -> Result<()> {
        self.record().reset(kind, halt)
    }
    fn is_halted(&mut self) -> Result<bool> {
        self.record().is_halted()
    }
    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        self.record().read_core_regs(ids, out)
    }
    fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
        self.record().write_core_reg(id, v)
    }
    fn read_mem(&mut self, addr: u32, out: &mut [u8], w: AccessWidth) -> Result<()> {
        self.record().read_mem(addr, out, w)
    }
    fn write_mem(&mut self, addr: u32, data: &[u8], w: AccessWidth) -> Result<()> {
        self.record().write_mem(addr, data, w)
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
        self.at(Point::Placed);
        Ok(h)
    }

    fn clear_bp(&mut self, handle: BpHandle) -> Result<()> {
        self.at(Point::Clearing);
        self.record().clear_bp(handle)
    }
}

struct Rig {
    _tmp: Scratch,
    daemon: RunningDaemon,
    preview: Arc<PreviewRuntime>,
    handle: ProbeHandle,
    ret: u32,
    trace: Trace,
    arrival: mpsc::Receiver<Point>,
    resume: mpsc::Sender<()>,
    socket: BufReader<TcpStream>,
    seq: u64,
    events: Vec<Value>,
}

impl Rig {
    fn new(plan: &[Point]) -> Option<Self> {
        Self::with_target(plan, "leaf", None, false)
    }

    fn with_target(
        plan: &[Point],
        function: &str,
        limit: Option<usize>,
        raw_fpb: bool,
    ) -> Option<Self> {
        let tmp = Scratch::new("p0-06b");
        let elf = tmp.path().join("step.elf");
        let src = tmp.path().join("step.c");
        std::fs::write(&src, SOURCE).unwrap();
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
            .arg(src)
            .arg("-o")
            .arg(&elf)
            .status();
        if matches!(&status, Err(err) if err.kind() == std::io::ErrorKind::NotFound) {
            eprintln!("SKIP: P0-06b requires arm-none-eabi-gcc");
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
        mock.add_region(0x2000_0000, vec![0; 0x4000]);
        mock.mock_external_halt(pc, 0);
        mock.set_reg(Reg::SP, 0x2000_1f00);
        mock.set_reg(Reg::Msp, 0x2000_1f00);
        mock.set_reg(Reg::LR, ret | 1);
        mock.set_reg(Reg::Xpsr, 0x0100_0000);
        let trace = Arc::new(Mutex::new(RecordingProbe::new(mock)));
        let (tx, arrival) = mpsc::channel();
        let (resume, rx) = mpsc::channel();
        let probe = Observed {
            trace: trace.clone(),
            plan: plan.iter().copied().collect(),
            arrival: tx,
            resume: rx,
            limit,
            raw_fpb,
        };
        let session = Session::start(
            Box::new(probe),
            LaunchOptions {
                connect: ConnectCfg {
                    device: "Cortex-M3".into(),
                    ..Default::default()
                },
                probe: Default::default(),
                elf,
                project: Default::default(),
                workspace: None,
            },
        )
        .unwrap();
        let handle = session.probe_handle();
        let profile = LaunchProfile::for_channel(Channel::Preview, tmp.path());
        let preview = PreviewRuntime::default_for_profile(profile, None).unwrap();
        let daemon =
            start_embedded_daemon_with_session(0, 0, Some(preview.clone()), Some(session)).unwrap();
        let stream = TcpStream::connect(("127.0.0.1", daemon.dap_port())).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        stream.set_nodelay(true).unwrap();
        let mut rig = Self {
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

    fn send(&mut self, command: &str, args: Value) {
        self.seq += 1;
        write_message(
            self.socket.get_mut(),
            &json!({
                "seq": self.seq, "type": "request", "command": command, "arguments": args,
            }),
        )
        .unwrap();
    }

    fn receive(&mut self) -> Value {
        let msg = read_message(&mut self.socket)
            .unwrap()
            .expect("DAP message");
        if msg["type"] == "event" {
            self.events.push(msg.clone());
        }
        msg
    }

    fn response(&mut self) -> Value {
        loop {
            let msg = self.receive();
            if msg["type"] == "response" {
                assert_eq!(msg["request_seq"], self.seq, "{msg}");
                return msg;
            }
        }
    }

    fn request(&mut self, command: &str, args: Value) -> Value {
        self.send(command, args);
        self.response()
    }

    fn ok(&mut self, command: &str, args: Value) -> Value {
        let msg = self.request(command, args);
        assert_eq!(msg["success"], true, "{msg}");
        msg["body"].clone()
    }

    fn event(&mut self, name: &str) -> Value {
        loop {
            let msg = self.receive();
            assert_eq!(msg["type"], "event", "{msg}");
            if msg["event"] == name {
                return msg["body"].clone();
            }
        }
    }

    fn status(&mut self) -> Value {
        self.ok("haltd/previewStatus", json!({}))
    }

    fn stops(&self) -> Vec<Value> {
        self.events
            .iter()
            .filter(|m| m["event"] == "stopped")
            .map(|m| m["body"]["haltdStopId"].clone())
            .collect()
    }

    fn rpc(&self, method: &str, args: Value) -> Value {
        let msg = http_rpc(self.daemon.http_port(), method, args);
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    fn wait(&self, point: Point) {
        assert_eq!(self.arrival.recv_timeout(TIMEOUT).unwrap(), point);
        assert!(matches!(
            self.preview.broker().phase(),
            BrokerPhase::Stepping { .. }
        ));
    }

    fn release(&self) {
        self.resume.send(()).unwrap();
    }

    fn ops(&self) -> Vec<Op> {
        self.trace.lock().unwrap().ops().to_vec()
    }

    fn controls(&self) -> Vec<Op> {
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

    fn start_run(&mut self) {
        self.ok(
            "haltd/previewRunStart",
            json!({
                "dir": self._tmp.path().join("runs"), "sources":[{"id":1,"name":"pid"}],
            }),
        );
        self.rpc(
            "preview.run.append",
            json!({"sourceId":1,
            "samples":[{"sourceSeq":1,"hostCaptureNs":100,"value":1.5}]}),
        );
        let grant = self.ok(
            "haltd/previewGrantParam",
            json!({
                "granteeId":"pid", "granteeRole":"webui","symbol":"g_pid.kp","typeName":"f32",
                "addr":PID,"sizeBytes":4,"minValue":0.0,"maxValue":10.0,"minIntervalNs":0,
                "ttlNs":60_000_000_000_u64, "initialValue":1.5,
            }),
        );
        assert_eq!(grant["outcome"]["kind"], "param_granted", "{grant}");
    }

    fn conflicts(&self) {
        let grant = self.preview.broker().active_grants()[0].grant_id;
        for (method, params) in [
            (
                "preview.param.write",
                json!({"_clientId":"pid","_clientRole":"webui",
                "grantId":grant.0,"expectedVersion":0,"value":2.25}),
            ),
            (
                "preview.control.request",
                json!({"_clientId":"agent","_clientRole":"agent",
                "intent":"reset","halt":true}),
            ),
            (
                "preview.read.ram",
                json!({"_clientId":"cli","_clientRole":"cli","addr":PID,"len":4}),
            ),
            (
                "preview.control.claim",
                json!({"_clientId":"cli","_clientRole":"cli"}),
            ),
        ] {
            let fb = self.rpc(method, params);
            assert_eq!(fb["outcome"]["kind"], "busy", "{method}: {fb}");
            assert_eq!(fb["outcome"]["queued"], false);
        }
    }

    fn seal(&self) {
        let pin = self.rpc(
            "preview.run.pin",
            json!({"plannedStartNs":50,"plannedEndNs":200}),
        );
        assert_eq!(pin["plannedEndNs"], 200);
        let stopped = self.rpc("preview.run.stop", json!({}));
        assert_eq!(stopped["keepalive"], false);
        let reopened = self.rpc("preview.run.summary", json!({"dir":stopped["dir"]}));
        assert_eq!(reopened, stopped["summary"]);
        assert_eq!(reopened["pinnedWindows"][0]["missingPostWindow"], true);
        eprintln!("pin 50..200; sealed & reopened, missingPostWindow=true");
    }

    fn check_stop(&mut self, reason: &str) {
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

#[test]
fn synchronous_cancel_and_seal_do_not_wait_for_the_actor_or_replay() {
    let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
        return;
    };
    rig.start_run();
    rig.ok("stepOut", json!({}));
    let step = rig.seq;
    rig.wait(Point::Running);
    let before = rig.ops();
    let phase = rig.preview.broker().phase();
    rig.conflicts();
    rig.seal();
    for command in [
        "next",
        "stepIn",
        "continue",
        "restart",
        "haltd/reload",
        "writeMemory",
        "setVariable",
        "setBreakpoints",
    ] {
        let reply = rig.request(command, json!({}));
        assert_eq!(reply["success"], false);
        assert!(
            reply["message"].as_str().unwrap().contains("queued=false"),
            "{reply}"
        );
    }
    assert_eq!(
        rig.request("cancel", json!({"requestId":step-1}))["success"],
        false
    );
    let accepted = rig.ok("cancel", json!({"requestId":step}));
    assert_eq!(accepted["haltdCancelRequested"], true);
    assert_eq!(rig.ops(), before);
    rig.release();
    rig.wait(Point::Clearing);
    let before = rig.ops();
    rig.conflicts();
    rig.ok("pause", json!({}));
    assert_eq!(rig.ops(), before);
    assert_eq!(rig.preview.broker().phase(), phase);
    assert!(rig.stops().is_empty());
    rig.release();
    rig.check_stop("pause");
    let calls = rig.controls();
    assert!(
        matches!(calls.as_slice(), [Op::Connect{..},Op::SetBp{addr,result:Ok(set)},Op::Go{..},
        Op::Halt{..},Op::ClearBp{handle,result:Ok(())}] if set==handle && *addr==rig.ret)
    );
    assert_eq!(rig.preview.broker().active_grants()[0].version, 0);
    assert!(rig.preview.broker().audit_log().iter().any(|e|
        matches!(e.outcome, FeedbackOutcome::Cancelled{op_id} if phase==BrokerPhase::Stepping{op_id})));
    rig.ok("disconnect", json!({}));
}

#[test]
fn pause_after_placement_skips_resume_and_does_not_poison_the_next_step() {
    let Some(mut rig) = Rig::new(&[Point::Placed]) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.wait(Point::Placed);
    rig.ok("pause", json!({}));
    rig.release();
    rig.check_stop("pause");
    assert!(
        matches!(rig.controls().as_slice(),[Op::Connect{..},Op::SetBp{result:Ok(set),..},
        Op::ClearBp{handle,..}] if set==handle)
    );
    for (cmd, id) in [("next", 3), ("stepIn", 4)] {
        rig.ok(cmd, json!({}));
        assert_eq!(rig.event("stopped")["reason"], "step");
        assert_eq!(rig.status()["activeStopId"], id);
    }
    assert_eq!(rig.stops(), [2, 3, 4]);
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|op| matches!(op, Op::Step { .. }))
            .count(),
        2
    );
    rig.ok("disconnect", json!({}));
}

#[test]
fn detached_pause_and_targeted_cancel_are_scoped_to_one_operation() {
    let Some(mut rig) = Rig::new(&[Point::Clearing]) else {
        return;
    };
    rig.start_run();
    rig.ok("stepOut", json!({}));
    let first = rig.seq;
    let phase = rig.preview.broker().phase();
    rig.event("continued");
    let status = rig.status();
    assert_eq!(status["phase"], "stepping");
    assert!(status["activeStopId"].is_null());
    assert_eq!(rig.preview.broker().phase(), phase);
    rig.conflicts();
    assert_eq!(rig.request("continue", json!({}))["success"], false);
    rig.ok("pause", json!({}));
    rig.wait(Point::Clearing);
    let before = rig.ops();
    rig.ok("cancel", json!({"requestId":first}));
    rig.seal();
    rig.conflicts();
    assert_eq!(rig.ops(), before);
    rig.release();
    rig.check_stop("pause");
    rig.ok("stepOut", json!({}));
    let second = rig.seq;
    assert_ne!(rig.preview.broker().phase(), phase);
    rig.event("continued");
    assert_eq!(
        rig.request("cancel", json!({"requestId":first}))["success"],
        false
    );
    assert_eq!(rig.status()["phase"], "stepping");
    rig.ok("cancel", json!({"requestId":second}));
    assert_eq!(rig.event("stopped")["reason"], "pause");
    rig.ok("pause", json!({}));
    assert_eq!(rig.status()["phase"], "idle");
    assert_eq!(rig.stops(), [2, 3]);
    assert_eq!(
        rig.controls()
            .iter()
            .filter(|op| matches!(op, Op::ClearBp { .. }))
            .count(),
        2
    );
    rig.ok("disconnect", json!({}));
}

#[test]
fn detached_natural_hit_racing_pause_reports_one_step() {
    let Some(mut rig) = Rig::new(&[Point::Clearing]) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.event("continued");
    let ret = rig.ret;
    rig.handle
        .call_blocking(Priority::P0, move |p| {
            p.write_core_reg(Reg::PC, ret)?;
            p.halt()
        })
        .unwrap()
        .unwrap();
    rig.wait(Point::Clearing);
    rig.ok("pause", json!({}));
    rig.release();
    rig.check_stop("step");
    assert!(matches!(
        rig.controls().as_slice(),
        [
            Op::Connect { .. },
            Op::SetBp { .. },
            Op::Go { .. },
            Op::Halt { .. },
            Op::ClearBp { .. }
        ]
    ));
    rig.ok("disconnect", json!({}));
}

#[test]
fn disconnect_and_eof_hold_ownership_through_cleanup_including_keepalive() {
    for eof in [false, true] {
        let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
            return;
        };
        rig.start_run();
        let stamp = rig.preview.broker().stamp();
        rig.ok("stepOut", json!({}));
        rig.wait(Point::Running);
        if eof {
            rig.socket.get_mut().shutdown(Shutdown::Write).unwrap();
            rig.release();
        } else {
            rig.release();
            rig.event("continued");
            rig.send("disconnect", json!({}));
        }
        rig.wait(Point::Clearing);
        assert_eq!(rig.preview.broker().stamp(), stamp);
        assert!(rig.preview.broker().owner().is_some());
        rig.conflicts();
        if eof {
            rig.seal();
        }
        rig.release();
        if !eof {
            let response = rig.response();
            assert_eq!(response["body"]["explicitRunKeptAlive"], true, "{response}");
        }
        assert!(read_message(&mut rig.socket).unwrap().is_none());
        assert!(rig.preview.broker().owner().is_none());
        assert_ne!(rig.preview.broker().stamp(), stamp);
        assert!(rig.preview.broker().active_grants().is_empty());
        assert_eq!(rig.preview.broker().phase(), BrokerPhase::Idle);
        assert!(rig.stops().is_empty());
        let ops = rig.controls();
        assert_eq!(
            ops.iter()
                .filter(|op| matches!(op, Op::ClearBp { .. }))
                .count(),
            1
        );
        assert!(matches!(ops.last(), Some(Op::Go { .. })));
        if !eof {
            assert!(rig.preview.has_explicit_run_keepalive());
            rig.seal();
        }
    }
}

#[test]
fn rejected_admission_keeps_the_stop_and_never_enters_the_engine() {
    let Some(mut rig) = Rig::new(&[]) else {
        return;
    };
    rig.preview.begin_reload().unwrap();
    let reply = rig.request("stepOut", json!({}));
    assert_eq!(reply["success"], false);
    assert_eq!(rig.status()["activeStopId"], 1);
    assert!(rig.stops().is_empty());
    assert!(matches!(rig.controls().as_slice(), [Op::Connect { .. }]));
    rig.preview
        .complete_reload(rig.preview.broker().target(), vec![])
        .unwrap();
    rig.ok("disconnect", json!({}));
}

#[test]
fn o2_long_line_partial_escape_placement_unwinds_the_successful_prefix() {
    let Some(mut rig) = Rig::with_target(&[], "long_line", Some(1), false) else {
        return;
    };
    rig.ok("next", json!({}));
    rig.check_stop("pause");
    assert!(matches!(rig.controls().as_slice(), [Op::Connect{..},
        Op::SetBp{result:Ok(set),..},Op::ClearBp{handle,result:Ok(())}] if set==handle));
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|op| matches!(op, Op::Step { .. }))
            .count(),
        64
    );
    rig.ok("disconnect", json!({}));
}

#[test]
fn detached_cleanup_preserves_a_replaced_raw_comparator() {
    use engine::coresight::fpb::FP_COMP0;
    use probe_api::ProbeBackendExt;
    let Some(mut rig) = Rig::with_target(&[], "leaf", None, true) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.event("continued");
    let ret = rig.ret;
    let foreign = 0x0800_0f01;
    rig.handle
        .call_blocking(Priority::P0, move |p| {
            assert_eq!(p.read_u32(FP_COMP0)?, ret | 1);
            p.write_u32(FP_COMP0, foreign)
        })
        .unwrap()
        .unwrap();
    rig.ok("pause", json!({}));
    rig.check_stop("pause");
    let remaining = rig
        .handle
        .call_blocking(Priority::P0, |p| p.read_u32(FP_COMP0))
        .unwrap()
        .unwrap();
    assert_eq!(remaining, foreign);
    rig.ok("disconnect", json!({}));
}

#[test]
fn terminate_then_disconnect_does_not_repeat_cleanup_or_stop() {
    let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
        return;
    };
    rig.start_run();
    rig.ok("stepOut", json!({}));
    rig.wait(Point::Running);
    rig.send("terminate", json!({}));
    rig.release();
    rig.wait(Point::Clearing);
    rig.conflicts();
    rig.release();
    assert_eq!(rig.response()["success"], true);
    rig.event("terminated");
    rig.ok("terminate", json!({}));
    rig.ok("disconnect", json!({}));
    assert_eq!(
        rig.events
            .iter()
            .filter(|m| m["event"] == "terminated")
            .count(),
        1
    );
    assert!(rig.stops().is_empty());
    assert_eq!(
        rig.controls()
            .iter()
            .filter(|op| matches!(op, Op::ClearBp { .. }))
            .count(),
        1
    );
    assert!(rig.preview.has_explicit_run_keepalive());
    rig.seal();
}
