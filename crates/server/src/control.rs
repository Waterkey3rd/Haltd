//! Only broker-approved intents are forwarded to the active DAP owner.

use crate::diagnose::Diagnostic;
use serde_json::Value;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub use haltd_session::broker::ControlIntentKind as Control;
pub type ControlReply = Sender<Result<Value, Diagnostic>>;

pub enum Incoming {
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

    pub(crate) fn send(&self, command: Control, reply: ControlReply) {
        if let Some(controller) = self.controller.lock().expect("bus lock").as_ref() {
            let _ = controller.send(Incoming::Control(command, reply));
        }
    }
}
