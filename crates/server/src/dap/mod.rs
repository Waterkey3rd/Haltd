//! Debug Adapter Protocol request handling (DESIGN §6.1).

mod breakpoints;
mod client;
mod config;
mod handlers_ext;
mod handles;
mod preview_ext;
mod recovery;
mod stepping;
mod variables;

pub use client::{Client, Handled};
pub(crate) use handlers_ext::fault_json;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine::breakpoints::DataRequest;
use engine::project::ProjectConfig;
use engine::session::{HaltedPoll, RunState, Session, StopReason, MAIN_THREAD};
use engine::step::StepKind;
use probe_api::actor::Priority;
use probe_api::Probe;
use sampler::{Binding, RttAuto, Sampler, SamplingConfig};
use serde_json::{json, Value};
use tsdb::EventKind;

use crate::control::ControlBus;
use crate::diagnose::Diagnostic;
use crate::preview::{PreviewRuntime, ProbeHandleExecutor};
use haltd_contracts::StopId;
use haltd_session::broker::{BrokerPhase, RamRange, TargetIdentity};
use handles::{StopHandleTable, VarNode};

const IMPRECISE_NOTE: &str = "The reported position is imprecise: the instruction that caused \
                              the error may be a few instructions earlier.";

fn fail<E: Into<Diagnostic>>(error: E) -> Diagnostic {
    error.into()
}

fn hex(value: u32) -> String {
    format!("{value:#010x}")
}

