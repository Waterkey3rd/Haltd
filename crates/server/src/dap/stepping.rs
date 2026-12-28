//! Preview DAP step admission and out-of-band interruption. Only the controller
//! runs the engine. The socket reader owns neither a session nor a probe handle.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use engine::session::{EngineError, RunState, StopReason, MAIN_THREAD};
use engine::step::StepKind;
use haltd_session::broker::{BrokerPhase, FeedbackOutcome, RequestId};
use haltd_session::compat::OperationId;
use serde_json::{json, Value};

use super::{fail, Dap, Diagnostic, Handled, PreviewRuntime};

const BUSY: &str = "step in progress; request rejected (queued=false)";
const STALE: &str = "cancel requestId does not identify the active step";

/// One slot per connection. Reserve it at ingress, not after acknowledging
/// the step: a client may send step + pause in one TCP packet.
#[derive(Clone, Default)]
pub(crate) struct StepGate {
    slot: Arc<Mutex<Option<Step>>>,
    reload: Arc<Mutex<ReloadSlot>>,
}

#[derive(Default)]
struct ReloadSlot {
    pending: bool,
    closed: bool,
    op: Option<OperationId>,
    run_to_main: Option<Arc<AtomicBool>>,
}

struct Step {
    seq: Option<u64>,
    op: Option<OperationId>,
    cancel: Arc<AtomicBool>,
    closing: bool,
}

impl Step {
    fn new(request: &Value) -> Self {
        Self {
            seq: request["seq"].as_u64(),
            op: None,
            cancel: Arc::default(),
            closing: false,
        }
    }

    fn interrupt(&mut self, preview: &PreviewRuntime, request: &Value) -> Handled {
        let command = request["command"].as_str().unwrap_or_default();
        if command == "cancel"
            && (self.seq.is_none() || request["arguments"]["requestId"].as_u64() != self.seq)
        {
            return Err(STALE.into());
        }
        self.closing |= matches!(command, "disconnect" | "terminate" | "<closed>");
        if let Some(op) = self.op {
            let owner = preview.dap_owner().ok_or(STALE)?;
            let result = preview.broker().cancel_operation(
                RequestId(request["seq"].as_u64().unwrap_or(0)),
                owner,
                op,
                command,
                |_| {
                    self.cancel.store(true, Ordering::SeqCst);
                    Ok(())
                },
            );
            if !matches!(result.outcome, FeedbackOutcome::Cancelled { .. }) {
                return Err(STALE.into());
            }
        } else {
            // Pre-admission: no hardware authority yet. This token can only
            // suppress execution of this exact request, never its successor.
            self.cancel.store(true, Ordering::SeqCst);
        }
        Ok(json!({"haltdCancelRequested": true, "requestId": self.seq}))
    }
}

