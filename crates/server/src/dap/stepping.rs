//! Preview DAP step admission and out-of-band interruption. Only the controller
//! runs the engine. The socket reader owns neither a session nor a probe handle.

#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::Arc;

use engine::session::{EngineError, RunState, StopReason, MAIN_THREAD};
use engine::step::{StepGranularity, StepKind};
use haltd_session::broker::BrokerPhase;
#[cfg(test)]
use haltd_session::broker::{FeedbackOutcome, RequestId};

use serde_json::{json, Value};

use super::{Dap, Handled, V2Runtime};

use crate::controller::{Ingress, StepGate};

impl StepGate {
    pub(crate) fn intercept(&self, runtime: &V2Runtime, request: &Value) -> Option<Handled> {
        let command = match request["command"].as_str().unwrap_or_default() {
            "next" | "stepIn" | "stepOut" => Ingress::Step,
            "pause" => Ingress::Pause,
            "cancel" => Ingress::Cancel(request["arguments"]["requestId"].as_u64()),
            "terminate" | "disconnect" | "<closed>" => Ingress::Close,
            "haltd/reload" | "restart" => Ingress::Reload,
            "haltd/brokerStatus" | "haltd/runPin" | "haltd/runStop" => Ingress::Observe,
            "haltd/runStart" => Ingress::StartRun,
            "haltd/toolCancel" | "haltd/toolFinish" => Ingress::FinishTool,
            "setBreakpoints"
            | "setFunctionBreakpoints"
            | "setExceptionBreakpoints"
            | "setDataBreakpoints"
            | "configurationDone" => Ingress::Configure,
            _ => Ingress::Other,
        };
        self.reserve(runtime, command, request["seq"].as_u64())
            .map(|result| {
                result.map(|id| {
                    if command == Ingress::Pause && id.is_none() {
                        json!({"haltdCancelRequested":true})
                    } else {
                        json!({"haltdCancelRequested":true,"requestId":id})
                    }
                })
            })
    }
}

impl Dap {
    pub(crate) fn step_gate(&self) -> StepGate {
        self.core.steps.clone()
    }

    pub(super) fn step(&mut self, request: &Value, kind: StepKind) -> bool {
        let args = &request["arguments"];
        let granularity = match &args["granularity"] {
            Value::Null => StepGranularity::Source,
            Value::String(s) if s == "statement" || s == "line" => StepGranularity::Source,
            Value::String(s)
                if s == "instruction"
                    && args["threadId"]
                        .as_i64()
                        .is_none_or(|thread| thread == self.current_thread()) =>
            {
                StepGranularity::Instruction
            }
            _ => {
                self.core.steps.take();
                self.client.respond(
                    request,
                    Err("unsupported granularity or inactive thread".into()),
                );
                return true;
            }
        };
        if let Err(error) = self
            .core
            .prepare_step(&self.preview, request["seq"].as_u64())
        {
            self.core.steps.take();
            self.client.respond(request, Err(error));
            return true;
        }
        self.forget_handles();
        self.client.respond(request, Ok(json!({})));
        let _ = self.execute_step(kind, granularity);
        true
    }

    pub(super) fn execute_step(
        &mut self,
        kind: StepKind,
        granularity: StepGranularity,
    ) -> Result<(), String> {
        let result = self
            .core
            .session
            .as_mut()
            .ok_or_else(|| EngineError::Other("no target is connected".into()))
            .and_then(|session| session.step_at(kind, granularity));
        let outcome = result.as_ref().map(|_| ()).map_err(ToString::to_string);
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
                if !matches!(err, probe_api::ProbeError::BreakpointLimit { .. }) =>
            {
                self.fail_step(err)
            }
            Err(error) => {
                // A known placement limit can occur after many instructions.
                // Refresh the halt snapshot or poll_halted will report that
                // same PC change again as an external step.
                if !self.core.session.as_mut().is_some_and(|s| {
                    s.observe_stop(&StopReason::Pause).is_ok() && *s.state() == RunState::Halted
                }) {
                    self.fail_step(error);
                } else {
                    self.client.console(&format!("step failed: {error}"));
                    self.report_stop(&StopReason::Pause);
                }
            }
        }
        outcome
    }

    pub(super) fn fail_step(&mut self, cause: impl ToString) {
        self.fail_debug_operation(format!("step outcome uncertain: {}", cause.to_string()));
    }

    pub(super) fn fail_debug_operation(&mut self, reason: String) {
        let preview = &self.preview;
        let closing = self.core.steps.closing();
        preview.hardware_lost(&reason);
        if let Some(session) = &self.core.session {
            // Also covers a new session not yet published to the sampler.
            session.probe_handle().retire();
        }
        self.core.steps.take();
        self.core.steps.finish_reload();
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
        self.core
            .steps
            .active()
            .is_none_or(|op_id| self.preview.broker().phase() == BrokerPhase::Stepping { op_id })
    }

    pub(super) fn end_active_step(&mut self) {
        let preview = &self.preview;
        match self.core.steps.complete(preview) {
            Ok(true) => {
                if let Some(session) = &mut self.core.session {
                    session.set_cancel_token(self.core.cancel.clone());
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
    use crate::launch::LaunchProfile;

    #[test]
    fn pipelined_cancel_survives_entry_stop_and_cannot_cross_steps() {
        let profile = LaunchProfile::for_cache_root(&std::env::temp_dir());
        let preview = V2Runtime::default_for_profile(profile, None).unwrap();
        preview.on_dap_connected("dap");
        let gate = StepGate::default();
        let first = json!({"command":"next", "seq":1});
        let cancel = json!({"command":"cancel","seq":2,"arguments":{"requestId":1}});
        assert!(gate.intercept(&preview, &first).is_none());
        assert!(gate.intercept(&preview, &cancel).unwrap().is_ok());
        assert!(!gate.complete(&preview).unwrap()); // configurationDone
        let token = gate.admit(&preview, Some(1)).unwrap();
        assert!(token.load(Ordering::SeqCst));
        let op = gate.active().unwrap();
        assert!(gate.complete(&preview).unwrap());
        let next = gate.admit(&preview, Some(3)).unwrap();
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
        let profile = LaunchProfile::for_cache_root(&std::env::temp_dir());
        let preview = V2Runtime::default_for_profile(profile, None).unwrap();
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
        let profile = LaunchProfile::for_cache_root(&std::env::temp_dir());
        let preview = V2Runtime::default_for_profile(profile, None).unwrap();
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
