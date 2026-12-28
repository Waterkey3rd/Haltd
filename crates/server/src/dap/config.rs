use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

use engine::project::{find_haltd_workspace, resolve_workspace_path, ProjectConfig};
use engine::session::{LaunchOptions, RunState, Session, StopReason, MAIN_THREAD};
use probe_api::{ConnectCfg, Interface, ProbeKind, Progress, DEFAULT_SPEED_KHZ};
use serde_json::{json, Value};
use tsdb::EventKind;

use crate::control::{run_break_at, run_rtos_tasks, Control};
use crate::diagnose::Diagnostic;
use crate::preview::{preview_backend_supported, preview_opened_probe_supported};
use crate::probe_factory::prepare_probe;

use super::{fail, AfterConfiguration, Dap, Handled, RtosThreadView};

fn non_empty_str(val: &Value) -> Option<&str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn parse_interface_arg(val: &Value) -> Result<Option<Interface>, Diagnostic> {
    match val {
        Value::Null => Ok(None),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::String(text) => parse_interface_str(text).map(Some),
        other => Err(format!("unknown interface {other:?}").into()),
    }
}

fn parse_interface_str(text: &str) -> Result<Interface, Diagnostic> {
    match text.trim() {
        s if s.eq_ignore_ascii_case("swd") => Ok(Interface::Swd),
        s if s.eq_ignore_ascii_case("jtag") => Ok(Interface::Jtag),
        other => Err(format!("unknown interface {other:?}").into()),
    }
}

/// `speed` is a number of kHz, or "auto" for the default rate.
fn parse_speed_arg(val: &Value) -> Result<Option<u32>, Diagnostic> {
    match val {
        Value::Null => Ok(None),
        Value::Number(number) => number
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0)
            .map(Some)
            .ok_or_else(|| format!("invalid speed {number}").into()),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::String(text) if text.trim().eq_ignore_ascii_case("auto") => {
            Ok(Some(DEFAULT_SPEED_KHZ))
        }
        Value::String(text) => Ok(Some(
            text.trim()
                .parse()
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(|| format!("invalid speed {text:?}"))?,
        )),
        other => Err(format!("invalid speed {other}").into()),
    }
}

/// An empty value counts as not configured, as `${env:X}` can expand to one.
fn parse_serial_arg(val: &Value) -> Result<Option<String>, Diagnostic> {
    match val {
        Value::Null => Ok(None),
        Value::String(text) => {
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Value::Number(number) => number
            .as_u64()
            .map(|value| Some(value.to_string()))
            .ok_or_else(|| format!("invalid serial {number}").into()),
        other => Err(format!("invalid serial {other}").into()),
    }
}

fn parse_probe_kind_arg(val: &Value) -> Result<Option<ProbeKind>, Diagnostic> {
    match val {
        Value::Null => Ok(None),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed.parse::<ProbeKind>().map(Some).map_err(Into::into)
        }
        other => Err(format!("invalid probe kind {other}").into()),
    }
}

fn infer_workspace(arguments: &Value) -> Option<PathBuf> {
    if let Some(proj) = non_empty_str(&arguments["project"]) {
        if let Some(root) = std::path::Path::new(proj).parent().and_then(|d| d.parent()) {
            return Some(root.to_path_buf());
        }
    }
    if let Some(ws) = non_empty_str(&arguments["workspaceFolder"]) {
        return Some(PathBuf::from(ws));
    }
    if let Some(elf) = non_empty_str(&arguments["elf"]) {
        return find_haltd_workspace(std::path::Path::new(elf));
    }
    None
}

