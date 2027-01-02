//! Debug session: run state, stop detection, stack frames and variables
//! (DESIGN §5.5). All probe access goes through the actor.

mod breakpoints;
mod execution;
mod memory;
mod reload;
mod unwind;
mod variables;

pub use breakpoints::resolve_breakpoint_address;
pub use memory::{write_scalar, write_scalar_bits, FrameMemory, HaltedMemory};

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::{
    ConnectCfg, Probe, ProbeCapabilities, ProbeConfig, ProbeError, ProbeInfo, ProbeKind, Recovery,
    TargetInfo, TransportKind,
};
use symbols::{
    FormatOptions, LoadOptions, Place, SourceLocation, SymbolDb, SymbolError, UnwindStopReason,
};
use targets::{ResolvedTarget, TargetError, TargetOverlay, TargetRegistry};

use crate::breakpoints::BreakpointTable;
use crate::coresight::fpb;
use crate::coresight::post_connect::{apply_post_connect, set_vector_catch, PostConnectOptions};
use crate::fault::{FaultCause, FaultRegisters};
use crate::project::{DebugConfig, ProjectConfig};
use crate::rtos::freertos::FreeRtos;
use crate::step::DetachedRun;
use haltd_catalog::PureVisualizers as Visualizers;

const IPSR_MASK: u32 = 0x1FF;
const CPUID_PART_SHIFT: u32 = 4;
const CPUID_PART_MASK: u32 = 0xFFF;
/// Cortex-M4, M7 and M33, the cores that can have an FPU.
const FPU_CAPABLE_PARTS: [u32; 3] = [0xC24, 0xC27, 0xD21];
/// Above the Cortex-M memory map's useful range; never read on the target.
const SYNTHETIC_BASE: u32 = 0xFFF0_0000;

/// Largest aggregate summarized on one line.
const SUMMARY_LIMIT: u64 = 4096;
const SUMMARY_OPTIONS: FormatOptions = FormatOptions {
    max_elements: 8,
    max_depth: 2,
};

/// Deepest call stack shown.
const MAX_DISPLAY_FRAMES: usize = 64;

/// Bare-metal images have one thread with this id.
pub const MAIN_THREAD: i64 = 1;

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error(transparent)]
    Symbol(#[from] SymbolError),
    #[error("{0}")]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    Breakpoint(Vec<i64>),
    Step,
    Pause,
    Entry,
    /// The ids of the data breakpoints that may have matched.
    Data(Vec<i64>),
    Fault,
    External,
    /// A step is taking a long time. The target runs on and the event loop is
    /// free; [`Session::poll`] reports the stop when the step finishes.
    StillRunning,
}

/// How a wait for the core to halt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Waited {
    Halted,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Halted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HaltedPoll {
    Unchanged,
    ResumedExternally,
    MovedExternally(StopReason),
}

#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub connect: ConnectCfg,
    /// Selected probe backend, selector/serial, and optional driver path.
    pub probe: ProbeConfig,
    pub elf: PathBuf,
    pub project: ProjectConfig,
    /// Base for relative paths in the project file.
    pub workspace: Option<PathBuf>,
}

/// A row of the call stack; several can share one real frame when inlined.
#[derive(Clone, Debug)]
pub struct DisplayFrame {
    pub name: String,
    pub location: Option<SourceLocation>,
    pub pc: u32,
    pub is_inlined: bool,
    pub is_exception: bool,
    pub is_label: bool,
    /// Index into the real frames (only valid when `!is_label`).
    real: usize,
    /// Position in that frame's inline chain.
    chain_index: usize,
}

/// Real frames of the thread most recently asked about.
pub(crate) struct UnwoundStack {
    thread: i64,
    frames: Vec<symbols::StackFrame>,
    display: Vec<DisplayFrame>,
    stop_reason: UnwindStopReason,
}