impl StepGate {
    /// Return a response for requests that must not wait in the controller
    /// FIFO. Offline Run operations never touch the target.
    pub(crate) fn intercept(&self, preview: &PreviewRuntime, request: &Value) -> Option<Handled> {
        let command = request["command"].as_str().unwrap_or_default();
        let mut slot = self.slot.lock().expect("step gate");
        let Some(step) = slot.as_mut() else {
            // Reserve at ingress: a write in the same TCP packet must not
            // wait in the FIFO until the generation has already changed.
            let mut reload = self.reload.lock().expect("reload gate");
            if reload.pending || preview.is_reloading() {
                return match command {
                    "pause" if reload.run_to_main.is_some() => {
                        if let Some(token) = &reload.run_to_main {
                            token.store(true, Ordering::SeqCst);
                        }
                        Some(Ok(json!({"haltdCancelRequested":true})))
                    }
                    "disconnect" | "terminate" | "<closed>" => {
                        // A previous connection's delayed EOF cannot cancel a
                        // newer owner's reload, even if the DAP name is reused.
                        reload.closed = true;
                        if let Some(op) = reload.op {
                            drop(reload);
                            preview.fail_reload(op, "controller disconnected during reload");
                        }
                        None
                    }
                    "haltd/previewStatus" | "haltd/previewRunPin" | "haltd/previewRunStop" => None,
                    _ => Some(Err(
                        "reload in progress; request rejected (queued=false)".into()
                    )),
                };
            }
            if matches!(
                preview.broker().phase(),
                BrokerPhase::ToolTransaction { .. }
            ) && !matches!(
                command,
                "disconnect"
                    | "terminate"
                    | "<closed>"
                    | "haltd/previewStatus"
                    | "haltd/previewToolCancel"
                    | "haltd/previewToolFinish"
                    | "haltd/previewRunPin"
                    | "haltd/previewRunStop"
            ) {
                return Some(Err(
                    "tool transaction in progress; request rejected (queued=false)".into(),
                ));
            }
            // DAP clients pipeline configuration for different source files.
            // Preserve that FIFO; never replay a run-control or target write.
            if matches!(preview.broker().phase(), BrokerPhase::Breakpoints { .. })
                && !matches!(
                    command,
                    "disconnect"
                        | "terminate"
                        | "<closed>"
                        | "setBreakpoints"
                        | "setFunctionBreakpoints"
                        | "setExceptionBreakpoints"
                        | "setDataBreakpoints"
                        | "configurationDone"
                        | "haltd/previewStatus"
                        | "haltd/previewRunStart"
                        | "haltd/previewRunPin"
                        | "haltd/previewRunStop"
                )
            {
                return Some(Err(
                    "breakpoint update in progress; request rejected (queued=false)".into(),
                ));
            }
            if !matches!(
                preview.broker().phase(),
                BrokerPhase::RecoveryRequired { .. }
            ) {
                if matches!(command, "restart" | "haltd/reload") {
                    reload.pending = true;
                }
                if matches!(command, "next" | "stepIn" | "stepOut") {
                    *slot = Some(Step::new(request));
                }
            }
            return None;
        };
        match command {
            "pause" | "cancel" => Some(step.interrupt(preview, request)),
            "disconnect" | "terminate" | "<closed>" => {
                if !step.closing {
                    let _ = step.interrupt(preview, request);
                }
                None // Controller still owns teardown and its response.
            }
            "haltd/previewStatus"
            | "haltd/previewRunPin"
            | "haltd/previewRunStop"
            | "haltd/previewRunStart" => None,
            _ => Some(Err(BUSY.into())),
        }
    }

    pub(super) fn admit_reload(&self, preview: &PreviewRuntime) -> probe_api::Result<OperationId> {
        let mut slot = self.reload.lock().expect("reload gate");
        if slot.closed {
            return Err(probe_api::ProbeError::NotConnected);
        }
        let op = preview
            .begin_reload()
            .map_err(|e| probe_api::ProbeError::Other(e.to_string()))?;
        slot.op = Some(op);
        Ok(op)
    }

    /// Only the post-rebind run to main is interruptible, never the flash writer.
    pub(super) fn reload_pause(&self, token: Option<Arc<AtomicBool>>) {
        self.reload.lock().expect("reload gate").run_to_main = token;
    }

    pub(super) fn finish_reload(&self) {
        *self.reload.lock().expect("reload gate") = ReloadSlot::default();
    }

    fn admit(
        &self,
        preview: &PreviewRuntime,
        request: &Value,
    ) -> Result<Arc<AtomicBool>, Diagnostic> {
        let mut slot = self.slot.lock().expect("step gate");
        let step = slot.get_or_insert_with(|| Step::new(request));
        let op = preview
            .begin_stepping()
            .map_err(|err| Diagnostic::from(err.to_string()))?;
        step.op = Some(op);
        Ok(Arc::clone(&step.cancel))
    }

    pub(super) fn active(&self) -> Option<OperationId> {
        self.slot.lock().expect("step gate").as_ref()?.op
    }

    pub(super) fn closing(&self) -> bool {
        self.slot
            .lock()
            .expect("step gate")
            .as_ref()
            .is_some_and(|s| s.op.is_some() && s.closing)
    }

    pub(crate) fn needs_poll(&self) -> bool {
        self.slot
            .lock()
            .expect("step gate")
            .as_ref()
            .is_some_and(|s| s.op.is_some() && !s.closing && s.cancel.load(Ordering::SeqCst))
    }

