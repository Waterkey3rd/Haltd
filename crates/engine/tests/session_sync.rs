//! Integration tests for dual-attach state sync, CoreSight DCRDR fallback,
//! hardware comparator detection, and unwind cache consistency.
#![cfg(has_arm_gcc)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use engine::breakpoints::FunctionBreakpoint;
use engine::conditions::BreakpointOptions;
use engine::project::ProjectConfig;
use engine::session::{HaltedPoll, LaunchOptions, RunState, Session, StopReason, MAIN_THREAD};
use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, CallStats, ConnectCfg, DownloadStats,
    FlashBackend, HssApi, Interface, ProbeBackend, ProbeCapabilities, ProbeConfig, ProbeError,
    ProbeInfo, ProbeKind, Progress, Reg, ResetKind, Result as ProbeResult, RttApi, SwoApi,
    TargetInfo,
};
use probe_mock::MockProbe;
use symbols::{LoadOptions, SymbolDb};

const SYNC_ELF: &str = env!("FIXTURE_SYNC");

#[path = "session_sync/flash.rs"]
mod flash;

#[derive(Clone)]
struct SharedMock(
    Arc<Mutex<MockProbe>>,
    Arc<Mutex<ProbeInfo>>,
    Arc<Mutex<flash::Script>>,
);

impl SharedMock {
    fn new(mock: Arc<Mutex<MockProbe>>) -> Self {
        let info = mock.lock().unwrap().info();
        Self(mock, Arc::new(Mutex::new(info)), Default::default())
    }
}

impl ProbeBackend for SharedMock {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        self.0.lock().unwrap().architecture()
    }
    fn info(&self) -> ProbeInfo {
        self.1.lock().unwrap().clone()
    }

    fn live_info(&mut self) -> ProbeResult<ProbeInfo> {
        let mut probe = self.0.lock().expect("mock lock");
        if probe
            .mock_disconnect_handle()
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ProbeError::NotConnected);
        }
        probe.is_halted()?;
        Ok(self.info())
    }

    fn capabilities(&self) -> ProbeCapabilities {
        self.0.lock().expect("mock lock").capabilities()
    }

    fn connect(&mut self, cfg: &ConnectCfg) -> ProbeResult<TargetInfo> {
        self.0.lock().expect("mock lock").connect(cfg)
    }

    fn reconnect(&mut self, cfg: &ConnectCfg) -> ProbeResult<TargetInfo> {
        self.connect(cfg)
    }

    fn disconnect(&mut self) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").disconnect()
    }

    fn halt(&mut self) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").halt()
    }

    fn resume(&mut self) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").resume()
    }

    fn step_instr(&mut self) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").step_instr()
    }

    fn reset(&mut self, kind: ResetKind, halt_after: bool) -> ProbeResult<()> {
        let mut script = self.2.lock().unwrap();
        script.resets += 1;
        if script.resets == script.fail_reset {
            return Err(ProbeError::Other("injected reset failure".into()));
        }
        self.0
            .lock()
            .expect("mock lock")
            .reset(kind, halt_after && !script.running)
    }

    fn is_halted(&mut self) -> ProbeResult<bool> {
        if self.2.lock().unwrap().fail_status {
            return Err(ProbeError::Other("injected status failure".into()));
        }
        self.0.lock().expect("mock lock").is_halted()
    }

    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").read_core_regs(ids, out)
    }

    fn write_core_reg(&mut self, id: Reg, v: u32) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").write_core_reg(id, v)
    }

    fn read_mem(&mut self, addr: u32, buf: &mut [u8], width: AccessWidth) -> ProbeResult<()> {
        self.0.lock().expect("mock lock").read_mem(addr, buf, width)
    }

    fn write_mem(&mut self, addr: u32, data: &[u8], width: AccessWidth) -> ProbeResult<()> {
        self.0
            .lock()
            .expect("mock lock")
            .write_mem(addr, data, width)
    }

    fn flash_backend(&mut self) -> Option<&mut dyn FlashBackend> {
        if self.2.lock().unwrap().unsupported {
            return None;
        }
        Some(self)
    }

    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        if self
            .0
            .lock()
            .expect("mock lock")
            .breakpoint_hook()
            .is_some()
        {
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
        self.0.lock().expect("mock lock").call_stats()
    }
}