fn launch_options(arguments: &Value) -> Result<LaunchOptions, Diagnostic> {
    let workspace = infer_workspace(arguments);
    let mut project = match non_empty_str(&arguments["project"]) {
        Some(path) if std::path::Path::new(path).exists() => {
            ProjectConfig::load_with_local(std::path::Path::new(path))?
        }
        _ => match workspace.as_deref() {
            Some(ws) => ProjectConfig::load_workspace(ws)?,
            None => ProjectConfig::default(),
        },
    };

    let device = non_empty_str(&arguments["device"])
        .map(str::to_owned)
        .or_else(|| {
            project
                .target
                .device
                .clone()
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or(
            "missing target device: set target.device in .haltd/project.yaml or pass \"device\"",
        )?;

    let raw_elf = non_empty_str(&arguments["elf"])
        .map(str::to_owned)
        .or_else(|| project.target.elf.clone().filter(|s| !s.trim().is_empty()))
        .ok_or("missing firmware ELF: set target.elf in .haltd/project.yaml or pass \"elf\"")?;
    let elf = match workspace.as_deref() {
        Some(ws) => resolve_workspace_path(ws, &raw_elf),
        None => PathBuf::from(raw_elf),
    };

    let interface = match parse_interface_arg(&arguments["interface"])? {
        Some(iface) => iface,
        None => match project
            .target
            .interface
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(text) => parse_interface_str(text)?,
            None => Interface::Swd,
        },
    };

    let speed_khz = match parse_speed_arg(&arguments["speed"])? {
        Some(spd) => spd,
        None => match project.target.speed.as_ref() {
            Some(setting) => setting.to_khz()?,
            None => DEFAULT_SPEED_KHZ,
        },
    };

    let mut probe = project.effective_probe_config();
    if let Some(probe_obj) = arguments.get("probe").and_then(Value::as_object) {
        if let Some(val) = probe_obj.get("kind") {
            if let Some(kind) = parse_probe_kind_arg(val)? {
                probe.kind = kind;
            }
        }
        if let Some(sel) = probe_obj
            .get("selector")
            .map(parse_serial_arg)
            .transpose()?
            .flatten()
        {
            probe.selector = Some(sel);
        } else if let Some(sel) = probe_obj
            .get("serial")
            .map(parse_serial_arg)
            .transpose()?
            .flatten()
        {
            probe.selector = Some(sel);
        }
        if let Some(pin) = probe_obj.get("expectedSerial") {
            probe.expected_serial = parse_serial_arg(pin)?;
        }
        if let Some(dll_val) = probe_obj.get("dll").and_then(non_empty_str) {
            probe.dll = Some(PathBuf::from(dll_val));
        }
    } else if !arguments["probe"].is_null() {
        if let Some(kind) = parse_probe_kind_arg(&arguments["probe"])? {
            probe.kind = kind;
        }
    }
    if let Some(kind) = parse_probe_kind_arg(&arguments["probeKind"])? {
        probe.kind = kind;
    }
    if let Some(sel) = parse_serial_arg(&arguments["probeSelector"])? {
        probe.selector = Some(sel);
    } else if let Some(sel) = parse_serial_arg(&arguments["serial"])? {
        probe.selector = Some(sel);
    }
    if let Some(dll_val) = non_empty_str(&arguments["dll"]) {
        probe.dll = Some(PathBuf::from(dll_val));
    }

    if let Some(svd) = non_empty_str(&arguments["svd"]) {
        project.svd = Some(svd.to_owned());
    }
    if let (Some(ws), Some(ref raw_svd)) = (workspace.as_deref(), project.svd.clone()) {
        project.svd = Some(
            resolve_workspace_path(ws, raw_svd)
                .to_string_lossy()
                .into_owned(),
        );
    }

    if let Some(rtt) = arguments.get("rtt").and_then(Value::as_object) {
        if let Some(auto_decode) = rtt.get("autoDecode").and_then(Value::as_bool) {
            project.rtt.auto_decode = auto_decode;
        }
        if let Some(auto_timeline) = rtt.get("autoTimeline").and_then(Value::as_bool) {
            project.rtt.auto_timeline = auto_timeline;
        }
    }
    Ok(LaunchOptions {
        connect: ConnectCfg {
            device,
            interface,
            speed_khz,
        },
        probe,
        elf,
        project,
        workspace,
    })
}

impl Dap {
    pub(super) fn initialize(&mut self) -> Handled {
        Ok(json!({
            "supportsConfigurationDoneRequest": true,
            "supportsCancelRequest": self.preview.is_some(),
            "supportsFunctionBreakpoints": true,
            "supportsEvaluateForHovers": true,
            "supportsRestartRequest": true,
            "supportsTerminateRequest": true,
            "supportsConditionalBreakpoints": true,
            "supportsHitConditionalBreakpoints": true,
            "supportsLogPoints": true,
            "supportsDataBreakpoints": true,
            "supportsReadMemoryRequest": true,
            "supportsWriteMemoryRequest": true,
            "supportsSetVariable": true,
            "supportsExceptionInfoRequest": true,
            "exceptionBreakpointFilters": [
                {"filter": "hardfault", "label": "HardFault", "default": true},
                {"filter": "busfault", "label": "BusFault", "default": true},
                {"filter": "memmanage", "label": "MemManage", "default": true},
                {"filter": "usagefault", "label": "UsageFault", "default": true},
            ],
        }))
    }

    /// Reuse a kept-alive connection when the settings allow it.
    fn prepare_session(
        &mut self,
        options: LaunchOptions,
        download: bool,
    ) -> Result<(), Diagnostic> {
        if self.preview.is_some() {
            preview_backend_supported(options.probe.kind)
                .map_err(|msg| Diagnostic::from(probe_api::ProbeError::Unsupported(msg)))?;
        }
        if self.session.as_ref().is_some_and(|s| s.matches(&options)) {
            if download {
                self.session()?.check_flash(&options.elf).map_err(fail)?;
            } else {
                self.session()?.ensure_runnable().map_err(fail)?;
            }
            self.sampler.try_unbind().map_err(fail)?;
            return self.session()?.reconfigure(options).map_err(fail);
        }
        let open = prepare_probe(
            &options.probe,
            Some(crate::probe_factory::DaemonRequest {
                connect: &options.connect,
                switching: self.session.is_some(),
                download,
            }),
        )
        .map_err(fail)?;
        if download {
            probe_api::flash::validate_file(&options.elf).map_err(fail)?;
        }
        self.sampler.try_unbind().map_err(fail)?;
        if let Some(old) = self.session.take() {
            old.shutdown().map_err(fail)?;
        }
        let probe = open().map_err(fail)?;
        if self.preview.is_some() {
            preview_opened_probe_supported(probe.info().kind)
                .map_err(|msg| Diagnostic::from(probe_api::ProbeError::Unsupported(msg)))?;
        }
        if let Some(note) = probe.connection_note() {
            self.client.console(note);
        }
        if probe.capabilities().clears_hw_breakpoints {
            self.client.console("probe-rs clears hardware breakpoints on attach and release. Reapply external debugger breakpoints after disconnect.");
        }
        let mut session = Session::start(probe, options).map_err(fail)?;
        session.set_cancel_token(self.cancel.clone());
        self.status_misses = 0;
        self.fpb_misses = 0;
        self.session = Some(session);
        Ok(())
    }

    fn progress(&self) -> impl Fn(Progress) + Send + 'static {
        let client = self.client.clone();
        let seen = Mutex::new(HashSet::new());
        move |progress: Progress| {
            // The library reports per sector and percent; once per phase is plenty.
            if seen
                .lock()
                .expect("progress lock")
                .insert(progress.action.clone())
            {
                client.console(&format!("{}...", progress.action));
            }
        }
    }

    pub(super) fn launch(&mut self, arguments: &Value) -> Handled {
        let opts = launch_options(arguments)?;
        let flash = arguments["flash"]
            .as_str()
            .or(opts.project.target.flash.as_deref())
            .unwrap_or("changed")
            .to_owned();
        let run_to_main = arguments["runToMain"]
            .as_bool()
            .or(opts.project.target.run_to_main)
            .unwrap_or(false);
        let stop_on_entry = arguments["stopOnEntry"]
            .as_bool()
            .or(opts.project.target.stop_on_entry)
            .unwrap_or(false);
        self.prepare_session(opts, flash != "never")?;
        self.rtos_thread_view = RtosThreadView::from_arg(arguments["rtosThreadView"].as_str());
        if flash != "never" {
            let progress = self.progress();
            let elapsed = self.session()?.flash(progress).map_err(fail)?;
            self.client
                .console(&format!("Download finished in {elapsed:.2?}"));
        } else {
            self.session()?.reset_halt().map_err(fail)?;
        }
        self.run_to_main_on_reload = run_to_main;
        self.after_configuration = if stop_on_entry {
            AfterConfiguration::StopOnEntry
        } else if self.run_to_main_on_reload {
            AfterConfiguration::RunToMain
        } else {
            AfterConfiguration::Run
        };
        self.client.event("initialized", json!({}));
        Ok(json!({}))
    }

    pub(super) fn attach(&mut self, arguments: &Value) -> Handled {
        self.prepare_session(launch_options(arguments)?, false)?;
        self.rtos_thread_view = RtosThreadView::from_arg(arguments["rtosThreadView"].as_str());
        self.after_configuration = AfterConfiguration::Observe;
        self.client.event("initialized", json!({}));
        Ok(json!({}))
    }

    fn start_target(&mut self, mode: AfterConfiguration) -> Result<Option<StopReason>, Diagnostic> {
        let session = self.session()?;
        match mode {
            AfterConfiguration::Run => {
                session.resume().map_err(fail)?;
                Ok(None)
            }
            AfterConfiguration::RunToMain => session.run_to_main().map(Some).map_err(fail),
            AfterConfiguration::StopOnEntry => Ok(Some(StopReason::Entry)),
            AfterConfiguration::Observe => {
                session.observe_stop(&StopReason::Pause).map_err(fail)?;
                Ok((!self.is_running()).then_some(StopReason::Pause))
            }
        }
    }

    fn publish_start(&mut self, stop: Option<StopReason>) {
        if let Some(reason) = stop {
            self.report_stop(&reason);
        } else {
            self.note_running();
        }
    }

    fn apply_start(&mut self, mode: AfterConfiguration) -> Result<(), Diagnostic> {
        let stop = self.start_target(mode)?;
        self.publish_start(stop);
        Ok(())
    }

    pub(super) fn configuration_done(&mut self) {
        if let Some(session) = self.session.as_mut().filter(|_| self.preview.is_some()) {
            if let Err(error) = session.pin_reload_target() {
                if !matches!(
                    error,
                    engine::session::EngineError::Probe(probe_api::ProbeError::Unsupported(_))
                ) {
                    self.fail_debug_operation(format!("cannot pin reload identity: {error}"));
                    return;
                }
                tracing::debug!("preview reload unavailable: {error}");
            }
        }
        let mode = self.after_configuration;
        if let Err(error) = self.apply_start(mode) {
            self.client.console(&format!("cannot start: {error}"));
            self.client.event("terminated", json!({}));
            return;
        }
        // Sampling starts only once the target is in its intended run state.
        self.rebind_sampler();
    }

    pub(super) fn reload(&mut self, arguments: &Value) -> Handled {
        // `restart` nests the launch arguments; the custom request is flat.
        let elf = arguments["elf"]
            .as_str()
            .or_else(|| arguments["arguments"]["elf"].as_str())
            .map(PathBuf::from);
        let progress = self.progress();
        let sampler = self.sampler.clone();
        let mode = if arguments["halt"] == true {
            AfterConfiguration::StopOnEntry
        } else if self.run_to_main_on_reload {
            AfterConfiguration::RunToMain
        } else {
            AfterConfiguration::Run
        };
        let Some(preview) = self.preview.clone() else {
            let result = self
                .session()?
                .reload_with(elf, progress, || sampler.try_unbind());
            if self.session()?.ensure_runnable().is_err() || result.is_ok() {
                self.forget_handles();
                self.note_halted(&StopReason::Pause);
            }
            self.report_breakpoint_changes(&result.map_err(fail)?);
            self.client.event("haltd/reloaded", json!({}));
            self.apply_start(mode)?;
            self.sampler.note_event(EventKind::Reload, json!({}));
            self.rebind_sampler();
            return Ok(json!({"halted": !self.is_running()}));
        };

        let mut operation = None;
        let gate = self.steps.clone();
        let (expected, _) = Self::preview_target(self.session()?);
        let result = self.session()?.reload_guarded(
            elf,
            progress,
            || {
                operation = Some(gate.admit_reload(&preview)?);
                if preview.broker().target() != expected {
                    return Err(probe_api::ProbeError::Other(
                        "reload binding changed".into(),
                    ));
                }
                Ok(())
            },
            || sampler.drain_for_reload(),
            |session| sampler.try_bind(super::binding_of(session)),
        );
        let Some(op) = operation else {
            // File/ELF preflight or admission failed, before drain or mutation.
            let error = result.expect_err("guarded reload requires admission");
            if matches!(
                error,
                engine::session::EngineError::Probe(
                    probe_api::ProbeError::ActorStopped | probe_api::ProbeError::NotConnected
                )
            ) {
                self.fail_debug_operation(format!("reload link unavailable: {error}"));
            }
            return Err(fail(error));
        };
        self.forget_handles();
        let committed = result.map_err(fail).and_then(|resolved| {
            if !matches!(preview.broker().phase(),
                super::BrokerPhase::Reloading { op_id, .. } if op_id == op)
            {
                return Err("reload authority revoked".into());
            }
            let (target, ranges) = Self::preview_target(self.session()?);
            let stop = if mode == AfterConfiguration::RunToMain {
                let token = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
                self.session()?.set_cancel_token(token.clone());
                gate.reload_pause(Some(token));
                let result = self.session()?.run_to_main_latched();
                gate.reload_pause(None);
                let cancel = self.cancel.clone();
                self.session()?.set_cancel_token(cancel);
                Some(result.map_err(fail)?)
            } else {
                self.start_target(mode)?
            };
            preview
                .complete_reload(op, target, ranges)
                .map_err(|err| Diagnostic::from(err.to_string()))?;
            Ok((resolved, stop))
        });
        let (resolved, stop) = match committed {
            Ok(ok) => ok,
            Err(error) => {
                let reason = format!("reload uncertain: {}", error.message);
                self.session()?.quarantine_reload();
                if preview.fail_reload(op, &reason) || self.recovery_required() {
                    self.fail_debug_operation(reason);
                }
                return Err(error);
            }
        };
        // No success/stop event, start policy, or new hardware executor can
        // escape from a stale bind notification.
        self.refresh_data_requests();
        self.note_halted(&StopReason::Pause);
        self.report_breakpoint_changes(&resolved);
        self.client.event("haltd/reloaded", json!({}));
        self.publish_start(stop);
        self.sampler.note_event(EventKind::Reload, json!({}));
        let bound = json!({"capabilities": self.session()?.capabilities()});
        self.client.event("haltd/bound", bound);
        Ok(json!({"halted": !self.is_running()}))
    }

    /// Run-control requests from the data channel.
    pub fn control(&mut self, command: Control) -> Handled {
        if self.steps.active().is_some() || self.recovery_required() {
            return Err("step or recovery in progress; command rejected (queued=false)".into());
        }
        if self.recovery.is_some() {
            return Err("XR-DAP recovery in progress; command not executed".into());
        }
        match command {
            Control::Halt => self.pause(),
            Control::Go => {
                let result = self.resume()?;
                self.client.event(
                    "continued",
                    json!({"threadId": MAIN_THREAD, "allThreadsContinued": true}),
                );
                Ok(result)
            }
            Control::Reset { halt } => {
                self.forget_handles();
                self.session()?.reset_halt().map_err(fail)?;
                self.sampler
                    .note_event(EventKind::Reset, json!({"halt": halt}));
                if halt {
                    self.report_stop(&StopReason::Entry);
                    Ok(json!({"halted": true}))
                } else {
                    self.apply_start(AfterConfiguration::Run)?;
                    self.client.event(
                        "continued",
                        json!({"threadId": MAIN_THREAD, "allThreadsContinued": true}),
                    );
                    Ok(json!({"halted": false}))
                }
            }
            Control::Reload { elf, halt } => self.reload(&json!({"elf": elf, "halt": halt})),
            Control::FaultInfo => self.fault_info(),
            Control::RtosTasks { halt, backtrace } => {
                let was_running = self.is_running();
                let res = run_rtos_tasks(self.session()?, halt, backtrace);
                self.forget_handles();
                if (halt || backtrace) && was_running {
                    self.sampler
                        .note_event(EventKind::Halted, json!({"reason": "tasks"}));
                    if self.is_running() {
                        self.sampler.note_event(EventKind::Resumed, json!({}));
                    }
                }
                res
            }
            Control::BreakAt {
                target,
                timeout_ms,
                locals,
                backtrace,
                resume,
            } => {
                let result = run_break_at(
                    self.session()?,
                    &target,
                    timeout_ms,
                    locals,
                    backtrace,
                    resume,
                );
                self.forget_handles();
                if result.is_ok() {
                    if resume {
                        self.note_running();
                        self.client.event(
                            "continued",
                            json!({"threadId": MAIN_THREAD, "allThreadsContinued": true}),
                        );
                    } else {
                        self.report_stop(&StopReason::Breakpoint(Vec::new()));
                    }
                } else if self
                    .session
                    .as_ref()
                    .is_some_and(|s| *s.state() == RunState::Halted)
                {
                    self.report_stop(&StopReason::Pause);
                }
                result
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_options_inherit_project_and_local_yaml_with_dap_overrides() {
        let dir = std::env::temp_dir().join(format!("haltd-dap-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".haltd")).unwrap();
        std::fs::write(
            dir.join(".haltd/project.yaml"),
            "target:\n  device: STM32H723VG\n  elf: build/app.elf\n  interface: SWD\n  speed: 4000\n  flash: changed\n  runToMain: true\nsvd: chip.svd\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".haltd/local.yaml"),
            "target:\n  speed: 8000\n  serial: 556677\n  dll: /opt/segger/libjlinkarm.so\n",
        )
        .unwrap();

        // Thin launch.json args (no device/elf) inherit .haltd/project.yaml + .haltd/local.yaml.
        let opts = launch_options(&json!({
            "workspaceFolder": dir,
        }))
        .unwrap();
        assert_eq!(opts.connect.device, "STM32H723VG");
        assert_eq!(opts.connect.interface, Interface::Swd);
        assert_eq!(opts.connect.speed_khz, 8000);
        assert_eq!(opts.probe.kind, ProbeKind::Auto);
        assert_eq!(opts.probe.selector.as_deref(), Some("556677"));
        assert_eq!(
            opts.probe.dll.as_deref(),
            Some(std::path::Path::new("/opt/segger/libjlinkarm.so"))
        );
        assert_eq!(opts.elf, dir.join("build/app.elf"));
        assert_eq!(
            opts.project.svd.as_deref(),
            Some(dir.join("chip.svd").to_string_lossy().as_ref())
        );

        // Explicit DAP arguments override project.yaml and local.yaml.
        let custom_elf = dir.join("custom.elf");
        let overridden = launch_options(&json!({
            "workspaceFolder": dir,
            "device": "STM32G474RE",
            "interface": "JTAG",
            "speed": 2000,
            "serial": 112233,
            "elf": custom_elf,
        }))
        .unwrap();
        assert_eq!(overridden.connect.device, "STM32G474RE");
        assert_eq!(overridden.connect.interface, Interface::Jtag);
        assert_eq!(overridden.connect.speed_khz, 2000);
        assert_eq!(overridden.probe.selector.as_deref(), Some("112233"));
        assert_eq!(overridden.elf, custom_elf);

        // New `probe:` section in local.yaml works and DAP `probeKind`/`serial` can override it.
        std::fs::write(
            dir.join(".haltd/local.yaml"),
            "probe:\n  kind: xrdap\n  selector: \"tcp:xrdap-1a2b.local\"\n",
        )
        .unwrap();
        let xrdap_opts = launch_options(&json!({ "workspaceFolder": dir })).unwrap();
        let pinned = launch_options(&json!({
            "workspaceFolder": dir, "probe": {"expectedSerial":"XR-123"}
        }))
        .unwrap();
        assert_eq!(pinned.probe.expected_serial.as_deref(), Some("XR-123"));
        assert_eq!(pinned.probe.selector, xrdap_opts.probe.selector);
        assert!(xrdap_opts.probe.expected_serial.is_none());
        assert_eq!(xrdap_opts.probe.kind, ProbeKind::XrDap);
        assert_eq!(
            xrdap_opts.probe.selector.as_deref(),
            Some("tcp:xrdap-1a2b.local")
        );

        let override_probe = launch_options(&json!({
            "workspaceFolder": dir,
            "probeKind": "jlink",
            "serial": "69402581",
        }))
        .unwrap();
        assert_eq!(override_probe.probe.kind, ProbeKind::JLink);
        assert_eq!(override_probe.probe.selector.as_deref(), Some("69402581"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