    fn complete(&self, preview: &PreviewRuntime) -> Result<bool, haltd_session::SessionError> {
        let mut slot = self.slot.lock().expect("step gate");
        // An entry stop can be published while the reader already holds a
        // pre-cancelled, unadmitted step. Teardown owns a closing operation.
        let Some(op) = slot.as_ref().filter(|s| !s.closing).and_then(|s| s.op) else {
            return Ok(false);
        };
        preview.end_stepping(op)?;
        *slot = None;
        Ok(true)
    }

    pub(super) fn take(&self) -> Option<OperationId> {
        self.slot.lock().expect("step gate").take()?.op
    }
}

impl Dap {
    pub(crate) fn step_gate(&self) -> StepGate {
        self.steps.clone()
    }

    fn prepare_step(&mut self, request: &Value) -> Result<(), Diagnostic> {
        if let Some(preview) = &self.preview {
            let session = self.session.as_mut().ok_or("no target is connected")?;
            session.ensure_runnable().map_err(fail)?;
            if *session.state() != RunState::Halted {
                return Err("the target is running".into());
            }
            session.set_cancel_token(self.steps.admit(preview, request)?);
        } else {
            self.cancel.store(false, Ordering::SeqCst);
        }
        Ok(())
    }

    pub(super) fn step(&mut self, request: &Value, kind: StepKind) -> bool {
        if let Err(error) = self.prepare_step(request) {
            self.steps.take();
            self.client.respond(request, Err(error));
            return true;
        }
        self.forget_handles();
        self.client.respond(request, Ok(json!({})));
        let result = self
            .session
            .as_mut()
            .ok_or_else(|| EngineError::Other("no target is connected".into()))
            .and_then(|session| session.step_latched(kind));
        match result {
            Ok(StopReason::StillRunning) => {
                self.client.console(
                    "This step has not finished, so the target keeps running. \
                     It stops when the step completes; Pause stops it now.",
                );
                self.note_running();
                self.client.event(
                    "continued",
                    json!({"threadId": MAIN_THREAD, "allThreadsContinued": true}),
                );
            }
            Ok(reason) => self.report_stop(&reason),
            Err(EngineError::Probe(err))
                if self.preview.is_some()
                    && !matches!(err, probe_api::ProbeError::BreakpointLimit { .. }) =>
            {
                self.fail_step(err)
            }
            Err(error) => {
                // A known placement limit can occur after many instructions.
                // Refresh the halt snapshot or poll_halted will report that
                // same PC change again as an external step.
                if self.preview.is_some()
                    && !self.session.as_mut().is_some_and(|s| {
                        s.observe_stop(&StopReason::Pause).is_ok() && *s.state() == RunState::Halted
                    })
                {
                    self.fail_step(error);
                } else {
                    self.client.console(&format!("step failed: {error}"));
                    self.report_stop(&StopReason::Pause);
                }
            }
        }
        true
    }

    pub(super) fn fail_step(&mut self, cause: impl ToString) {
        self.fail_debug_operation(format!("step outcome uncertain: {}", cause.to_string()));
    }

    pub(super) fn fail_debug_operation(&mut self, reason: String) {
        let Some(preview) = &self.preview else { return };
        let closing = self.steps.closing();
        preview.hardware_lost(&reason);
        if let Some(session) = &self.session {
            // Also covers a new session not yet published to the sampler.
            session.probe_handle().retire();
        }
        self.steps.take();
        self.steps.finish_reload();
        self.forget_handles();
        self.sampler.transport_lost(reason.clone());
        tracing::warn!("Recovery required: {reason}");
        // Do not fabricate a stop/stop_id. A queued disconnect/terminate
        // already owns its response and any terminal notification.
        if !closing && !std::mem::replace(&mut self.finished, true) {
            self.client.console(&format!("Recovery required: {reason}"));
            self.client.event("terminated", json!({}));
        }
    }

    pub(super) fn current_step(&self) -> bool {
        match (self.steps.active(), &self.preview) {
            (Some(op_id), Some(preview)) => {
                preview.broker().phase() == BrokerPhase::Stepping { op_id }
            }
            _ => true,
        }
    }