#[derive(Clone, Debug)]
pub struct VariableView {
    pub name: String,
    pub type_name: String,
    pub value: String,
    pub place: Option<Place>,
    pub expandable: bool,
    pub raw_hex: Option<String>,
    pub size: Option<u32>,
    pub bit_range: Option<String>,
    pub scalar_kind: Option<&'static str>,
}

/// Why the core entered a fault handler and where it was.
#[derive(Clone, Debug)]
pub struct FaultReport {
    pub exception: u32,
    pub exception_name: String,
    pub summary: String,
    pub registers: FaultRegisters,
    pub causes: Vec<FaultCause>,
    pub address: Option<(&'static str, u32)>,
    pub imprecise: bool,
    pub thread: i64,
    /// Innermost frame of the interrupted code.
    pub pc: Option<u32>,
    pub function: Option<String>,
    pub location: Option<SourceLocation>,
}

/// Cycles the core ran between the last two stops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CycleDelta {
    pub cycles: u32,
    pub core_hz: Option<u32>,
    pub microseconds: Option<f64>,
    /// The 32-bit counter may have wrapped, so `cycles` is only a remainder.
    pub wrapped: bool,
}

#[derive(Default)]
struct CycleTracker {
    at_last_stop: Option<u32>,
    run_started: Option<Instant>,
    delta: Option<CycleDelta>,
}

pub struct Session {
    actor: ProbeActor,
    bound_probe: ProbeInfo,
    pub(crate) handle: ProbeHandle,
    pub(crate) db: Arc<SymbolDb>,
    pub(crate) rtos: Option<FreeRtos>,
    pub(crate) options: LaunchOptions,
    pub(crate) target: TargetInfo,
    pub(crate) capabilities: ProbeCapabilities,
    pub(crate) resolved_target: Option<ResolvedTarget>,
    pub(crate) overlay: Option<TargetOverlay>,
    pub(crate) state: RunState,
    // Belongs to the warm target session, not to a particular DAP client.
    flash_blocked: bool,
    reload_uid: Option<[u8; 12]>,
    pub(crate) breakpoints: BreakpointTable,
    pub(crate) memory: HaltedMemory,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) blocking_step: bool,
    /// Inlined frames not yet stepped into at the current stop.
    pub(crate) hidden_inline: usize,
    /// Source position of the breakpoint that caused the current stop.
    pub(crate) stop_location: Option<SourceLocation>,
    stack: Option<UnwoundStack>,
    float_registers: Option<Option<[u32; 32]>>,
    visualizers: Option<Visualizers>,
    /// DEMCR vector-catch bits in effect.
    fault_catch: u32,
    /// Log messages from breakpoints, waiting to be shown.
    output: Vec<String>,
    /// The next unwind only needs the innermost frame.
    shallow_unwind: bool,
    fpu: Option<bool>,
    cycles: CycleTracker,
    peripherals: Option<Option<Arc<svd::Device>>>,
    auto_resuming: bool,
    last_halted_snapshot: Option<(u32, u32, u32, u32)>,
    /// The step that outlasted its wait, if one is under way.
    pub(crate) detached: Option<DetachedRun>,
}

fn load_symbols(path: &Path) -> Result<Arc<SymbolDb>> {
    Ok(Arc::new(SymbolDb::load_arm32(
        path,
        &LoadOptions::default(),
    )?))
}

fn select_target(
    options: &LaunchOptions,
) -> Result<(Option<ResolvedTarget>, Option<TargetOverlay>)> {
    let registry = TargetRegistry::for_workspace(options.workspace.as_deref())
        .map_err(|e| EngineError::Other(e.to_string()))?;
    let configured_family = options
        .project
        .target
        .family
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let device = &options.connect.device;
    match registry.resolve_strict(device, configured_family) {
        Ok(target) => {
            let overlay = target.overlay.clone();
            Ok((Some(target), overlay))
        }
        // A native driver can know names not represented in the shared catalog.
        // Never use a guessed map, but keep independently configured DBGMCU policy.
        Err(TargetError::UnknownChip(_)) => {
            let overlay = registry
                .resolve_overlay(device, configured_family)
                .map_err(|e| EngineError::Other(e.to_string()))?;
            Ok((None, overlay))
        }
        Err(error) => Err(EngineError::Other(error.to_string())),
    }
}

