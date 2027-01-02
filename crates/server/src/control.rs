//! The controller thread owns session I/O and validates delegation before execution.

use crate::diagnose::Diagnostic;
use serde_json::Value;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub use haltd_session::broker::ControlIntentKind as Control;
pub type ControlReply = Sender<Result<Value, Diagnostic>>;

pub struct OperatorRequest {
    pub(crate) socket: crate::ws::Subscriptions,
    pub method: String,
    pub params: Value,
    pub queued: std::time::Instant,
}

pub enum Incoming {
    Operator(OperatorRequest, ControlReply),
    Diag(String, Value, ControlReply),
    Dap(Value),
    Control(Control, ControlReply),
}

#[derive(Default)]
pub struct ControlBus {
    controller: Mutex<Option<Sender<Incoming>>>,
}

impl ControlBus {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    pub fn set_controller(&self, sender: Option<Sender<Incoming>>) {
        *self.controller.lock().expect("bus lock") = sender;
    }

    pub fn has_controller(&self) -> bool {
        self.controller.lock().expect("bus lock").is_some()
    }

    pub(crate) fn operator(
        &self,
        method: &str,
        params: &Value,
        socket: &crate::ws::Subscriptions,
    ) -> Result<Value, Diagnostic> {
        let (tx, rx) = std::sync::mpsc::channel();
        let request = OperatorRequest {
            socket: socket.clone(),
            method: method.into(),
            params: params.clone(),
            queued: std::time::Instant::now(),
        };
        self.controller
            .lock()
            .expect("bus lock")
            .as_ref()
            .ok_or("no controller")?
            .send(Incoming::Operator(request, tx))
            .map_err(|_| "controller disconnected")?;
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "controller timeout or disconnect; outcome unknown")?
    }

    /// Execute a strictly read-only halted diagnostic snapshot on the controller thread.
    pub(crate) fn diag(&self, method: &str, params: Value) -> Result<Value, Diagnostic> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.controller
            .lock()
            .expect("bus lock")
            .as_ref()
            .ok_or("no controller")?
            .send(Incoming::Diag(method.into(), params, tx))
            .map_err(|_| "controller disconnected")?;
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "controller timeout or disconnect")?
    }

    pub(crate) fn send(&self, command: Control, reply: ControlReply) {
        if let Some(controller) = self.controller.lock().expect("bus lock").as_ref() {
            let _ = controller.send(Incoming::Control(command, reply));
        }
    }
}
