//! P0-06a (M2a) parity and stop-semantics integration tests:
//! - Original breakpoints (function, conditional, shallow-unwind reset), Watch
//!   (`evaluate`, struct expansion, `setVariable`, `dataBreakpointInfo`, DWT
//!   watchpoints), and stack-frame unwinding over real DAP framing + `Session`.
//! - Stop-scoped handle lifetime: different `stop_id`s never reuse `frameId` or
//!   `variablesReference`, explicit stale `frameId` is rejected rather than
//!   silently downgraded to global scope, while frameless global Watch still
//!   works while running.
//! - External debugger step/resume while halted advances `stop_id` / invalidates
//!   prior frames.
//! - Foreign hardware FPB breakpoints AND foreign DWT watchpoints are preserved
//!   across set/clear and foreign DWT hits report External instead of our own ID.

use crate::p0_05_common;

use std::io::{BufRead, BufReader, Read};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine::coresight::dwt::{
    DWT_COMP0, DWT_FUNCTION_OFFSET, DWT_FUNCTION_READ, DWT_FUNCTION_WRITE, DWT_MASK_OFFSET,
    DWT_STRIDE,
};
use engine::coresight::fpb::{FP_COMP0, FP_CTRL, FP_CTRL_ENABLE, FP_CTRL_KEY};
use engine::coresight::regs::{DFSR_BKPT, DFSR_DWTTRAP};
use engine::project::ProjectConfig;
use engine::session::{LaunchOptions, Session, MAIN_THREAD};
use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, CallStats, ConnectCfg, FlashBackend, HssApi,
    Interface, ProbeBackend, ProbeBackendExt, ProbeCapabilities, ProbeConfig, ProbeInfo, ProbeKind,
    Reg, ResetKind, Result as ProbeResult, RttApi, SwoApi, TargetInfo,
};
use probe_mock::MockProbe;
use sampler::Sampler;
use serde_json::{json, Value};
use server::dap::{Client, Dap};
use symbols::{LoadOptions, SymbolDb};
use tsdb::Tsdb;

use p0_05_common::Scratch;

const FIXTURE_C: &str = r#"
#include <stdint.h>

typedef struct {
    float kp;
    float ki;
} Pid;

volatile uint32_t g_cond = 0;
volatile uint32_t g_watched = 123;
volatile Pid g_pid = { 1.5f, 0.25f };

__attribute__((naked, noinline)) void inner_b(uint32_t arg) {
    (void)arg;
    __asm__ volatile(
        "nop\n"
        "bx lr\n"
    );
}

__attribute__((naked, noinline)) void outer_a(void) {
    __asm__ volatile(
        "push {r7, lr}\n"
        "movs r0, #41\n"
        "bl inner_b\n"
        "pop {r7, pc}\n"
    );
}

void entry(void) {
    outer_a();
    for (;;) {
    }
}
"#;

#[derive(Clone)]
struct SharedMock {
    inner: Arc<Mutex<MockProbe>>,
    info: Arc<Mutex<ProbeInfo>>,
}

impl SharedMock {
    fn new(inner: Arc<Mutex<MockProbe>>) -> Self {
        let info = inner.lock().unwrap().info();
        Self {
            inner,
            info: Arc::new(Mutex::new(info)),
        }
    }

    fn set_kind(&self, kind: ProbeKind) {
        self.info.lock().unwrap().kind = kind;
    }
}

