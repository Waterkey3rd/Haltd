//! Run-control requests arriving over the data channel. The session belongs to
//! the DAP connection when there is one, so requests are handed to its thread.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use engine::fault;
use engine::session::{RunState, Session, MAIN_THREAD};
use probe_api::actor::Priority;
use probe_api::{BpKind, Probe, ProbeError, Progress};
use sampler::Sampler;
use serde_json::{json, Value};
use symbols::SymbolDb;
use tsdb::EventKind;

use crate::dap::{binding_of, fault_json};
use crate::diagnose::Diagnostic;

pub enum Control {
    Halt,
    Go,
    Reset {
        halt: bool,
    },
    Reload {
        elf: Option<PathBuf>,
    },
    FaultInfo,
    RtosTasks {
        halt: bool,
        backtrace: bool,
    },
    BreakAt {
        target: String,
        timeout_ms: u64,
        locals: bool,
        backtrace: bool,
        resume: bool,
    },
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
        Control::RtosTasks { halt, backtrace } => {
            return run_rtos_tasks(session, halt, backtrace);
        }
        Control::BreakAt {
            target,
            timeout_ms,
            locals,
            backtrace,
            resume,
        } => {
            let out = run_break_at(session, &target, timeout_ms, locals, backtrace, resume)?;
            if resume {
                sampler.note_event(EventKind::Resumed, json!({}));
            } else {
                sampler.note_event(EventKind::Halted, json!({"reason": "breakpoint"}));
            }
            return Ok(out);
        }
    }
    Ok(json!({}))
}