impl BreakpointHook for SharedMock {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> ProbeResult<BpHandle> {
        let mut guard = self.0.lock().expect("mock lock");
        let hook = guard
            .breakpoint_hook()
            .ok_or_else(|| ProbeError::Unsupported("breakpoints".to_owned()))?;
        hook.set_bp(addr, kind)
    }

    fn clear_bp(&mut self, h: BpHandle) -> ProbeResult<()> {
        let mut guard = self.0.lock().expect("mock lock");
        let hook = guard
            .breakpoint_hook()
            .ok_or_else(|| ProbeError::Unsupported("breakpoints".to_owned()))?;
        hook.clear_bp(h)
    }
}

impl FlashBackend for SharedMock {
    fn begin_transaction(&mut self, _: &Path) -> ProbeResult<()> {
        if self.2.lock().unwrap().fail_preflight {
            return Err(ProbeError::Other("preflight identity mismatch".into()));
        }
        Ok(())
    }
    fn finish_transaction(&mut self, success: bool) -> ProbeResult<()> {
        let mut script = self.2.lock().unwrap();
        script.finished.push(success);
        if success && script.fail_final_check {
            return Err(ProbeError::Other("final identity mismatch".into()));
        }
        Ok(())
    }
    fn download(
        &mut self,
        elf_or_bin: &Path,
        progress: &dyn Fn(Progress),
    ) -> ProbeResult<DownloadStats> {
        probe_api::flash::reset_and_halt(self)?;
        let mut script = self.2.lock().unwrap();
        script.writes += 1;
        if script.fail_download {
            return Err(ProbeError::FlashFailed {
                detail: "injected verify failure".into(),
            });
        }
        let mut guard = self.0.lock().expect("mock lock");
        let flash = guard
            .flash_backend()
            .ok_or_else(|| ProbeError::Unsupported("flash download".to_owned()))?;
        flash.download(elf_or_bin, progress)
    }
}

fn launch_options() -> LaunchOptions {
    LaunchOptions {
        connect: ConnectCfg {
            device: "Cortex-M3".to_owned(),
            interface: Interface::Swd,
            speed_khz: 4000,
            workspace: None,
        },
        probe: ProbeConfig::default(),
        elf: PathBuf::from(SYNC_ELF),
        project: ProjectConfig::default(),
        workspace: None,
    }
}

fn setup_halted_at_outer(db: &SymbolDb) -> (Arc<Mutex<MockProbe>>, u32, u32) {
    let outer = db
        .functions("outer_a")
        .into_iter()
        .next()
        .expect("outer_a symbol");
    let inner = db
        .functions("inner_b")
        .into_iter()
        .next()
        .expect("inner_b symbol");

    let mut mock = MockProbe::new();
    // 16 KB RAM at 0x2000_0000 and DEMCR register (0xE000_EDFC) modified on connect.
    mock.add_region(0x2000_0000, vec![0; 0x4000]);
    mock.add_region(0xE000_EDFC, vec![0; 4]);
    mock.mock_external_halt(outer.low, 0);
    mock.set_reg(Reg::R(13), 0x2000_1F00);
    mock.set_reg(Reg::Msp, 0x2000_1F00);
    mock.set_reg(Reg::R(14), 0);
    mock.set_reg(Reg::Xpsr, 0x0100_0000);
    (Arc::new(Mutex::new(mock)), outer.low, inner.low)
}