impl ProbeBackend for SharedMock {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        probe_api::CoreArchitecture::CortexM
    }
    fn info(&self) -> ProbeInfo {
        self.info.lock().unwrap().clone()
    }
    fn capabilities(&self) -> ProbeCapabilities {
        self.inner.lock().unwrap().capabilities()
    }
    fn connect(&mut self, cfg: &ConnectCfg) -> ProbeResult<TargetInfo> {
        self.inner.lock().unwrap().connect(cfg)
    }
    fn disconnect(&mut self) -> ProbeResult<()> {
        self.inner.lock().unwrap().disconnect()
    }
    fn halt(&mut self) -> ProbeResult<()> {
        self.inner.lock().unwrap().halt()
    }
    fn resume(&mut self) -> ProbeResult<()> {
        self.inner.lock().unwrap().resume()
    }
    fn step_instr(&mut self) -> ProbeResult<()> {
        self.inner.lock().unwrap().step_instr()
    }
    fn reset(&mut self, kind: ResetKind, halt: bool) -> ProbeResult<()> {
        self.inner.lock().unwrap().reset(kind, halt)
    }
    fn is_halted(&mut self) -> ProbeResult<bool> {
        self.inner.lock().unwrap().is_halted()
    }
    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> ProbeResult<()> {
        self.inner.lock().unwrap().read_core_regs(ids, out)
    }
    fn write_core_reg(&mut self, id: Reg, v: u32) -> ProbeResult<()> {
        self.inner.lock().unwrap().write_core_reg(id, v)
    }
    fn read_mem(&mut self, addr: u32, buf: &mut [u8], w: AccessWidth) -> ProbeResult<()> {
        self.inner.lock().unwrap().read_mem(addr, buf, w)
    }
    fn write_mem(&mut self, addr: u32, data: &[u8], w: AccessWidth) -> ProbeResult<()> {
        self.inner.lock().unwrap().write_mem(addr, data, w)
    }
    fn flash_backend(&mut self) -> Option<&mut dyn FlashBackend> {
        None
    }
    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        if self.inner.lock().unwrap().breakpoint_hook().is_some() {
            Some(self)
        } else {
            None
        }
    }
    fn hss(&mut self) -> Option<&mut dyn HssApi> {
        None
    }
    fn rtt(&mut self) -> Option<&mut dyn RttApi> {
        None
    }
    fn swo(&mut self) -> Option<&mut dyn SwoApi> {
        None
    }
    fn call_stats(&self) -> CallStats {
        self.inner.lock().unwrap().call_stats()
    }
}

impl BreakpointHook for SharedMock {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> ProbeResult<BpHandle> {
        self.inner
            .lock()
            .unwrap()
            .breakpoint_hook()
            .expect("hook")
            .set_bp(addr, kind)
    }
    fn clear_bp(&mut self, handle: BpHandle) -> ProbeResult<()> {
        self.inner
            .lock()
            .unwrap()
            .breakpoint_hook()
            .expect("hook")
            .clear_bp(handle)
    }
}

struct Fixture {
    _scratch: Scratch,
    elf: PathBuf,
    outer_pc: u32,
    inner_pc: u32,
    watched_addr: u32,
    pid_addr: u32,
}

fn build_fixture(label: &str) -> Option<Fixture> {
    let scratch = Scratch::new(label);
    let src = scratch.path().join("p0_06a.c");
    let elf = scratch.path().join("p0_06a.elf");
    std::fs::write(&src, FIXTURE_C).unwrap();
    let ok = Command::new("arm-none-eabi-gcc")
        .args([
            "-mcpu=cortex-m3",
            "-mthumb",
            "-O0",
            "-g",
            "-gdwarf-5",
            "-nostdlib",
            "-Wl,-e,entry",
            "-Wl,-Ttext=0x08000000",
            "-Wl,-Tdata=0x20000000",
            "-Wl,-Tbss=0x20001000",
        ])
        .arg(&src)
        .arg("-o")
        .arg(&elf)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        return None;
    }
    let db = SymbolDb::load(
        &elf,
        &LoadOptions {
            cache_dir: None,
            no_cache: true,
        },
    )
    .expect("load fixture ELF");
    let outer_pc = db.functions("outer_a")[0].low;
    let inner_pc = db.functions("inner_b")[0].low;
    let watched_addr = db
        .all_globals()
        .into_iter()
        .find(|g| g.name == "g_watched")
        .expect("g_watched")
        .addr;
    let pid_addr = db
        .all_globals()
        .into_iter()
        .find(|g| g.name == "g_pid")
        .expect("g_pid")
        .addr;
    Some(Fixture {
        _scratch: scratch,
        elf,
        outer_pc,
        inner_pc,
        watched_addr,
        pid_addr,
    })
}