    pub(super) fn end_active_step(&mut self) {
        let Some(preview) = &self.preview else { return };
        match self.steps.complete(preview) {
            Ok(true) => {
                if let Some(session) = &mut self.session {
                    session.set_cancel_token(self.cancel.clone());
                }
            }
            Ok(false) => {}
            Err(err) => self.fail_step(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::{Channel, LaunchProfile};

    #[test]
    fn pipelined_cancel_survives_entry_stop_and_cannot_cross_steps() {
        let profile = LaunchProfile::for_channel(Channel::Preview, &std::env::temp_dir());
        let preview = PreviewRuntime::default_for_profile(profile, None).unwrap();
        preview.on_dap_connected("dap");
        let gate = StepGate::default();
        let first = json!({"command":"next", "seq":1});
        let cancel = json!({"command":"cancel","seq":2,"arguments":{"requestId":1}});
        assert!(gate.intercept(&preview, &first).is_none());
        assert!(gate.intercept(&preview, &cancel).unwrap().is_ok());
        assert!(!gate.complete(&preview).unwrap()); // configurationDone
        let token = gate.admit(&preview, &first).unwrap();
        assert!(token.load(Ordering::SeqCst));
        let op = gate.active().unwrap();
        assert!(gate.complete(&preview).unwrap());
        let next = gate
            .admit(&preview, &json!({"command":"stepOut","seq":3}))
            .unwrap();
        assert!(gate.intercept(&preview, &cancel).unwrap().is_err());
        let owner = preview.dap_owner().unwrap();
        let stale = preview.broker().release_after_cleanup(
            RequestId(4),
            owner,
            "late disconnect",
            Some(op),
        );
        assert!(matches!(stale.outcome, FeedbackOutcome::Denied { .. }));
        assert!(!next.load(Ordering::SeqCst));
        assert!(gate.complete(&preview).unwrap());
    }

    #[test]
    fn reload_reservation_blocks_pipelined_mutations_and_stale_socket_eof() {
        let profile = LaunchProfile::for_channel(Channel::Preview, &std::env::temp_dir());
        let preview = PreviewRuntime::default_for_profile(profile, None).unwrap();
        preview.on_dap_connected("dap");
        let reader = StepGate::default();
        let old = StepGate::default();
        assert!(reader
            .intercept(&preview, &json!({"command":"restart"}))
            .is_none());
        for command in ["writeMemory", "setVariable", "continue", "next", "restart"] {
            assert!(reader
                .intercept(&preview, &json!({"command":command}))
                .unwrap()
                .is_err());
        }
        let op = reader.admit_reload(&preview).unwrap();
        let pause = json!({"command":"pause"});
        assert!(reader.intercept(&preview, &pause).unwrap().is_err());
        let token = Arc::new(AtomicBool::new(false));
        reader.reload_pause(Some(token.clone()));
        assert!(reader.intercept(&preview, &pause).unwrap().is_ok());
        assert!(token.load(Ordering::SeqCst));
        reader.reload_pause(None);
        let eof = json!({"command":"<closed>"});
        assert!(old.intercept(&preview, &eof).is_none());
        assert!(preview.is_flashing());
        assert!(reader.intercept(&preview, &eof).is_none());
        assert!(!preview.is_flashing());
        assert!(!preview.fail_reload(op, "delayed loss"));
    }

    #[test]
    fn reload_under_recovery_required_does_not_leak_reservation() {
        let profile = LaunchProfile::for_channel(Channel::Preview, &std::env::temp_dir());
        let preview = PreviewRuntime::default_for_profile(profile, None).unwrap();
        preview.on_dap_connected("dap");
        preview.hardware_lost("usb unplugged");

        let gate = StepGate::default();
        assert!(gate
            .intercept(&preview, &json!({"command":"haltd/reload"}))
            .is_none());
        // Must not be stuck reporting "reload in progress" on subsequent requests.
        assert!(gate
            .intercept(&preview, &json!({"command":"haltd/reload"}))
            .is_none());
        assert!(gate
            .intercept(&preview, &json!({"command":"readMemory"}))
            .is_none());
    }
}