#[test]
fn external_resume_and_halt_bypass_stale_jlink_register_cache() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, outer_pc, inner_pc) = setup_halted_at_outer(&db);
    let mut session = Session::start(Box::new(SharedMock::new(mock.clone())), launch_options())
        .expect("start session");
    assert_eq!(*session.state(), RunState::Halted);

    // Freeze read_regs cache at outer_pc, then let external debugger resume target.
    {
        let mut m = mock.lock().expect("mock lock");
        m.mock_set_stale_read_regs(true);
        m.mock_external_resume();
    }
    assert_eq!(
        session.poll_halted().expect("poll_halted"),
        HaltedPoll::ResumedExternally
    );
    assert_eq!(*session.state(), RunState::Running);

    // Simulate external debugger halting inside inner_b called from outer_a,
    // while J-Link read_regs cache still reports outer_pc and lr=0.
    {
        let mut m = mock.lock().expect("mock lock");
        m.mock_external_halt(inner_pc, 0);
        m.mock_set_reg(Reg::R(13), 0x2000_1F00);
        m.mock_set_reg(Reg::Msp, 0x2000_1F00);
        m.mock_set_reg(Reg::R(14), (outer_pc + 8) | 1);
        m.mock_set_reg(Reg::Xpsr, 0x0100_0000);
    }

    let reason = session.poll().expect("poll running");
    assert_eq!(reason, Some(StopReason::External));
    assert_eq!(*session.state(), RunState::Halted);

    let frames = session.stack_trace(MAIN_THREAD).expect("stack trace");
    let names: Vec<&str> = frames.iter().map(|f| f.name.as_str()).collect();
    assert!(
        names.starts_with(&["inner_b", "outer_a"]),
        "expected CoreSight DCRDR refresh to unwind [inner_b, outer_a], got {names:?}"
    );

    session.shutdown().expect("shutdown");
}

#[test]
fn external_step_while_halted_emits_moved_and_refreshes_stack() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, outer_pc, inner_pc) = setup_halted_at_outer(&db);
    let mut session = Session::start(Box::new(SharedMock::new(mock.clone())), launch_options())
        .expect("start session");

    let initial = session.stack_trace(MAIN_THREAD).expect("initial stack");
    assert_eq!(initial[0].name, "outer_a");

    // External debugger single-steps / moves into inner_b while probe stays halted.
    {
        let mut m = mock.lock().expect("mock lock");
        m.mock_set_stale_read_regs(true);
        m.mock_external_halt(inner_pc, 0);
        m.mock_set_reg(Reg::R(14), (outer_pc + 8) | 1);
    }

    assert_eq!(
        session.poll_halted().expect("poll halted move"),
        HaltedPoll::MovedExternally(StopReason::External)
    );
    let updated = session.stack_trace(MAIN_THREAD).expect("updated stack");
    let names: Vec<&str> = updated.iter().map(|f| f.name.as_str()).collect();
    assert!(
        names.starts_with(&["inner_b", "outer_a"]),
        "expected refreshed stack [inner_b, outer_a], got {names:?}"
    );

    session.shutdown().expect("shutdown");
}

#[test]
fn warns_when_preexisting_fpb_comparators_are_active() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, _, _) = setup_halted_at_outer(&db);
    {
        let mut m = mock.lock().expect("mock lock");
        // FP_CTRL: ENABLE=1, NUM_CODE=1 -> 0x11; FP_COMP0: ENABLE=1 -> 0x1.
        let mut fpb = vec![0u8; 16];
        fpb[0..4].copy_from_slice(&0x0000_0011u32.to_le_bytes());
        fpb[8..12].copy_from_slice(&0x0000_0001u32.to_le_bytes());
        m.add_region(0xE000_2000, fpb);
    }

    let mut session =
        Session::start(Box::new(SharedMock::new(mock)), launch_options()).expect("start session");
    let output = session.take_output().join("\n");
    assert!(
        output.contains("pre-existing hardware comparators (1 FPB, 0 DWT)"),
        "expected FPB occupancy warning in output, got: {output:?}"
    );

    session.shutdown().expect("shutdown");
}