fn setup_mock(fx: &Fixture) -> Arc<Mutex<MockProbe>> {
    let mut mock = MockProbe::new();
    let mut ram = vec![0u8; 0x2000];
    let watched_off = (fx.watched_addr - 0x2000_0000) as usize;
    ram[watched_off..watched_off + 4].copy_from_slice(&123_u32.to_le_bytes());
    let pid_off = (fx.pid_addr - 0x2000_0000) as usize;
    ram[pid_off..pid_off + 4].copy_from_slice(&1.5_f32.to_le_bytes());
    ram[pid_off + 4..pid_off + 8].copy_from_slice(&0.25_f32.to_le_bytes());
    // Saved frame for outer_a: pushed {r7, lr=0} at sp = 0x2000_1ff0.
    ram[0x1ff0..0x1ff4].copy_from_slice(&0x2000_1ff8_u32.to_le_bytes());
    ram[0x1ff4..0x1ff8].copy_from_slice(&0_u32.to_le_bytes());
    mock.add_region(0x2000_0000, ram);
    mock.mock_external_halt(fx.outer_pc + 4, 0);
    mock.set_reg(Reg::R(13), 0x2000_1ff0);
    mock.set_reg(Reg::R(14), 0);
    mock.set_reg(Reg::Xpsr, 0x0100_0000);
    Arc::new(Mutex::new(mock))
}

fn launch_opts(elf: &Path) -> LaunchOptions {
    LaunchOptions {
        connect: ConnectCfg {
            device: "Cortex-M3".to_owned(),
            interface: Interface::Swd,
            speed_khz: 4000,
            workspace: None,
        },
        probe: ProbeConfig::default(),
        elf: elf.to_path_buf(),
        project: ProjectConfig::default(),
        workspace: None,
    }
}

struct DapHarness {
    dap: Dap,
    reader: BufReader<TcpStream>,
    seq: i64,
    events: Vec<Value>,
}

impl DapHarness {
    fn new(session: Session) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind dap loopback");
        let addr = listener.local_addr().unwrap();
        let client_stream = TcpStream::connect(addr).expect("connect dap loopback");
        let (server_stream, _) = listener.accept().expect("accept dap loopback");
        client_stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let tsdb = Arc::new(Tsdb::with_capacity(1024));
        let sampler = Sampler::new(tsdb);
        let dap = Dap::new(
            Client::new(server_stream),
            Some(session),
            Arc::new(AtomicBool::new(false)),
            sampler,
        );
        Self {
            dap,
            reader: BufReader::new(client_stream),
            seq: 1,
            events: Vec::new(),
        }
    }

    fn read_msg(&mut self) -> Value {
        let mut content_len: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).expect("read dap header");
            assert!(n > 0, "unexpected EOF on DAP loopback");
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                if k.eq_ignore_ascii_case("Content-Length") {
                    content_len = v.trim().parse().ok();
                }
            }
        }
        let mut body = vec![0u8; content_len.expect("Content-Length")];
        self.reader.read_exact(&mut body).expect("read dap body");
        serde_json::from_slice(&body).expect("parse dap json")
    }

    fn drain_pending_events(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        loop {
            let has_data = if !self.reader.buffer().is_empty() {
                true
            } else {
                self.reader.get_ref().set_nonblocking(true).unwrap();
                let mut peek = [0u8; 1];
                let ok = matches!(self.reader.get_ref().peek(&mut peek), Ok(n) if n > 0);
                self.reader.get_ref().set_nonblocking(false).unwrap();
                ok
            };
            if !has_data {
                break;
            }
            let msg = self.read_msg();
            if msg["type"] == "event" {
                out.push(msg);
            }
        }
        self.events.extend(out.iter().cloned());
        out
    }

    fn request(&mut self, command: &str, arguments: Value) -> Value {
        let seq = self.seq;
        self.seq += 1;
        self.dap.handle(&json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }));
        loop {
            let msg = self.read_msg();
            if msg["type"] == "event" {
                self.events.push(msg);
                continue;
            }
            if msg["type"] == "response" && msg["request_seq"] == json!(seq) {
                return msg;
            }
        }
    }

    fn poll(&mut self) -> Vec<Value> {
        self.dap.poll();
        self.drain_pending_events()
    }
}