impl Session {
    /// Take over an opened probe and connect to the target.
    pub fn start(probe: Box<dyn Probe>, options: LaunchOptions) -> Result<Self> {
        probe.architecture().require_cortex_m()?;
        let (resolved_target, overlay) = select_target(&options)?;
        let db = load_symbols(&options.elf)?;
        let actor = ProbeActor::spawn(probe);
        let handle = actor.handle();
        let mut connect = options.connect.clone();
        if connect.workspace.is_none() {
            connect.workspace = options.workspace.clone();
        }
        let (mut target, capabilities, bound_probe) =
            handle.call_blocking(Priority::P0, move |probe: &mut dyn Probe| {
                let target = probe.connect(&connect)?;
                let caps = probe.capabilities();
                Ok::<_, ProbeError>((target, caps, probe.info()))
            })??;
        if target.hw_breakpoints == 0 {
            target.hw_breakpoints = match capabilities.hw_breakpoints_hint {
                Some(hint) => hint,
                None => handle
                    .call_blocking(Priority::P0, |probe: &mut dyn Probe| fpb::read_info(probe))
                    .ok()
                    .and_then(std::result::Result::ok)
                    .map_or(0, |info| info.num_code),
            };
        }
        let halted = target.halted;
        let rtos = FreeRtos::detect(&db)?;
        let memory = HaltedMemory::new(handle.clone());
        let breakpoints = BreakpointTable::new(
            target.hw_breakpoints as usize,
            options.project.debug.flash_breakpoints,
            capabilities.supports_flash_bp,
        );
        let mut session = Self {
            actor,
            bound_probe,
            handle,
            db,
            rtos,
            options,
            target,
            capabilities,
            resolved_target,
            overlay,
            flash_blocked: false,
            reload_uid: None,
            state: if halted {
                RunState::Halted
            } else {
                RunState::Running
            },
            breakpoints,
            memory,
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            blocking_step: false,
            hidden_inline: 0,
            stop_location: None,
            stack: None,
            float_registers: None,
            visualizers: None,
            fault_catch: 0,
            output: Vec::new(),
            shallow_unwind: false,
            fpu: None,
            cycles: CycleTracker::default(),
            peripherals: None,
            auto_resuming: false,
            last_halted_snapshot: None,
            detached: None,
        };
        session.fault_catch = breakpoints::default_catch(&session.options);
        session.visualizers = session.load_visualizers();
        session.configure_target()?;
        session.check_existing_comparators();
        if halted {
            session.refresh_halted_snapshot();
        }
        Ok(session)
    }

    /// True if an open session can serve `options` without reconnecting.
    pub fn matches(&self, options: &LaunchOptions) -> bool {
        let requested = &options.probe;
        let bound = &self.bound_probe;
        // Relaxing an explicit choice to Auto must not migrate a healthy
        // local session just because another probe has since appeared.
        let compatible = match requested.kind {
            ProbeKind::Auto => bound.transport != TransportKind::Tcp,
            kind => kind == bound.kind,
        };
        self.options.connect.device == options.connect.device
            && self.options.connect.speed_khz == options.connect.speed_khz
            && self.options.connect.interface == options.connect.interface
            && compatible
            && (bound.transport != TransportKind::Tcp || requested.selector.is_some())
            && requested.expected_serial == self.options.probe.expected_serial
            && requested.dll == self.options.probe.dll
            && requested.log_file == self.options.probe.log_file
            && (requested.selector.is_none() || requested.selector == self.options.probe.selector)
            && bound.transport != TransportKind::Unknown
            && bound
                .serial
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && self.call(|probe| probe.live_info()).is_ok_and(|live| {
                live.kind == bound.kind
                    && live.transport == bound.transport
                    && live.serial == bound.serial
            })
    }

