//! Run-control requests arriving over the data channel. The session belongs to
//! the DAP connection when there is one, so requests are handed to its thread.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use engine::fault;
use engine::session::{RunState, Session};
use probe_api::Progress;
use sampler::Sampler;
use serde_json::{json, Value};
use tsdb::EventKind;

use crate::dap::{binding_of, fault_json};
use crate::diagnose::Diagnostic;

pub enum Control {
    Halt,
    Go,
    Reset { halt: bool },
    Reload { elf: Option<PathBuf> },
    FaultInfo,
}

pub type ControlReply = Sender<Result<Value, Diagnostic>>;

/// What the DAP connection's loop receives.
pub enum Incoming {
    Dap(Value),
    Control(Control, ControlReply),
}

/// Reaches whoever currently owns the session.
#[derive(Default)]
pub struct ControlBus {
    controller: Mutex<Option<Sender<Incoming>>>,
    idle: Mutex<Option<IdleSession>>,
}

struct IdleSession {
    session: Arc<Mutex<Option<Session>>>,
    sampler: Arc<Sampler>,
}

impl ControlBus {
    pub fn new(session: Arc<Mutex<Option<Session>>>, sampler: Arc<Sampler>) -> Arc<Self> {
        let bus = Self::default();
        *bus.idle.lock().expect("bus lock") = Some(IdleSession { session, sampler });
        Arc::new(bus)
    }

    pub fn set_controller(&self, sender: Option<Sender<Incoming>>) {
        *self.controller.lock().expect("bus lock") = sender;
    }

    pub fn has_controller(&self) -> bool {
        self.controller.lock().expect("bus lock").is_some()
    }

    pub fn send(&self, command: Control, reply: ControlReply) {
        let controller = self.controller.lock().expect("bus lock").clone();
        if let Some(controller) = controller {
            let _ = controller.send(Incoming::Control(command, reply));
            return;
        }
        let idle = self.idle.lock().expect("bus lock");
        let Some(idle) = idle.as_ref() else {
            let _ = reply.send(Err("no target is connected".into()));
            return;
        };
        let mut session = idle.session.lock().expect("session lock");
        let result = match session.as_mut() {
            Some(session) => run_idle(session, &idle.sampler, command),
            None => Err("no target is connected".into()),
        };
        let _ = reply.send(result);
    }
}

/// Serve a request with no debug client attached.
fn run_idle(
    session: &mut Session,
    sampler: &Arc<Sampler>,
    command: Control,
) -> Result<Value, Diagnostic> {
    let fail = Diagnostic::from;
    match command {
        Control::Halt => {
            if *session.state() == RunState::Running {
                session.pause().map_err(fail)?;
                sampler.note_event(EventKind::Halted, json!({"reason": "pause"}));
            }
        }
        Control::Go => {
            session.resume().map_err(fail)?;
            sampler.note_event(EventKind::Resumed, json!({}));
        }
        Control::Reset { halt } => {
            session.reset_halt().map_err(fail)?;
            if !halt {
                session.resume().map_err(fail)?;
            }
            sampler.note_event(EventKind::Reset, json!({"halt": halt}));
            return Ok(json!({"halted": halt}));
        }
        Control::Reload { elf } => {
            sampler.unbind();
            let result = session.reload(elf, |_: Progress| {});
            let resumed = result.is_ok() && session.resume().is_ok();
            sampler.bind(binding_of(session));
            result.map_err(fail)?;
            if !resumed {
                return Err("the image loaded but the target did not start".into());
            }
            sampler.note_event(EventKind::Reload, json!({}));
        }
        Control::FaultInfo => {
            if *session.state() == RunState::Halted {
                let report = session.fault_report().map_err(fail)?;
                return Ok(fault_json(&report));
            }
            let registers = session.fault_registers().map_err(fail)?;
            let causes = fault::decode_causes(&registers);
            let address = fault::fault_address(&registers);
            let imprecise = fault::is_imprecise(&registers);
            let causes_json: Vec<Value> = causes
                .iter()
                .map(|c| json!({"register": c.register, "name": c.name, "meaning": c.meaning}))
                .collect();
            let mut out = json!({
                "exception": 0,
                "name": "Running",
                "summary": if causes.is_empty() {
                    "No latched fault bits".to_owned()
                } else {
                    fault::summarize(3, &registers)
                },
                "causes": causes_json,
                "imprecise": imprecise,
                "cfsr": format!("{:#010x}", registers.cfsr),
                "hfsr": format!("{:#010x}", registers.hfsr),
                "mmfar": format!("{:#010x}", registers.mmfar),
                "bfar": format!("{:#010x}", registers.bfar),
                "afsr": format!("{:#010x}", registers.afsr),
                "halted": false,
            });
            if let Some((reg, addr)) = address {
                out["address"] = json!({"register": reg, "value": format!("{addr:#010x}")});
            }
            return Ok(out);
        }
    }
    Ok(json!({}))
}