#[test]
fn p0_06a_stop_id_prevents_frame_and_variable_reuse_across_stops_and_running_eval() {
    let Some(fx) = build_fixture("p0-06a-stopid") else {
        return;
    };
    let mock = setup_mock(&fx);
    let session = Session::start(
        Box::new(SharedMock::new(mock.clone())),
        launch_opts(&fx.elf),
    )
    .expect("start session");
    let mut h = DapHarness::new(session);

    // Stop #1 via Observe configurationDone on halted target.
    assert_eq!(
        h.request("configurationDone", json!({}))["success"],
        json!(true)
    );
    let evs = h.drain_pending_events();
    let stop1 = evs
        .iter()
        .find(|e| e["event"] == "stopped")
        .expect("initial stop event");
    assert_eq!(stop1["body"]["haltdStopId"], json!(1));

    let st1 = h.request("stackTrace", json!({"threadId": MAIN_THREAD}));
    assert_eq!(st1["success"], json!(true));
    assert_eq!(st1["body"]["haltdStopId"], json!(1));
    let f1 = st1["body"]["stackFrames"][0]["id"].as_i64().unwrap();
    assert_eq!(st1["body"]["stackFrames"][0]["name"], json!("outer_a"));

    let sc1 = h.request("scopes", json!({"frameId": f1}));
    assert_eq!(sc1["success"], json!(true));
    let v1 = sc1["body"]["scopes"][0]["variablesReference"]
        .as_i64()
        .unwrap();
    assert_eq!(
        h.request("variables", json!({"variablesReference": v1}))["success"],
        json!(true)
    );
    let ev_halted = h.request(
        "evaluate",
        json!({"expression": "g_watched", "frameId": f1}),
    );
    assert_eq!(ev_halted["success"], json!(true));
    assert_eq!(ev_halted["body"]["result"], json!("123"));

    // Place breakpoint on inner_b, then resume.
    let bps = h.request(
        "setFunctionBreakpoints",
        json!({"breakpoints": [{"name": "inner_b"}]}),
    );
    assert_eq!(bps["body"]["breakpoints"][0]["verified"], json!(true));
    let bp_id = bps["body"]["breakpoints"][0]["id"].as_i64().unwrap();
    let bp_pc = mock.lock().unwrap().breakpoints()[0].0;

    assert_eq!(
        h.request("continue", json!({"threadId": MAIN_THREAD}))["success"],
        json!(true)
    );

    // While running: stackTrace fails, ALL stop-1 frame/variable handles are rejected
    // (explicit stale frameId MUST NOT silently downgrade to global), while frameless
    // global Watch + expansion still works!
    assert_eq!(
        h.request("stackTrace", json!({"threadId": MAIN_THREAD}))["success"],
        json!(false)
    );
    assert_eq!(
        h.request("scopes", json!({"frameId": f1}))["success"],
        json!(false)
    );
    assert_eq!(
        h.request("variables", json!({"variablesReference": v1}))["success"],
        json!(false)
    );
    assert_eq!(
        h.request(
            "evaluate",
            json!({"expression": "g_watched", "frameId": f1})
        )["success"],
        json!(false)
    );
    assert_eq!(
        h.request(
            "dataBreakpointInfo",
            json!({"name": "g_watched", "frameId": f1})
        )["success"],
        json!(false)
    );

    let live_watch = h.request("evaluate", json!({"expression": "g_watched"}));
    assert_eq!(live_watch["success"], json!(true));
    assert_eq!(live_watch["body"]["result"], json!("123"));

    let live_struct = h.request("evaluate", json!({"expression": "g_pid"}));
    assert_eq!(live_struct["success"], json!(true));
    let run_ref = live_struct["body"]["variablesReference"].as_i64().unwrap();
    assert!(run_ref > v1);
    assert_eq!(
        h.request("variables", json!({"variablesReference": run_ref}))["success"],
        json!(true)
    );

    // Stop #2: hit breakpoint in inner_b.
    {
        let mut m = mock.lock().unwrap();
        m.mock_external_halt(bp_pc, DFSR_BKPT);
        m.mock_set_reg(Reg::R(14), (fx.outer_pc + 8) | 1);
    }
    let stop2_evs = h.poll();
    let stop2 = stop2_evs
        .iter()
        .find(|e| e["event"] == "stopped")
        .expect("stop #2 event");
    assert_eq!(stop2["body"]["reason"], json!("breakpoint"));
    assert_eq!(stop2["body"]["haltdStopId"], json!(2));
    assert_eq!(stop2["body"]["hitBreakpointIds"], json!([bp_id]));

    let st2 = h.request("stackTrace", json!({"threadId": MAIN_THREAD}));
    assert_eq!(st2["success"], json!(true));
    assert_eq!(st2["body"]["haltdStopId"], json!(2));
    let f2 = st2["body"]["stackFrames"][0]["id"].as_i64().unwrap();
    assert!(
        f2 > f1,
        "frameId must never be reused across stops: f1={f1}, f2={f2}"
    );
    assert_eq!(st2["body"]["stackFrames"][0]["name"], json!("inner_b"));
    assert_eq!(st2["body"]["stackFrames"][1]["name"], json!("outer_a"));

    // Late requests carrying Stop #1 handles or running-time handles MUST all fail at Stop #2!
    assert_eq!(
        h.request("scopes", json!({"frameId": f1}))["success"],
        json!(false)
    );
    assert_eq!(
        h.request(
            "evaluate",
            json!({"expression": "g_watched", "frameId": f1})
        )["success"],
        json!(false)
    );
    assert_eq!(
        h.request("variables", json!({"variablesReference": v1}))["success"],
        json!(false)
    );
    assert_eq!(
        h.request("variables", json!({"variablesReference": run_ref}))["success"],
        json!(false)
    );

    // Fresh Stop #2 frame and scopes succeed with strictly newer handles.
    let sc2 = h.request("scopes", json!({"frameId": f2}));
    assert_eq!(sc2["success"], json!(true));
    let v2 = sc2["body"]["scopes"][0]["variablesReference"]
        .as_i64()
        .unwrap();
    assert!(v2 > run_ref);
    let ev2 = h.request("evaluate", json!({"expression": "g_pid.kp", "frameId": f2}));
    assert_eq!(ev2["success"], json!(true));
    assert_eq!(ev2["body"]["result"], json!("1.5"));
}

