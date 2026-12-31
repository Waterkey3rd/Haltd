//! Target state belongs to the controller loop, never to the socket reader.
use crate::{diagnose::Diagnostic, runtime::V2Runtime};
use engine::session::{RunState, Session};
use haltd_contracts::StopId;
use haltd_session::{
    broker::{BrokerPhase, FeedbackOutcome, RequestId},
    compat::OperationId,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Ingress {
    Step,
    Pause,
    Cancel(Option<u64>),
    Close,
    Reload,
    Observe,
    StartRun,
    FinishTool,
    Configure,
    Other,
}

pub(crate) struct SessionController {
    pub session: Option<Session>,
    pub cancel: Arc<AtomicBool>,
    pub steps: StepGate,
    next_stop: StopId,
    pub code_epoch: Arc<()>,
    pub active_stop: Option<StopId>,
}

impl SessionController {
    pub fn new(mut session: Option<Session>, cancel: Arc<AtomicBool>) -> Self {
        if let Some(s) = &mut session {
            s.set_cancel_token(cancel.clone());
        }
        Self {
            session,
            cancel,
            steps: StepGate::default(),
            next_stop: StopId::INITIAL,
            active_stop: None,
            code_epoch: Arc::default(),
        }
    }

    pub fn enter_stop(&mut self) -> StopId {
        let id = self.next_stop;
        self.next_stop.advance().expect("stop counter exhausted");
        self.active_stop = Some(id);
        id
    }

    pub fn prepare_step(
        &mut self,
        runtime: &V2Runtime,
        seq: Option<u64>,
    ) -> Result<(), Diagnostic> {
        let session = self.session.as_mut().ok_or("no target is connected")?;
        session.ensure_runnable().map_err(Diagnostic::from)?;
        if *session.state() != RunState::Halted {
            return Err("the target is running".into());
        }
        session.set_cancel_token(self.steps.admit(runtime, seq)?);
        Ok(())
    }
}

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
    fn new(seq: Option<u64>) -> Self {
        Self {
            seq,
            op: None,
            cancel: Arc::default(),
            closing: false,
        }
    }

    fn interrupt(
        &mut self,
        preview: &V2Runtime,
        kind: Ingress,
        seq: Option<u64>,
    ) -> Result<Option<u64>, Diagnostic> {
        let command = match kind {
            Ingress::Cancel(id) if id.is_none() || self.seq != id => return Err(STALE.into()),
            Ingress::Cancel(_) => "cancel",
            Ingress::Pause => "pause",
            Ingress::Close => {
                self.closing = true;
                "disconnect"
            }
            _ => unreachable!(),
        };
        if let Some(op) = self.op {
            let owner = preview.dap_owner().ok_or(STALE)?;
            let result = preview.broker().cancel_operation(
                RequestId(seq.unwrap_or(0)),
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
        Ok(self.seq)
    }
}

impl StepGate {
    /// Return a response for requests that must not wait in the controller
    /// FIFO. Offline Run operations never touch the target.
    pub(crate) fn reserve(
        &self,
        preview: &V2Runtime,
        command: Ingress,
        seq: Option<u64>,
    ) -> Option<Result<Option<u64>, Diagnostic>> {
        use Ingress::{
            Cancel, Close, Configure, FinishTool, Observe, Pause, Reload, StartRun,
            Step as StepRequest,
        };
        let mut slot = self.slot.lock().expect("step gate");
        let Some(step) = slot.as_mut() else {
            // Reserve at ingress: a write in the same TCP packet must not
            // wait in the FIFO until the generation has already changed.
            let mut reload = self.reload.lock().expect("reload gate");
            if reload.pending || preview.is_reloading() {
                return match command {
                    Pause if reload.run_to_main.is_some() => {
                        if let Some(token) = &reload.run_to_main {
                            token.store(true, Ordering::SeqCst);
                        }
                        Some(Ok(None))
                    }
                    Close => {
                        // A previous connection's delayed EOF cannot cancel a
                        // newer owner's reload, even if the DAP name is reused.
                        reload.closed = true;
                        if let Some(op) = reload.op {
                            drop(reload);
                            preview.fail_reload(op, "controller disconnected during reload");
                        }
                        None
                    }
                    Observe => None,
                    _ => Some(Err(
                        "reload in progress; request rejected (queued=false)".into()
                    )),
                };
            }
            if matches!(
                preview.broker().phase(),
                BrokerPhase::ToolTransaction { .. }
            ) && !matches!(command, Close | Observe | FinishTool)
            {
                return Some(Err(
                    "tool transaction in progress; request rejected (queued=false)".into(),
                ));
            }
            // DAP clients pipeline configuration for different source files.
            // Preserve that FIFO; never replay a run-control or target write.
            if matches!(preview.broker().phase(), BrokerPhase::Breakpoints { .. })
                && !matches!(command, Close | Configure | Observe | StartRun)
            {
                return Some(Err(
                    "breakpoint update in progress; request rejected (queued=false)".into(),
                ));
            }
            if !matches!(
                preview.broker().phase(),
                BrokerPhase::RecoveryRequired { .. }
            ) {
                if matches!(command, Reload) {
                    reload.pending = true;
                }
                if matches!(command, StepRequest) {
                    *slot = Some(Step::new(seq));
                }
            }
            return None;
        };
        match command {
            Pause | Cancel(_) => Some(step.interrupt(preview, command, seq)),
            Close => {
                if !step.closing {
                    let _ = step.interrupt(preview, command, seq);
                }
                None // Controller still owns teardown and its response.
            }
            Observe | StartRun => None,
            _ => Some(Err(BUSY.into())),
        }
    }

    pub(crate) fn admit_reload(&self, preview: &V2Runtime) -> probe_api::Result<OperationId> {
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
    pub(crate) fn reload_pause(&self, token: Option<Arc<AtomicBool>>) {
        self.reload.lock().expect("reload gate").run_to_main = token;
    }

    pub(crate) fn finish_reload(&self) {
        *self.reload.lock().expect("reload gate") = ReloadSlot::default();
    }

    pub(crate) fn admit(
        &self,
        preview: &V2Runtime,
        seq: Option<u64>,
    ) -> Result<Arc<AtomicBool>, Diagnostic> {
        let mut slot = self.slot.lock().expect("step gate");
        let step = slot.get_or_insert_with(|| Step::new(seq));
        let op = preview
            .begin_stepping()
            .map_err(|err| Diagnostic::from(err.to_string()))?;
        step.op = Some(op);
        Ok(Arc::clone(&step.cancel))
    }

    pub(crate) fn active(&self) -> Option<OperationId> {
        self.slot.lock().expect("step gate").as_ref()?.op
    }

    pub(crate) fn closing(&self) -> bool {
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

    pub(crate) fn complete(
        &self,
        preview: &V2Runtime,
    ) -> Result<bool, haltd_session::SessionError> {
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

    pub(crate) fn take(&self) -> Option<OperationId> {
        self.slot.lock().expect("step gate").take()?.op
    }
}

pub(crate) fn parse_address(reference: &str, offset: i64) -> Result<u32, Diagnostic> {
    let base = match reference.strip_prefix("0x") {
        Some(digits) => u64::from_str_radix(digits, 16),
        None => reference.parse(),
    }
    .map_err(|_| format!("invalid memory reference {reference:?}"))?;
    probe_api::Address(base)
        .offset(offset)
        .and_then(|addr| addr.range32(1))
        .map_err(|_| "the address is outside the address space".into())
}