#[test]
fn conditional_breakpoint_shallow_unwind_does_not_truncate_later_stack_trace() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, outer_pc, _inner_pc) = setup_halted_at_outer(&db);
    let mut session = Session::start(Box::new(SharedMock::new(mock.clone())), launch_options())
        .expect("start session");

    let resolved = session
        .set_function_breakpoints(&[FunctionBreakpoint {
            name: "inner_b".to_owned(),
            options: BreakpointOptions {
                condition: Some("g_cond == 0".to_owned()),
                hit_condition: None,
                log_message: None,
            },
        }])
        .expect("set conditional bp");
    assert!(
        resolved[0].verified,
        "breakpoint must resolve: {resolved:?}"
    );
    let bp_id = resolved[0].id;
    let bp_pc = {
        let mut m = mock.lock().expect("mock lock");
        let bps = m.breakpoints();
        assert!(!bps.is_empty(), "mock probe must hold breakpoint");
        m.push_halt_after_polls(1);
        bps[0].0
    };
    session.resume().expect("resume");
    {
        let mut m = mock.lock().expect("mock lock");
        m.set_reg(Reg::R(15), bp_pc);
        m.set_reg(Reg::R(14), (outer_pc + 8) | 1);
    }

    let stop = session.poll().expect("poll hit");
    assert_eq!(stop, Some(StopReason::Breakpoint(vec![bp_id])));

    let frames = session.stack_trace(MAIN_THREAD).expect("stack trace");
    let names: Vec<&str> = frames.iter().map(|f| f.name.as_str()).collect();
    assert!(
        names.starts_with(&["inner_b", "outer_a"]),
        "shallow_unwind must be reset so full stack is returned, got {names:?}"
    );

    session.shutdown().expect("shutdown");
}

#[test]
fn external_fpb_changes_invalidate_once_without_erasing_foreign_slots() {
    use engine::coresight::fpb::FP_COMP0;
    use probe_api::ProbeExt;

    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).unwrap();
    let (mock, _, _) = setup_halted_at_outer(&db);
    {
        let mut m = mock.lock().unwrap();
        m.set_use_breakpoint_hook(false);
        m.mock_set_fpb_config(1, 4);
    }
    let probe = SharedMock::new(mock.clone());
    probe.1.lock().unwrap().kind = ProbeKind::ProbeRs;
    let mut session = Session::start(Box::new(probe), launch_options()).unwrap();
    let requests = ["outer_a", "inner_b"].map(|name| FunctionBreakpoint {
        name: name.into(),
        options: BreakpointOptions::default(),
    });
    let initial = session.set_function_breakpoints(&requests).unwrap();
    assert!(initial.iter().all(|bp| bp.verified));
    assert!(session.reconcile_hardware_breakpoints().unwrap().is_empty());

    let foreign = 0x0800_a001;
    {
        let mut m = mock.lock().unwrap();
        m.write_u32(FP_COMP0, foreign).unwrap();
        m.mock_inject_disconnect(true);
    }
    assert!(session.reconcile_hardware_breakpoints().is_err());
    assert_eq!(session.breakpoint_placements().len(), 2);
    mock.lock().unwrap().mock_inject_disconnect(false);
    let changed = session.reconcile_hardware_breakpoints().unwrap();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].id, initial[0].id);
    assert!(!changed[0].verified);
    assert!(changed[0].message.as_ref().unwrap().contains("externally"));
    assert!(session.reconcile_hardware_breakpoints().unwrap().is_empty());

    let restored = session.set_function_breakpoints(&requests).unwrap();
    assert_eq!(restored[0].id, initial[0].id);
    assert!(restored.iter().all(|bp| bp.verified));
    mock.lock().unwrap().write_u32(FP_COMP0 + 4, 0).unwrap();
    let cleared = session.reconcile_hardware_breakpoints().unwrap();
    assert_eq!(cleared.len(), 1);
    assert_eq!(cleared[0].id, initial[1].id);
    assert!(!cleared[0].verified);
    // Replacement between a poll and a remove must also survive.
    mock.lock()
        .unwrap()
        .write_u32(FP_COMP0 + 8, foreign)
        .unwrap();
    session.set_function_breakpoints(&[]).unwrap();
    let m = mock.lock().unwrap();
    assert_eq!(m.mock_fp_comp(0), foreign);
    assert_eq!(m.mock_fp_comp(2), foreign);
}