#[test]
fn p0_06a_external_step_and_resume_advance_stop_id_and_invalidate_old_frames() {
    let Some(fx) = build_fixture("p0-06a-ext") else {
        return;
    };
    let mock = setup_mock(&fx);
    let session = Session::start(
        Box::new(SharedMock::new(mock.clone())),
        launch_opts(&fx.elf),
    )
    .expect("start session");
    let mut h = DapHarness::new(session);

    assert_eq!(
        h.request("configurationDone", json!({}))["success"],
        json!(true)
    );
    let _ = h.drain_pending_events();
    let st1 = h.request("stackTrace", json!({"threadId": MAIN_THREAD}));
    assert_eq!(st1["body"]["haltdStopId"], json!(1));
    let f1 = st1["body"]["stackFrames"][0]["id"].as_i64().unwrap();

    // External debugger steps core into inner_b while halted.
    {
        let mut m = mock.lock().unwrap();
        m.mock_set_stale_read_regs(true);
        m.mock_external_halt(fx.inner_pc, 0);
        m.mock_set_reg(Reg::R(14), (fx.outer_pc + 8) | 1);
    }
    let moved_evs = h.poll();
    let stop2 = moved_evs
        .iter()
        .find(|e| e["event"] == "stopped")
        .expect("external move stop event");
    assert_eq!(stop2["body"]["reason"], json!("pause"));
    assert_eq!(stop2["body"]["haltdStopId"], json!(2));

    // Old frame from Stop #1 is now stale; Stop #2 unwinds [inner_b, outer_a].
    assert_eq!(
        h.request("scopes", json!({"frameId": f1}))["success"],
        json!(false)
    );
    let st2 = h.request("stackTrace", json!({"threadId": MAIN_THREAD}));
    assert_eq!(st2["body"]["haltdStopId"], json!(2));
    let f2 = st2["body"]["stackFrames"][0]["id"].as_i64().unwrap();
    assert!(f2 > f1);
    assert_eq!(st2["body"]["stackFrames"][0]["name"], json!("inner_b"));
    assert_eq!(st2["body"]["stackFrames"][1]["name"], json!("outer_a"));

    // External debugger resumes core while halted -> continued emitted & f2 invalidated.
    mock.lock().unwrap().mock_external_resume();
    let res_evs = h.poll();
    assert!(res_evs.iter().any(|e| e["event"] == "continued"));
    assert_eq!(
        h.request("scopes", json!({"frameId": f2}))["success"],
        json!(false)
    );
}