pub(crate) fn run_rtos_tasks(
    session: &mut Session,
    halt: bool,
    backtrace: bool,
) -> Result<Value, Diagnostic> {
    let need_halt = halt || backtrace;
    let was_running = *session.state() == RunState::Running;
    if need_halt && was_running {
        session.pause().map_err(Diagnostic::from)?;
    }

    let out = (|| -> Result<Value, Diagnostic> {
        let Some(list) = session.task_list().map_err(Diagnostic::from)? else {
            return Err("this image does not contain FreeRTOS".into());
        };
        let mut json_tasks = Vec::with_capacity(list.tasks.len());
        for task in &list.tasks {
            let bt_json: Vec<Value> = if backtrace {
                let (frames, _) = session
                    .unwind_frames(i64::from(task.tcb))
                    .map_err(Diagnostic::from)?;
                frames
                    .iter()
                    .map(|f| {
                        json!({
                            "pc": format!("{:#010x}", f.pc),
                            "sp": format!("{:#010x}", f.sp),
                            "function": f.function,
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            json_tasks.push(json!({
                "name": task.name,
                "state": task.state.name(),
                "priority": task.priority,
                "tcb": format!("{:#010x}", task.tcb),
                "stackBase": format!("{:#010x}", task.stack_base),
                "stackFreeBytes": task.stack_free_bytes,
                "backtrace": bt_json,
            }));
        }
        Ok(json!({
            "ok": true,
            "kernelTaskCount": list.kernel_task_count,
            "tasks": json_tasks,
        }))
    })();

    if need_halt && was_running {
        let _ = session.resume();
    }
    out
}

fn resolve_bp_target(db: &SymbolDb, target: &str) -> Result<(u32, String), Diagnostic> {
    if let Some((file_part, line_str)) = target.rsplit_once(':') {
        if let Ok(line) = line_str.parse::<u32>() {
            let resolved = db.resolve_line(file_part, line).map_err(Diagnostic::from)?;
            let resolved = resolved.ok_or_else(|| {
                Diagnostic::from(symbols::SymbolError::NotFound(format!(
                    "no code near {file_part}:{line}"
                )))
            })?;
            let addr = resolved.addresses.first().copied().ok_or_else(|| {
                Diagnostic::from(symbols::SymbolError::NotFound(format!(
                    "no address for {file_part}:{line}"
                )))
            })?;
            return Ok((addr, format!("{}:{}", resolved.file, resolved.line)));
        }
    }
    let funcs = db.functions(target);
    let found = funcs.first().ok_or_else(|| {
        Diagnostic::from(symbols::SymbolError::NotFound(format!(
            "no function named {target:?}"
        )))
    })?;
    let addr = db
        .after_prologue(found.low, found.high)
        .unwrap_or(found.low);
    Ok((addr, found.name.clone()))
}

pub(crate) fn run_break_at(
    session: &mut Session,
    target: &str,
    timeout_ms: u64,
    include_locals: bool,
    include_backtrace: bool,
    resume_after: bool,
) -> Result<Value, Diagnostic> {
    let (bp_addr, label) = resolve_bp_target(session.symbols(), target)?;
    let probe = session.probe_handle();
    let bp = probe
        .call_blocking(Priority::P0, move |p: &mut dyn Probe| {
            p.breakpoint_hook()
                .ok_or_else(|| ProbeError::Unsupported("breakpoints".to_owned()))?
                .set_bp(bp_addr, BpKind::Hw)
        })
        .map_err(Diagnostic::from)?
        .map_err(Diagnostic::from)?;

    let timeout = Duration::from_millis(timeout_ms);
    let wait_res = (|| -> Result<bool, Diagnostic> {
        if *session.state() != RunState::Running {
            session.resume().map_err(Diagnostic::from)?;
        }
        let started = Instant::now();
        while started.elapsed() < timeout {
            if session.poll().map_err(Diagnostic::from)?.is_some() {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = session.pause();
        Ok(false)
    })();

    let clear_res = probe
        .call_blocking(Priority::P0, move |p: &mut dyn Probe| {
            p.breakpoint_hook()
                .ok_or_else(|| ProbeError::Unsupported("breakpoints".to_owned()))?
                .clear_bp(bp)
        })
        .map_err(Diagnostic::from)?;
    let reached = wait_res?;
    clear_res.map_err(Diagnostic::from)?;

    if !reached {
        return Err(Diagnostic::timeout(format!(
            "{label} ({bp_addr:#010x}) was not reached within {}ms",
            timeout_ms
        )));
    }

    let thread = session.current_thread().unwrap_or(MAIN_THREAD);
    let (frames, stop_reason) = session.unwind_frames(thread).map_err(Diagnostic::from)?;
    let regs = session
        .registers_view(thread, 0)
        .map_err(Diagnostic::from)?;
    let reg_u32 =
        |name: &str| -> Option<u32> { regs.iter().find(|(k, _)| k == name).map(|(_, v)| *v) };
    let pc = reg_u32("pc")
        .or_else(|| frames.first().map(|f| f.pc))
        .unwrap_or(0);
    let sp = reg_u32("sp")
        .or_else(|| frames.first().map(|f| f.sp))
        .unwrap_or(0);
    let lr = reg_u32("lr")
        .or_else(|| frames.first().and_then(|f| f.registers[14]))
        .unwrap_or(0);

    let locals_json: Vec<Value> = if include_locals {
        session
            .locals(thread, 0)
            .map_err(Diagnostic::from)?
            .into_iter()
            .map(|v| {
                json!({
                    "name": v.name,
                    "type": v.type_name,
                    "value": v.value,
                    "address": v
                        .place
                        .filter(Session::place_in_memory)
                        .map(|p| format!("{:#010x}", p.addr)),
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let frames_json: Vec<Value> = if include_backtrace {
        let db = session.symbols().clone();
        frames
            .iter()
            .enumerate()
            .map(|(depth, f)| {
                let loc = db.line_at(f.lookup_pc).ok().flatten();
                json!({
                    "depth": depth,
                    "pc": format!("{:#010x}", f.pc),
                    "sp": format!("{:#010x}", f.sp),
                    "function": f.function,
                    "file": loc.as_ref().map(|l| &l.file),
                    "line": loc.as_ref().map(|l| l.line),
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    if resume_after {
        session.resume().map_err(Diagnostic::from)?;
    }

    Ok(json!({
        "ok": true,
        "target": label,
        "breakpointAddress": format!("{bp_addr:#010x}"),
        "pc": format!("{pc:#010x}"),
        "sp": format!("{sp:#010x}"),
        "lr": format!("{lr:#010x}"),
        "stopReason": format!("{stop_reason:?}"),
        "locals": locals_json,
        "backtrace": frames_json,
        "resumed": resume_after,
    }))
}