#[test]
fn non_hook_probe_without_flash_bp_uses_fpb_and_degrades_gracefully() {
    use engine::breakpoints::DataRequest;
    use engine::conditions::BreakpointOptions;
    use probe_api::WpAccess;

    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, _outer_pc, inner_pc) = setup_halted_at_outer(&db);
    {
        let mut m = mock.lock().expect("mock lock");
        m.set_use_breakpoint_hook(false);
        m.set_capabilities(ProbeCapabilities {
            supports_flash_bp: false,
            hw_breakpoints_hint: Some(4),
            ..ProbeCapabilities::default()
        });
        // 4 FPBv2 slots -> RESERVED_FOR_STEPPING=2 leaves 2 usable breakpoints.
        m.mock_set_fpb_config(1, 4);
    }

    let mut session = Session::start(Box::new(SharedMock::new(mock.clone())), launch_options())
        .expect("start session");
    assert!(!session.capabilities().supports_flash_bp);

    let fns = session
        .set_function_breakpoints(&[
            FunctionBreakpoint {
                name: "outer_a".to_owned(),
                options: BreakpointOptions::default(),
            },
            FunctionBreakpoint {
                name: "inner_b".to_owned(),
                options: BreakpointOptions::default(),
            },
            FunctionBreakpoint {
                name: "entry".to_owned(),
                options: BreakpointOptions::default(),
            },
        ])
        .expect("set function breakpoints");
    assert!(fns[0].verified, "outer_a: {:?}", fns[0]);
    assert!(fns[1].verified, "inner_b: {:?}", fns[1]);
    assert!(
        !fns[2].verified,
        "3rd BP exceeds FPB limit without flash BP"
    );
    assert_eq!(fns[2].flash_locations, 0);
    assert!(
        fns[2]
            .message
            .as_deref()
            .is_some_and(|m| m.contains("does not support flash breakpoints")),
        "unexpected message: {:?}",
        fns[2].message
    );
    // Verify FP_COMP0..1 were programmed directly instead of vendor hook.
    assert_eq!(mock.lock().unwrap().breakpoints().len(), 0);
    let inner_bp_comp = mock.lock().unwrap().mock_fp_comp(1);
    assert_ne!(mock.lock().unwrap().mock_fp_comp(0), 0);
    assert_ne!(inner_bp_comp, 0);

    // Stepping past an active FPB comparator on resume disables it for step_instr and restores it.
    let inner_bp_pc = inner_bp_comp & !1;
    {
        let mut m = mock.lock().unwrap();
        m.set_reg(Reg::PC, inner_bp_pc | 1);
    }
    session
        .resume()
        .expect("resume steps past active FPB comparator");
    assert_eq!(mock.lock().unwrap().mock_fp_comp(1), inner_bp_comp);
    assert_eq!(
        mock.lock()
            .unwrap()
            .mock_fp_comp_during_last_step()
            .expect("step occurred")[1],
        0
    );

    // Temporary breakpoint and DWT watchpoint also work via CoreSight SCS on non-hook probes.
    let temp = session
        .place_temporary(inner_pc, BpKind::Hw)
        .expect("place temp FPB");
    session.remove_temporary(temp).expect("remove temp FPB");

    let watches = session
        .set_data_breakpoints(&[DataRequest {
            addr: 0x2000_0100,
            size: 4,
            access: WpAccess::Write,
            expression: None,
            options: BreakpointOptions::default(),
        }])
        .expect("set DWT watchpoint");
    assert!(watches[0].verified);

    session.shutdown().expect("shutdown");
}