#[test]
fn p0_06a_preserves_foreign_fpb_breakpoints_and_foreign_dwt_watchpoints() {
    let Some(fx) = build_fixture("p0-06a-foreign") else {
        return;
    };
    let mock = setup_mock(&fx);
    let foreign_fpb_0 = 0x0800_a001_u32;
    let foreign_dwt_0_addr = 0x2000_0900_u32;
    {
        let mut m = mock.lock().unwrap();
        m.set_use_breakpoint_hook(false);
        m.mock_set_fpb_config(1, 4);
        m.write_u32(FP_CTRL, FP_CTRL_KEY | FP_CTRL_ENABLE).unwrap();
        m.write_u32(FP_COMP0, foreign_fpb_0).unwrap();
        // Pre-existing foreign DWT watchpoint in slot 0.
        m.write_u32(DWT_COMP0, foreign_dwt_0_addr).unwrap();
        m.write_u32(DWT_COMP0 + DWT_MASK_OFFSET, 2).unwrap();
        m.write_u32(DWT_COMP0 + DWT_FUNCTION_OFFSET, DWT_FUNCTION_WRITE)
            .unwrap();
    }
    let shared = SharedMock::new(mock.clone());
    shared.set_kind(ProbeKind::ProbeRs);
    let session = Session::start(Box::new(shared), launch_opts(&fx.elf)).expect("start session");
    let mut h = DapHarness::new(session);

    assert_eq!(
        h.request("configurationDone", json!({}))["success"],
        json!(true)
    );
    let init_evs = h.drain_pending_events();
    let has_warn = init_evs.iter().any(|e| {
        e["event"] == "output"
            && e["body"]["output"]
                .as_str()
                .is_some_and(|s| s.contains("1 FPB, 1 DWT"))
    });
    assert!(
        has_warn,
        "expected pre-existing (1 FPB, 1 DWT) warning: {init_evs:?}"
    );

    // Place our function BP (slot 1, leaving foreign slot 0 intact) and data BP (DWT slot 1).
    let bps = h.request(
        "setFunctionBreakpoints",
        json!({"breakpoints": [{"name": "inner_b"}]}),
    );
    assert_eq!(bps["body"]["breakpoints"][0]["verified"], json!(true));

    let info = h.request("dataBreakpointInfo", json!({"name": "g_watched"}));
    assert_eq!(info["success"], json!(true));
    let data_id = info["body"]["dataId"].as_str().unwrap().to_owned();
    let wps = h.request(
        "setDataBreakpoints",
        json!({"breakpoints": [{"dataId": data_id, "accessType": "write"}]}),
    );
    assert_eq!(wps["body"]["breakpoints"][0]["verified"], json!(true));
    let wp_id = wps["body"]["breakpoints"][0]["id"].as_i64().unwrap();

    // 1. Foreign DWT comparator 0 fires -> MUST report External ("pause"), NOT our data BP!
    assert_eq!(
        h.request("continue", json!({"threadId": MAIN_THREAD}))["success"],
        json!(true)
    );
    {
        let mut m = mock.lock().unwrap();
        m.mock_trigger_dwt_match(0);
        m.mock_external_halt(fx.outer_pc + 4, DFSR_DWTTRAP);
    }
    let foreign_evs = h.poll();
    let foreign_stop = foreign_evs
        .iter()
        .find(|e| e["event"] == "stopped")
        .expect("foreign dwt stop");
    assert_eq!(foreign_stop["body"]["reason"], json!("pause"));
    assert!(foreign_stop["body"].get("hitBreakpointIds").is_none());

    // 2. Our DWT comparator 1 fires -> reports "data breakpoint" with our wp_id.
    assert_eq!(
        h.request("continue", json!({"threadId": MAIN_THREAD}))["success"],
        json!(true)
    );
    {
        let mut m = mock.lock().unwrap();
        m.mock_trigger_dwt_match(1);
        m.mock_external_halt(fx.outer_pc + 4, DFSR_DWTTRAP);
    }
    let owned_evs = h.poll();
    let owned_stop = owned_evs
        .iter()
        .find(|e| e["event"] == "stopped")
        .expect("owned dwt stop");
    assert_eq!(owned_stop["body"]["reason"], json!("data breakpoint"));
    assert_eq!(owned_stop["body"]["hitBreakpointIds"], json!([wp_id]));

    // 3. External debugger overwrites our FPB slot 1 and DWT slot 1; clearing our
    //    breakpoints MUST NOT erase ANY foreign FPB or DWT slot!
    let foreign_fpb_1 = 0x0800_b001_u32;
    let foreign_dwt_1_addr = 0x2000_0a00_u32;
    {
        let mut m = mock.lock().unwrap();
        m.write_u32(FP_COMP0 + 4, foreign_fpb_1).unwrap();
        m.write_u32(DWT_COMP0 + DWT_STRIDE, foreign_dwt_1_addr)
            .unwrap();
        m.write_u32(DWT_COMP0 + DWT_STRIDE + DWT_MASK_OFFSET, 2)
            .unwrap();
        m.write_u32(
            DWT_COMP0 + DWT_STRIDE + DWT_FUNCTION_OFFSET,
            DWT_FUNCTION_READ,
        )
        .unwrap();
    }
    assert_eq!(
        h.request("setFunctionBreakpoints", json!({"breakpoints": []}))["success"],
        json!(true)
    );
    assert_eq!(
        h.request("setDataBreakpoints", json!({"breakpoints": []}))["success"],
        json!(true)
    );

    let mut m = mock.lock().unwrap();
    assert_eq!(m.mock_fp_comp(0), foreign_fpb_0);
    assert_eq!(m.mock_fp_comp(1), foreign_fpb_1);
    assert_eq!(m.read_u32(DWT_COMP0).unwrap(), foreign_dwt_0_addr);
    assert_eq!(
        m.read_u32(DWT_COMP0 + DWT_FUNCTION_OFFSET).unwrap(),
        DWT_FUNCTION_WRITE
    );
    assert_eq!(
        m.read_u32(DWT_COMP0 + DWT_STRIDE).unwrap(),
        foreign_dwt_1_addr
    );
    assert_eq!(
        m.read_u32(DWT_COMP0 + DWT_STRIDE + DWT_FUNCTION_OFFSET)
            .unwrap(),
        DWT_FUNCTION_READ
    );
}