    /// Adopt new launch settings on a kept-alive connection.
    pub fn reconfigure(&mut self, options: LaunchOptions) -> Result<()> {
        let (resolved_target, overlay) = select_target(&options)?;
        let db = load_symbols(&options.elf)?;
        let rtos = FreeRtos::detect(&db)?;
        self.db = db;
        self.rtos = rtos;
        self.options = options;
        self.breakpoints
            .set_policy(self.options.project.debug.flash_breakpoints);
        self.fault_catch = breakpoints::default_catch(&self.options);
        self.cycles = CycleTracker::default();
        self.peripherals = None;
        self.reload_uid = None;
        self.visualizers = self.load_visualizers();
        self.resolved_target = resolved_target;
        self.overlay = overlay;
        self.state = if self.probe_is_halted()? {
            RunState::Halted
        } else {
            RunState::Running
        };
        self.last_halted_snapshot = None;
        self.invalidate();
        self.configure_target()?;
        if self.state == RunState::Halted {
            self.refresh_halted_snapshot();
        }
        Ok(())
    }

    /// Stop and hand the probe back.
    pub fn shutdown(self) -> Result<Box<dyn Probe>> {
        Ok(self.actor.shutdown()?)
    }

    pub fn probe_handle(&self) -> ProbeHandle {
        self.handle.clone()
    }

    pub fn options(&self) -> &LaunchOptions {
        &self.options
    }

    pub fn resolved_target(&self) -> Option<&ResolvedTarget> {
        self.resolved_target.as_ref()
    }

    pub fn memory_bounds(&self) -> Vec<(u32, u32, bool)> {
        self.resolved_target
            .as_ref()
            .map(ResolvedTarget::memory_bounds)
            .unwrap_or_default()
    }

    pub fn symbols(&self) -> &Arc<SymbolDb> {
        &self.db
    }

    pub fn target(&self) -> &TargetInfo {
        &self.target
    }

    pub fn transport(&self) -> TransportKind {
        self.bound_probe.transport
    }

    pub fn recover_transport(&mut self) -> Result<()> {
        self.recover_with(&Arc::new(Recovery::for_transport(self.transport())))
    }

    pub fn recover_with(&mut self, recovery: &Arc<Recovery>) -> Result<()> {
        self.ensure_runnable()?;
        recovery.remaining()?;
        // A stale watch/eval handle must not write to the replacement link.
        self.actor.restart()?;
        self.handle = self.actor.handle();
        self.memory = HaltedMemory::new(self.handle.clone());
        self.auto_resuming = false;
        self.detached = None;
        let cfg = self.options.connect.clone();
        let budget = Arc::clone(recovery);
        let (mut target, info, caps) = self.call(move |p| {
            budget.remaining()?;
            let t = p.reconnect_with(&cfg, &budget)?;
            Ok((t, p.info(), p.capabilities()))
        })?;
        if info.serial != self.bound_probe.serial
            || info.kind != self.bound_probe.kind
            || info.transport != self.bound_probe.transport
            || target.cpuid != self.target.cpuid
        {
            return Err(ProbeError::NotConnected.into());
        }
        recovery.remaining()?;
        if target.hw_breakpoints == 0 {
            target.hw_breakpoints = self.target.hw_breakpoints;
        }
        self.target = target;
        self.bound_probe = info;
        self.capabilities = caps;
        self.reconfigure(self.options.clone())?;
        recovery.remaining()?;
        Ok(())
    }

    pub fn has_flash_backend(&self) -> Result<bool> {
        self.call(|probe| Ok(probe.flash_backend().is_some()))
    }

    pub fn probe_kind(&self) -> ProbeKind {
        self.bound_probe.kind
    }

    pub fn capabilities(&self) -> &ProbeCapabilities {
        &self.capabilities
    }

    pub fn state(&self) -> &RunState {
        &self.state
    }

    /// Share a flag another thread sets to abandon a long operation.
    pub fn set_cancel_token(&mut self, token: Arc<AtomicBool>) {
        self.cancel = token;
    }