#[test]
fn external_resume_ignores_stale_is_halted_flag_via_dhcsr() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, _, _) = setup_halted_at_outer(&db);
    let mut session = Session::start(Box::new(SharedMock::new(mock.clone())), launch_options())
        .expect("start session");
    assert_eq!(*session.state(), RunState::Halted);

    {
        let mut m = mock.lock().expect("mock lock");
        m.mock_external_resume();
        m.mock_set_stale_is_halted(Some(true));
    }
    assert_eq!(
        session.poll_halted().expect("poll_halted"),
        HaltedPoll::ResumedExternally
    );
    assert_eq!(*session.state(), RunState::Running);

    // Even while J-Link is_halted() remains stale true, poll() must consult DHCSR.S_HALT
    // and NOT bounce back to Halted.
    assert_eq!(session.poll().expect("poll running"), None);
    assert_eq!(*session.state(), RunState::Running);

    session.shutdown().expect("shutdown");
}

#[test]
fn auto_reuse_checks_the_live_binding_without_rediscovery() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).unwrap();
    let (mock, _, _) = setup_halted_at_outer(&db);
    let opts = launch_options();
    let probe = SharedMock::new(mock.clone());
    let session = Session::start(Box::new(probe.clone()), opts.clone()).unwrap();
    assert!(session.matches(&opts));
    let bound = probe.info();
    for change in [
        ProbeInfo {
            serial: Some("2".into()),
            ..bound.clone()
        },
        ProbeInfo {
            serial: None,
            ..bound.clone()
        },
        ProbeInfo {
            kind: ProbeKind::JLink,
            ..bound.clone()
        },
        ProbeInfo {
            transport: probe_api::TransportKind::Tcp,
            ..bound.clone()
        },
    ] {
        *probe.1.lock().unwrap() = change;
        assert!(!session.matches(&opts));
    }
    *probe.1.lock().unwrap() = bound;
    assert!(session.matches(&opts));
    mock.lock().unwrap().mock_inject_disconnect(true);
    assert!(!session.matches(&opts));
    mock.lock().unwrap().mock_inject_disconnect(false);
    session.shutdown().unwrap();
}

#[test]
fn tcp_reuse_requires_the_same_explicit_selector_and_pin() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).unwrap();
    let (mock, _, _) = setup_halted_at_outer(&db);
    let probe = SharedMock::new(mock);
    let mut opts = launch_options();
    opts.probe.kind = ProbeKind::XrDap;
    opts.probe.selector = Some("tcp:probe.local".into());
    opts.probe.expected_serial = Some("abc".into());
    *probe.1.lock().unwrap() = ProbeInfo {
        kind: ProbeKind::XrDap,
        transport: probe_api::TransportKind::Tcp,
        serial: Some("abc".into()),
        selector: opts.probe.selector.clone(),
        ..Default::default()
    };
    let session = Session::start(Box::new(probe), opts.clone()).unwrap();
    assert!(session.matches(&opts));
    for pin in [None, Some("other".into())] {
        let mut changed = opts.clone();
        changed.probe.expected_serial = pin;
        assert!(!session.matches(&changed));
    }
    opts.probe.selector = None;
    assert!(!session.matches(&opts));
    session.shutdown().unwrap();
}