fn parse_address(reference: &str, offset: i64) -> Result<u32, Diagnostic> {
    let base = match reference.strip_prefix("0x") {
        Some(digits) => u32::from_str_radix(digits, 16),
        None => reference.parse(),
    }
    .map_err(|_| format!("invalid memory reference {reference:?}"))?;
    u32::try_from(i64::from(base) + offset)
        .map_err(|_| "the address is outside the address space".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterConfiguration {
    Run,
    RunToMain,
    StopOnEntry,
    /// Attached: report the current state and leave it alone.
    Observe,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RtosThreadView {
    #[default]
    CurrentOnly,
    CurrentFirst,
}

impl RtosThreadView {
    fn from_arg(value: Option<&str>) -> Self {
        match value {
            Some("currentFirst") => Self::CurrentFirst,
            _ => Self::CurrentOnly,
        }
    }
}

/// One connected client.
pub struct Dap {
    client: Client,
    pub session: Option<Session>,
    recovery: Option<Arc<probe_api::Recovery>>,
    cancel: Arc<AtomicBool>,
    handles: StopHandleTable,
    after_configuration: AfterConfiguration,
    last_threads: Vec<Value>,
    /// Lower-cased compiler path to the editor's spelling of it.
    #[cfg(windows)]
    editor_paths: std::collections::HashMap<String, String>,
    run_to_main_on_reload: bool,
    sampler: Arc<Sampler>,
    /// Whether the Timeline currently shows the target as running.
    shown_running: bool,
    /// The client has ended debugging, by terminate or disconnect.
    finished: bool,
    /// The fault of the current stop, as sent to the client.
    fault: Option<Value>,
    fault_thread: Option<i64>,
    last_tasks: Vec<Value>,
    rtos_thread_view: RtosThreadView,
    dap_data_breakpoints: Vec<DataRequest>,
    custom_watchpoints: Vec<DataRequest>,
    data_epoch: u64,
    next_fpb_poll: Instant,
    status_misses: u8,
    fpb_misses: u8,
    preview: Option<Arc<PreviewRuntime>>,
    control_bus: Option<Arc<ControlBus>>,
    steps: stepping::StepGate,
}

/// What the sampler needs to know about a connected target.
pub(crate) fn binding_of(session: &Session) -> Binding {
    let options = session.options();
    let sampling = &options.project.sampling;
    let probe = session
        .probe_handle()
        .call_blocking(Priority::P4, |probe: &mut dyn Probe| probe.info())
        .unwrap_or_default();
    let memory = session.memory_bounds();
    Binding {
        handle: session.probe_handle(),
        db: session.symbols().clone(),
        device: options.connect.device.clone(),
        elf: options.elf.clone(),
        speed_khz: session.target().speed_khz,
        probe,
        memory,
        visualizer_files: match &options.workspace {
            Some(workspace) => {
                ProjectConfig::resolve_visualizer_files(workspace, &options.project.visualizers)
            }
            None => options
                .project
                .visualizers
                .iter()
                .map(PathBuf::from)
                .collect(),
        },
        config: SamplingConfig {
            hss_period_us: sampling.effective_period_us(),
            watch_rate_hz: sampling.watch_rate_hz,
        },
        rtt_config: match (&options.project.rtt.config, &options.workspace) {
            (Some(file), Some(workspace)) => Some(workspace.join(file)),
            (Some(file), None) => Some(PathBuf::from(file)),
            (None, Some(workspace)) => rtt::default_config_path(workspace),
            (None, None) => None,
        },
        rtt_auto: RttAuto {
            decode: options.project.rtt.auto_decode,
            timeline: options.project.rtt.auto_timeline,
        },
        workspace: options.workspace.clone(),
    }
}

fn stop_body(reason: &StopReason, thread: i64, stop_id: StopId, fault: Option<&Value>) -> Value {
    let (name, breakpoints) = match reason {
        StopReason::Breakpoint(ids) => ("breakpoint", ids.clone()),
        StopReason::Step | StopReason::StillRunning => ("step", Vec::new()),
        StopReason::Pause | StopReason::External => ("pause", Vec::new()),
        StopReason::Entry => ("entry", Vec::new()),
        StopReason::Data(ids) => ("data breakpoint", ids.clone()),
        StopReason::Fault => ("exception", Vec::new()),
    };
    let mut body = json!({
        "reason": name,
        "threadId": thread,
        "allThreadsStopped": true,
        "haltdStopId": stop_id.get(),
    });
    if !breakpoints.is_empty() {
        body["hitBreakpointIds"] = json!(breakpoints);
    }
    if let Some(fault) = fault {
        body["description"] = fault["summary"].clone();
        body["text"] = fault["name"].clone();
    } else if matches!(reason, StopReason::External) {
        body["description"] = json!("Paused by external debugger");
    }
    body
}

impl Dap {
    pub fn new(
        client: Client,
        session: Option<Session>,
        cancel: Arc<AtomicBool>,
        sampler: Arc<Sampler>,
    ) -> Self {
        let mut dap = Self {
            client,
            session,
            recovery: None,
            cancel,
            handles: StopHandleTable::new(),
            after_configuration: AfterConfiguration::Observe,
            last_threads: Vec::new(),
            #[cfg(windows)]
            editor_paths: std::collections::HashMap::new(),
            run_to_main_on_reload: false,
            sampler,
            shown_running: false,
            finished: false,
            fault: None,
            fault_thread: None,
            last_tasks: Vec::new(),
            rtos_thread_view: RtosThreadView::default(),
            dap_data_breakpoints: Vec::new(),
            custom_watchpoints: Vec::new(),
            data_epoch: 0,
            next_fpb_poll: Instant::now(),
            status_misses: 0,
            fpb_misses: 0,
            preview: None,
            control_bus: None,
            steps: stepping::StepGate::default(),
        };
        if let Some(session) = &mut dap.session {
            session.set_cancel_token(dap.cancel.clone());
        }
        dap
    }

    pub fn with_preview(
        mut self,
        preview: Option<Arc<PreviewRuntime>>,
        control_bus: Option<Arc<ControlBus>>,
    ) -> Self {
        self.preview = preview;
        self.control_bus = control_bus;
        self
    }

    fn session(&mut self) -> Result<&mut Session, Diagnostic> {
        self.session
            .as_mut()
            .ok_or_else(|| "no target is connected".into())
    }

    fn forget_handles(&mut self) {
        self.handles.invalidate();
        self.fault = None;
        self.fault_thread = None;
    }

    /// Show what breakpoints have logged.
    fn flush_output(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        for line in session.take_output() {
            self.client.console(&line);
        }
    }

    /// Work out the reason for a fault and tell the client.
    fn capture_fault(&mut self, thread: i64) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.fault_report() {
            Ok(report) => {
                let mut fault = fault_json(&report);
                if let Some(stop_id) = self.handles.active_stop() {
                    fault["stopId"] = json!(stop_id.get());
                }
                let place = match &report.location {
                    Some(location) => format!(" ({}:{})", location.file, location.line),
                    None => String::new(),
                };
                self.client
                    .console(&format!("Fault: {}{place}", report.summary));
                if report.imprecise {
                    self.client.console(IMPRECISE_NOTE);
                }
                self.client.event("haltd/fault", fault.clone());
                self.fault = Some(fault);
                self.fault_thread = Some(thread);
            }
            Err(error) => self
                .client
                .console(&format!("cannot analyse the fault: {error}")),
        }
    }

    fn report_cycles(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.note_cycles() {
            Ok(Some(delta)) => self
                .client
                .event("haltd/cycles", handlers_ext::cycles_json(&delta)),
            Ok(None) => {}
            Err(error) => tracing::debug!("cannot read the cycle counter: {error}"),
        }
    }

    fn add_var(&mut self, node: VarNode) -> i64 {
        self.handles.register_var(node)
    }

    fn current_thread(&mut self) -> i64 {
        self.session
            .as_mut()
            .and_then(|session| session.current_thread().ok())
            .unwrap_or(MAIN_THREAD)
    }

    fn note_running(&mut self) {
        if !self.shown_running {
            self.shown_running = true;
            self.sampler.note_event(EventKind::Resumed, json!({}));
        }
    }

    fn note_halted(&mut self, reason: &StopReason) {
        if matches!(reason, StopReason::Fault) {
            let detail = self
                .fault
                .as_ref()
                .map_or_else(|| json!({}), |fault| json!({"summary": fault["summary"]}));
            self.sampler.note_event(EventKind::Fault, detail);
        }
        if std::mem::take(&mut self.shown_running) {
            self.sampler
                .note_event(EventKind::Halted, json!({"reason": format!("{reason:?}")}));
        }
    }

    fn preview_target(session: &Session) -> (TargetIdentity, Vec<RamRange>) {
        let ram_ranges: Vec<RamRange> = session
            .memory_bounds()
            .into_iter()
            .filter(|(_, _, is_ram)| *is_ram)
            .filter_map(|(start, end, _)| {
                end.checked_sub(start)
                    .filter(|&len| len > 0)
                    .map(|len| RamRange::new(start, len))
            })
            .collect();
        let target = TargetIdentity::new(
            session.options().connect.device.clone(),
            session.symbols().hash(),
        )
        .with_uid(session.reload_uid());
        (target, ram_ranges)
    }

    fn rebind_sampler(&mut self) {
        if let Some(session) = self
            .session
            .as_ref()
            .filter(|s| s.ensure_runnable().is_ok())
        {
            if let Some(preview) = &self.preview {
                let (target, ram_ranges) = Self::preview_target(session);
                preview.bind_target(target, ram_ranges);
                preview.set_hardware(Arc::new(ProbeHandleExecutor::new(
                    session.probe_handle(),
                    self.control_bus.clone(),
                )));
            }
            self.sampler.bind(binding_of(session));
            self.client.event(
                "haltd/bound",
                json!({"capabilities":session.capabilities()}),
            );
        }
    }

    fn report_stop(&mut self, reason: &StopReason) {
        if !self.current_step() {
            self.fail_step("step is no longer current");
            return;
        }
        if self.steps.closing() {
            // The disconnect path owns the last cleanup and release. No
            // stale stopped event for a client that has already left.
            return;
        }
        self.forget_handles();
        let stop_id = self.handles.enter_stop();
        self.flush_output();
        let thread = self.current_thread();
        if matches!(reason, StopReason::Fault) {
            self.capture_fault(thread);
        }
        self.note_halted(reason);
        self.sampler.note_stopped();
        self.report_cycles();
        if self.steps.closing() || !self.current_step() {
            self.forget_handles();
            return;
        }
        self.client.event(
            "stopped",
            stop_body(reason, thread, stop_id, self.fault.as_ref()),
        );
        self.end_active_step();
    }

    /// Check for a stop while running, or external resume/stepping while halted.
    pub fn poll(&mut self) {
        if self.finished || self.steps.closing() {
            return;
        }
        if self.recovery_required() {
            self.fail_debug_operation("hardware authority revoked".into());
            return;
        }
        let xr = self
            .session
            .as_ref()
            .is_some_and(|s| s.probe_kind() == probe_api::ProbeKind::XrDap);
        let tcp = xr
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.transport() == probe_api::TransportKind::Tcp);
        let tolerate_jitter = self.should_tolerate_snapshot_jitter();
        if !self.reconcile_fpb_snapshot(tolerate_jitter) {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        // Take the previous streak: a completed snapshot resets it, regardless
        // of whether the target changed state. Never retry a control operation.
        let previous = std::mem::take(&mut self.status_misses);
        let skip = |e: &probe_api::ProbeError| {
            if !tolerate_jitter {
                return false;
            }
            self.status_misses = previous;
            recovery::missed_snapshot(&mut self.status_misses, e)
        };
        if *session.state() == RunState::Running {
            match session.poll_with_snapshot_policy(skip) {
                Ok(Some(reason)) => self.report_stop(&reason),
                Ok(None) => self.flush_output(),
                Err(error) if self.steps.active().is_some() => self.fail_step(error),
                Err(error) if self.preview.is_some() => {
                    self.fail_debug_operation(format!("running poll failed: {error}"))
                }
                Err(engine::session::EngineError::Probe(
                    e @ (probe_api::ProbeError::ProbeNotFound { .. }
                    | probe_api::ProbeError::NotConnected
                    | probe_api::ProbeError::ActorStopped),
                )) if xr => {
                    self.sampler.transport_lost(e.to_string());
                }
                // Neither a delayed packet nor contention proves the core halted.
                Err(engine::session::EngineError::Probe(
                    probe_api::ProbeError::Timeout { .. } | probe_api::ProbeError::ProbeBusy { .. },
                )) if tcp => {}
                Err(error) => {
                    tracing::warn!("polling the target failed: {error}");
                    self.client.console(&format!("probe error: {error}"));
                    self.forget_handles();
                    if let Some(session) = self.session.as_mut() {
                        session.mark_halted();
                    }
                }
            }
            return;
        }
        match session.poll_halted_with_snapshot_policy(skip) {
            Ok(HaltedPoll::Unchanged) => self.flush_output(),
            Ok(HaltedPoll::ResumedExternally) => {
                self.forget_handles();
                self.flush_output();
                self.note_running();
                self.client.console("Target resumed by external debugger");
                self.client.event(
                    "continued",
                    json!({"threadId": MAIN_THREAD, "allThreadsContinued": true}),
                );
            }
            Ok(HaltedPoll::MovedExternally(reason)) => self.report_stop(&reason),
            Err(engine::session::EngineError::Probe(
                e @ (probe_api::ProbeError::ProbeNotFound { .. }
                | probe_api::ProbeError::NotConnected
                | probe_api::ProbeError::ActorStopped),
            )) if xr && self.preview.is_none() => {
                self.sampler.transport_lost(e.to_string());
            }
            Err(error) if self.preview.is_some() => {
                self.fail_debug_operation(format!("halted poll failed: {error}"))
            }
            Err(error) => tracing::debug!("halted poll failed: {error}"),
        }
    }

    /// How long the event loop may wait before polling the target again.
    pub fn poll_wait(&self, idle: Duration) -> Duration {
        let busy =
            self.is_running() && self.session.as_ref().is_some_and(Session::is_auto_resuming);
        if busy {
            Duration::ZERO
        } else if self.session.is_some() && !self.is_running() {
            idle.max(Duration::from_millis(200))
        } else {
            idle
        }
    }

    pub fn is_running(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| *session.state() == RunState::Running)
    }

    fn recovery_required(&self) -> bool {
        self.preview.as_ref().is_some_and(|preview| {
            matches!(
                preview.broker().phase(),
                BrokerPhase::RecoveryRequired { .. }
            )
        })
    }

    /// Handle one request. Returns false when the connection should end.
    pub fn handle(&mut self, request: &Value) -> bool {
        let command = request["command"].as_str().unwrap_or("");
        let arguments = &request["arguments"];
        if let Some(preview) = &self.preview {
            if self.steps.active().is_some() {
                // Also enforce admission for callers driving Dap directly.
                if let Some(result) = self.steps.intercept(preview, request) {
                    let interrupted = result.is_ok();
                    self.client.respond(request, result);
                    if interrupted {
                        self.poll();
                    }
                    return true;
                }
            }
            if (self.finished || self.recovery_required())
                && !matches!(
                    command,
                    "disconnect"
                        | "terminate"
                        | "haltd/previewStatus"
                        | "haltd/previewRunPin"
                        | "haltd/previewRunStop"
                )
            {
                self.steps.take();
                self.steps.finish_reload();
                self.client.respond(
                    request,
                    Err("debugging ended or recovery required; request not executed".into()),
                );
                return true;
            }
        }
        if !matches!(command, "disconnect" | "terminate") && self.recovery.is_some() {
            if matches!(command, "pause" | "cancel") {
                self.client.respond(request, Ok(json!({})));
                self.stop_recovery("cancelled by client");
            } else {
                self.client.respond(
                    request,
                    Err("XR-DAP recovery in progress; request not executed".into()),
                );
            }
            return true;
        }
        let result = match command {
            "initialize" => self.initialize(),
            "launch" => self.launch(arguments),
            "attach" => self.attach(arguments),
            "configurationDone" => {
                // Reply first: running to main can take a while.
                self.client.respond(request, Ok(json!({})));
                self.configuration_done();
                return true;
            }
            "setBreakpoints" => self.set_breakpoints(arguments),
            "setFunctionBreakpoints" => self.set_function_breakpoints(arguments),
            "setExceptionBreakpoints" => self.set_exception_breakpoints(arguments),
            "dataBreakpointInfo" => self.data_breakpoint_info(arguments),
            "setDataBreakpoints" => self.set_data_breakpoints(arguments),
            "exceptionInfo" => self.exception_info(),
            "readMemory" => self.read_memory(arguments),
            "writeMemory" => self.write_memory(arguments),
            "setVariable" => self.set_variable(arguments),
            "haltd/faultInfo" => self.fault_info(),
            "haltd/rtosTasks" => self.rtos_tasks(),
            "haltd/cycleCounter" => self.cycle_counter(),
            "haltd/peripherals" => self.peripheral_list(),
            "haltd/peripheralRead" => self.peripheral_read(arguments),
            "haltd/peripheralWrite" => self.peripheral_write(arguments),
            "haltd/reloadSvd" => self.reload_svd(arguments),
            "haltd/watchpoint" => self.custom_watchpoint(arguments),
            "haltd/previewStatus"
            | "haltd/previewGrantParam"
            | "haltd/previewDecideApproval"
            | "haltd/previewRunStart"
            | "haltd/previewRunPin"
            | "haltd/previewRunStop" => self.handle_preview_request(command, arguments),
            "threads" => self.threads(),
            "stackTrace" => self.stack_trace(arguments),
            "scopes" => self.scopes(arguments),
            "variables" => self.variables(arguments),
            "evaluate" => self.evaluate(arguments),
            "continue"
                if self.preview.is_some()
                    && self
                        .session
                        .as_ref()
                        .is_some_and(Session::has_debug_breakpoints) =>
            {
                // Stepping off a patched instruction can require multiple
                // driver calls. ControlBus intents already hold an I/O fence.
                self.breakpoint_io(Session::resume).map(|()| {
                    self.forget_handles();
                    self.note_running();
                    json!({"allThreadsContinued": true})
                })
            }
            "continue" => self.resume(),
            "next" => return self.step(request, StepKind::Over),
            "stepIn" => return self.step(request, StepKind::Into),
            "stepOut" => return self.step(request, StepKind::Out),
            "pause" => self.pause(),
            "restart" | "haltd/reload" => self.reload(arguments),
            // VS Code's Stop sends terminate and waits for the terminated event;
            // only then does it send disconnect.
            "terminate" => {
                let first = !self.finished;
                let result = self.finish_debugging(false);
                self.client.respond(request, result);
                if first {
                    self.client.event("terminated", json!({}));
                }
                return true;
            }
            "disconnect" => {
                let halt = arguments["terminateDebuggee"].as_bool().unwrap_or(false);
                let result = self.finish_debugging(halt);
                self.client.respond(request, result);
                return false;
            }
            other => Err(format!("unsupported request {other:?}").into()),
        };
        if matches!(command, "restart" | "haltd/reload") {
            self.steps.finish_reload();
        }
        self.client.respond(request, result);
        true
    }

    fn resume(&mut self) -> Handled {
        self.forget_handles();
        if let Err(err) = self.session()?.resume() {
            if matches!(err, engine::session::EngineError::Probe(_)) {
                self.fail_debug_operation(format!("resume uncertain: {err}"));
            }
            return Err(fail(err));
        }
        self.note_running();
        Ok(json!({"allThreadsContinued": true}))
    }

    fn pause(&mut self) -> Handled {
        // Already halted means a long step was cancelled and reported.
        if self.is_running() {
            let reason = self.session()?.pause().map_err(|err| {
                self.fail_debug_operation(format!("pause uncertain: {err}"));
                fail(err)
            })?;
            self.report_stop(&reason);
        }
        Ok(json!({}))
    }

    /// End debugging: sampling stops and no breakpoint remains. The probe stays
    /// open for the next session, and the target keeps running unless asked.
    /// When a preview explicit Run holds a keepalive reference, DAP releases its
    /// debug control without terminating or unbinding the active Run.
    fn finish_debugging(&mut self, halt: bool) -> Handled {
        if std::mem::replace(&mut self.finished, true) {
            return Ok(json!({}));
        }
        if let Some(budget) = self.recovery.take() {
            budget.cancel();
        }
        self.dap_data_breakpoints.clear();
        self.custom_watchpoints.clear();
        self.forget_handles();
        let keep_alive = self
            .preview
            .as_ref()
            .is_some_and(|p| p.has_explicit_run_keepalive());
        if self.recovery_required() {
            self.fail_debug_operation("debugging ended with uncertain hardware state".into());
            return Ok(json!({}));
        }
        let mut cleanup = self.steps.active();
        let must_clean = !keep_alive
            || cleanup.is_some()
            || self
                .session
                .as_ref()
                .is_some_and(Session::has_debug_breakpoints);
        // Do not skip persistent FlashBP/DWT cleanup for independent Runs.
        // Acquire exclusivity even when the client left outside a step.
        if must_clean && self.session.is_some() && cleanup.is_none() {
            if let Some(preview) = &self.preview {
                let admitted = preview
                    .dap_owner()
                    .ok_or(haltd_session::SessionError::NotOwner)
                    .and_then(|owner| preview.broker().begin_breakpoints(&owner));
                match admitted {
                    Ok(op) => cleanup = Some(op),
                    Err(e) => {
                        let message = format!("cannot fence disconnect cleanup: {e}");
                        self.fail_debug_operation(message.clone());
                        return Err(message.into());
                    }
                }
            }
        }
        if !keep_alive {
            self.sampler.unbind();
        }
        if let Some(session) = self.session.as_mut().filter(|_| must_clean) {
            if let Err(err) = session.end_debugging(halt) {
                self.fail_debug_operation(format!("disconnect cleanup uncertain: {err}"));
                return Err(fail(err));
            }
        }
        if let Some(preview) = &self.preview {
            self.steps.take();
            // A concurrent seal can drop the last Run reference during cleanup.
            let (feedback, kept) = preview.disconnect_after_cleanup("dap ended debugging", cleanup);
            if cleanup.is_some()
                && !feedback.is_some_and(|f| {
                    matches!(
                        f.outcome,
                        haltd_session::broker::FeedbackOutcome::ControlReleased
                    )
                })
            {
                self.fail_debug_operation("disconnect lost hardware authority".into());
                return Err("disconnect cleanup could not be confirmed".into());
            }
            if kept {
                return Ok(json!({"explicitRunKeptAlive": true}));
            }
            if keep_alive {
                self.sampler.unbind();
            }
            preview.clear_hardware();
        }
        Ok(json!({}))
    }

    /// The client vanished: leave the target running with no breakpoints.
    pub fn abandon(&mut self) {
        self.cancel.store(false, Ordering::SeqCst);
        if let Err(error) = self.finish_debugging(false) {
            tracing::warn!("cannot clean up after a lost client: {error}");
        }
    }

    pub fn into_session(self) -> Option<Session> {
        self.session
    }
}