    /// Record that the target can no longer be treated as running.
    pub fn mark_halted(&mut self) {
        self.state = RunState::Halted;
        self.refresh_halted_snapshot();
    }

    /// DAP thread id of whatever is executing.
    pub fn current_thread(&mut self) -> Result<i64> {
        Ok(self
            .current_task()?
            .filter(|tcb| *tcb != 0)
            .map_or(MAIN_THREAD, i64::from))
    }

    /// Thread id and human-readable label for the currently executing CPU/RTOS context.
    pub fn active_context_label(&mut self) -> Result<(i64, String)> {
        let exc = self.registers().map(|r| r.xpsr & IPSR_MASK).unwrap_or(0);
        let device = if exc >= 16 {
            self.peripherals().ok().flatten()
        } else {
            None
        };
        let exc_name = (exc != 0).then(|| unwind::format_exception_short(exc, device.as_deref()));

        if self.rtos.is_some() {
            let current_tcb = self.current_task()?.filter(|t| *t != 0);
            let task_name = if let Some(tcb) = current_tcb {
                self.tasks()?
                    .and_then(|tasks| tasks.into_iter().find(|t| t.tcb == tcb).map(|t| t.name))
            } else {
                None
            };
            let id = current_tcb.map_or(MAIN_THREAD, i64::from);
            let label = match (exc_name, task_name) {
                (Some(exc_label), Some(task)) => format!("{exc_label} · Task: {task}"),
                (Some(exc_label), None) => exc_label,
                (None, Some(task)) => format!("Task: {task}"),
                (None, None) => "main".to_owned(),
            };
            return Ok((id, label));
        }

        let label = match exc_name {
            Some(exc_label) => format!("main ({exc_label})"),
            None => "main".to_owned(),
        };
        Ok((MAIN_THREAD, label))
    }

    /// Remove every breakpoint and leave the target running or halted.
    pub fn end_debugging(&mut self, halt: bool) -> Result<()> {
        self.begin_stop_tracking();
        if self.state == RunState::Running {
            self.call(|probe| probe.halt())?;
            self.state = RunState::Halted;
        }
        self.drop_detached()?;
        let handle = self.handle.clone();
        self.breakpoints.clear(&handle)?;
        // With nobody attached, a catch would hang the target at the fault.
        self.fault_catch = 0;
        self.call(|probe| set_vector_catch(probe, 0))?;
        self.invalidate();
        if !halt && !self.flash_blocked {
            self.last_halted_snapshot = None;
            self.call(|probe| probe.resume())?;
            self.state = RunState::Running;
        }
        Ok(())
    }

    pub(crate) fn debug_config(&self) -> &DebugConfig {
        &self.options.project.debug
    }

    pub(crate) fn call<R, F>(&self, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&mut dyn Probe) -> probe_api::Result<R> + Send + 'static,
    {
        Ok(self.handle.call_blocking(Priority::P0, f)??)
    }

    fn configure_target(&self) -> Result<()> {
        let debug = self.debug_config();
        let settings = PostConnectOptions {
            vector_catch: self.fault_catch,
            freeze_on_halt: debug.freeze_on_halt.clone(),
        };
        let overlay = self.overlay.clone();
        self.call(move |probe| apply_post_connect(probe, overlay.as_ref(), &settings))
    }

    fn load_visualizers(&self) -> Option<Visualizers> {
        let files = match &self.options.workspace {
            Some(workspace) => ProjectConfig::resolve_visualizer_files(
                workspace,
                &self.options.project.visualizers,
            ),
            None => self
                .options
                .project
                .visualizers
                .iter()
                .map(PathBuf::from)
                .collect(),
        };
        Visualizers::load_with_files(&files)
            .map_err(|error| tracing::warn!("cannot start the visualizer runtime: {error}"))
            .ok()
    }

    /// Forget values after a brokered write through the bound probe actor.
    pub fn invalidate_cached_values(&mut self) {
        self.invalidate();
    }

    pub(crate) fn invalidate(&mut self) {
        self.memory.clear();
        self.stack = None;
        self.float_registers = None;
    }
}