#[test]
fn p0_06a_conditional_bp_full_stack_and_watch_mutation_parity() {
    let Some(fx) = build_fixture("p0-06a-cond-watch") else {
        return;
    };
    let mock = setup_mock(&fx);
    let session = Session::start(
        Box::new(SharedMock::new(mock.clone())),
        launch_opts(&fx.elf),
    )
    .expect("start session");
    let mut h = DapHarness::new(session);

    assert_eq!(
        h.request("configurationDone", json!({}))["success"],
        json!(true)
    );
    let _ = h.drain_pending_events();

    let bps = h.request(
        "setFunctionBreakpoints",
        json!({"breakpoints": [{"name": "inner_b", "condition": "g_cond == 0"}]}),
    );
    assert_eq!(bps["body"]["breakpoints"][0]["verified"], json!(true));
    let bp_id = bps["body"]["breakpoints"][0]["id"].as_i64().unwrap();
    let bp_pc = mock.lock().unwrap().breakpoints()[0].0;

    assert_eq!(
        h.request("continue", json!({"threadId": MAIN_THREAD}))["success"],
        json!(true)
    );
    {
        let mut m = mock.lock().unwrap();
        m.mock_external_halt(bp_pc, DFSR_BKPT);
        m.mock_set_reg(Reg::R(14), (fx.outer_pc + 8) | 1);
    }
    let hit_evs = h.poll();
    let stop = hit_evs
        .iter()
        .find(|e| e["event"] == "stopped")
        .expect("conditional bp stop");
    assert_eq!(stop["body"]["hitBreakpointIds"], json!([bp_id]));

    let st = h.request("stackTrace", json!({"threadId": MAIN_THREAD}));
    let names: Vec<&str> = st["body"]["stackFrames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(
        names.starts_with(&["inner_b", "outer_a"]),
        "conditional BP shallow unwind must not truncate stack: {names:?}"
    );
    let f_top = st["body"]["stackFrames"][0]["id"].as_i64().unwrap();

    // Watch struct expansion + setVariable mutation parity.
    let pid_ev = h.request("evaluate", json!({"expression": "g_pid", "frameId": f_top}));
    assert_eq!(pid_ev["success"], json!(true));
    let pid_ref = pid_ev["body"]["variablesReference"].as_i64().unwrap();
    assert!(pid_ref > 0);
    let children = h.request("variables", json!({"variablesReference": pid_ref}));
    assert_eq!(children["success"], json!(true));
    let child_names: Vec<&str> = children["body"]["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(child_names, vec!["kp", "ki"]);

    let mutated = h.request(
        "setVariable",
        json!({"variablesReference": pid_ref, "name": "kp", "value": "2.75"}),
    );
    assert_eq!(mutated["success"], json!(true));
    assert_eq!(mutated["body"]["value"], json!("2.75"));

    let reread = h.request(
        "evaluate",
        json!({"expression": "g_pid.kp", "frameId": f_top}),
    );
    assert_eq!(reread["body"]["result"], json!("2.75"));
}