#[test]
fn session_matches_checks_probe_kind_selector_and_dll() {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).expect("load fixture");
    let (mock, _, _) = setup_halted_at_outer(&db);
    let mut base = launch_options();
    base.probe = ProbeConfig {
        kind: ProbeKind::JLink,
        selector: Some("123456".to_owned()),
        expected_serial: None,
        dll: Some(PathBuf::from("/opt/segger/libjlinkarm.so")),
        log_file: None,
    };
    let probe = SharedMock::new(mock);
    *probe.1.lock().unwrap() = ProbeInfo {
        kind: ProbeKind::JLink,
        transport: probe_api::TransportKind::Usb,
        serial: base.probe.selector.clone(),
        ..ProbeInfo::default()
    };
    let session = Session::start(Box::new(probe), base.clone()).expect("start session");
    assert!(session.matches(&base));

    let mut auto = base.clone();
    auto.probe.kind = ProbeKind::Auto;
    auto.probe.selector = None;
    assert!(session.matches(&auto));

    let mut diff_kind = base.clone();
    diff_kind.probe.kind = ProbeKind::XrDap;
    assert!(!session.matches(&diff_kind));

    let mut diff_selector = base.clone();
    diff_selector.probe.selector = Some("654321".to_owned());
    assert!(!session.matches(&diff_selector));

    let mut diff_dll = base.clone();
    diff_dll.probe.dll = Some(PathBuf::from("/other/libjlinkarm.so"));
    assert!(!session.matches(&diff_dll));

    session.shutdown().expect("shutdown");
}

#[test]
fn jlink_keeps_the_order_code_and_applies_only_the_selected_freeze_bits() {
    use probe_api::ProbeExt;

    // The existing registry maps this package to a different canonical name.
    // That must not change the device passed to the native backend.
    let mut options = launch_options();
    options.probe.kind = ProbeKind::JLink;
    options.connect.device = "STM32H743IIT6".to_owned();
    options.project.debug.freeze_on_halt = vec!["tim2".to_owned()];
    let mut mock = MockProbe::new();
    const CR: u32 = 0x5c00_1004;
    const APB1: u32 = 0x5c00_103c;
    mock.add_region(CR, 0x8000_0000u32.to_le_bytes().to_vec());
    mock.add_region(APB1, 0x0000_0010u32.to_le_bytes().to_vec());
    let shared = Arc::new(Mutex::new(mock));
    let session = Session::start(Box::new(SharedMock::new(shared.clone())), options).unwrap();
    assert_eq!(session.target().device, "STM32H743IIT6");
    {
        let mut mock = shared.lock().unwrap();
        assert_eq!(mock.read_u32(CR).unwrap(), 0x8060_0007);
        assert_eq!(mock.read_u32(APB1).unwrap(), 0x11);
    }
    session.shutdown().unwrap();
}

#[test]
fn recovery_retires_old_handles_and_rejects_a_changed_binding() {
    use probe_api::actor::Priority;
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).unwrap();
    let (mock, _, _) = setup_halted_at_outer(&db);
    let probe = SharedMock::new(mock);
    let mut session = Session::start(Box::new(probe.clone()), launch_options()).unwrap();
    let old = session.probe_handle();
    session.recover_transport().unwrap();
    assert!(matches!(
        old.call_blocking(Priority::P0, |_| ()),
        Err(ProbeError::ActorStopped)
    ));
    assert!(session
        .probe_handle()
        .call_blocking(Priority::P0, |p| p.is_halted())
        .unwrap()
        .unwrap());
    probe.1.lock().unwrap().serial = Some("replaced".into());
    assert!(session.recover_transport().is_err());
    session.shutdown().unwrap();
}

#[test]
fn rejects_other_architectures_before_loading_firmware_or_connecting() {
    let mut probe = MockProbe::new();
    probe.architecture = probe_api::CoreArchitecture::RiscV32;
    let mut opts = launch_options();
    opts.elf = PathBuf::from("nonexistent.elf");
    assert!(matches!(
        Session::start(Box::new(probe), opts),
        Err(engine::session::EngineError::Probe(
            ProbeError::Unsupported(_)
        ))
    ));
}
