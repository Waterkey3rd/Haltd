use std::sync::Arc;

use engine::session::{CycleDelta, FaultReport, Session};
use serde_json::{json, Value};
use symbols::{Scalar, ScalarKind};

use crate::diagnose::Diagnostic;

use super::{fail, hex, Dap, Handled, IMPRECISE_NOTE};

const NOT_READ: &str = "<not read: reading changes it>";
const WRITE_ONLY: &str = "<write-only>";
const UNREADABLE: &str = "<unreadable>";

pub(crate) fn fault_json(report: &FaultReport) -> Value {
    let registers = &report.registers;
    let causes: Vec<Value> = report
        .causes
        .iter()
        .map(|cause| json!({"register": cause.register, "name": cause.name, "meaning": cause.meaning}))
        .collect();
    let mut out = json!({
        "exception": report.exception,
        "name": report.exception_name,
        "summary": report.summary,
        "causes": causes,
        "imprecise": report.imprecise,
        "cfsr": hex(registers.cfsr),
        "hfsr": hex(registers.hfsr),
        "mmfar": hex(registers.mmfar),
        "bfar": hex(registers.bfar),
        "afsr": hex(registers.afsr),
        "thread": report.thread,
    });
    if report.imprecise {
        out["note"] = json!(IMPRECISE_NOTE);
    }
    if let Some((register, value)) = report.address {
        out["address"] = json!({"register": register, "value": hex(value)});
    }
    if let Some(pc) = report.pc {
        out["pc"] = json!(hex(pc));
    }
    if let Some(function) = &report.function {
        out["function"] = json!(function);
    }
    if let Some(location) = &report.location {
        out["file"] = json!(location.file);
        out["line"] = json!(location.line);
    }
    out
}

pub(super) fn cycles_json(delta: &CycleDelta) -> Value {
    json!({
        "cycles": delta.cycles,
        "coreHz": delta.core_hz,
        "microseconds": delta.microseconds,
        "wrapped": delta.wrapped,
    })
}

fn parse_word(text: &str) -> Result<u32, Diagnostic> {
    let scalar = Scalar {
        kind: ScalarKind::Unsigned,
        size: 4,
        bits: None,
    };
    Ok(scalar.encode(text)? as u32)
}

fn register_text(value: u32, bits: u32) -> String {
    format!("{value:#0width$x}", width = (bits as usize / 4) + 2)
}

/// A register's value, unless reading it would be harmful. `force` is the
/// user asking for this one register anyway.
pub(super) fn read_svd_register(
    session: &Session,
    register: &svd::Register,
    force: bool,
) -> (Option<u32>, String) {
    if register.access == svd::Access::WriteOnly {
        return (None, WRITE_ONLY.to_owned());
    }
    if register.read_has_side_effects && !force {
        return (None, NOT_READ.to_owned());
    }
    match session.read_peripheral_register(register) {
        Ok(value) => (Some(value), register_text(value, register.bits)),
        Err(_) => (None, UNREADABLE.to_owned()),
    }
}

pub(super) fn field_value_text(field: &svd::Field, register: u32) -> String {
    let value = field.extract(register);
    match field.value_name(value) {
        Some(name) => format!("{value} ({name})"),
        None => format!("{value}"),
    }
}

pub(super) fn field_bits(field: &svd::Field) -> String {
    if field.width == 1 {
        format!("[{}]", field.lsb)
    } else {
        format!("[{}:{}]", field.lsb + field.width - 1, field.lsb)
    }
}

/// A value for a field: a number, or one of the field's declared names.
fn field_value(field: &svd::Field, text: &str) -> Result<u32, Diagnostic> {
    let named = field
        .values
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(text.trim()))
        .map(|(value, _)| *value as u32);
    match named {
        Some(value) => Ok(value),
        None => parse_word(text),
    }
}

impl Dap {
    pub(super) fn exception_info(&mut self) -> Handled {
        let fault = self.fault.as_ref().ok_or("no fault at this stop")?;
        let mut message = fault["summary"].as_str().unwrap_or("").to_owned();
        if let Some(note) = fault["note"].as_str() {
            message.push('\n');
            message.push_str(note);
        }
        Ok(json!({
            "exceptionId": fault["name"],
            "description": message,
            "breakMode": "always",
            "details": {
                "message": fault["summary"],
                "typeName": fault["name"],
                "evaluateName": fault["function"],
            },
        }))
    }

    pub(super) fn fault_info(&mut self) -> Handled {
        if self.fault.is_none() && !self.is_running() {
            let report = self.session()?.fault_report().map_err(fail)?;
            let mut fault = fault_json(&report);
            if let Some(stop_id) = self.handles.active_stop() {
                fault["stopId"] = json!(stop_id.get());
            }
            return Ok(fault);
        }
        self.fault
            .clone()
            .ok_or_else(|| "the target is running".into())
    }

    pub(super) fn cycle_counter(&mut self) -> Handled {
        Ok(self
            .session()?
            .last_cycles()
            .map_or(Value::Null, |delta| cycles_json(&delta)))
    }

    pub(super) fn rtos_tasks(&mut self) -> Handled {
        if self.is_running() {
            return Ok(json!({"tasks": self.last_tasks, "stale": true}));
        }
        let Some(tasks) = self.session()?.tasks().map_err(fail)? else {
            return Ok(json!({"tasks": []}));
        };
        self.last_tasks = tasks
            .iter()
            .map(|task| {
                json!({
                    "id": task.tcb,
                    "name": task.name,
                    "state": task.state.name(),
                    "priority": task.priority,
                    "basePriority": task.base_priority,
                    "stackBase": hex(task.stack_base),
                    "topOfStack": hex(task.top_of_stack),
                    "stackFreeBytes": task.stack_free_bytes,
                })
            })
            .collect();
        Ok(json!({"tasks": self.last_tasks}))
    }

    /// Approval-gated diagnostic snapshots (`fault`, `tasks`, `stackDump`) run on
    /// the controller thread without implicitly halting a running core.
    pub(crate) fn diag(&mut self, method: &str, params: &Value) -> Handled {
        let halted = !self.is_running();
        match method {
            "fault" => {
                let mut fault = if halted {
                    self.fault_info()?
                } else {
                    let regs = self.session()?.fault_registers().map_err(fail)?;
                    let causes = engine::fault::decode_causes(&regs);
                    let (exception_name, summary) = if causes.is_empty() {
                        ("None".to_owned(), "No latched fault bits".to_owned())
                    } else {
                        let ex = if regs.hfsr != 0 { 3 } else { 4 };
                        (
                            engine::fault::exception_name(ex),
                            engine::fault::summarize(ex, &regs),
                        )
                    };
                    fault_json(&FaultReport {
                        exception: 0,
                        exception_name,
                        summary,
                        causes,
                        address: engine::fault::fault_address(&regs),
                        imprecise: engine::fault::is_imprecise(&regs),
                        registers: regs,
                        thread: 0,
                        pc: None,
                        function: None,
                        location: None,
                    })
                };
                fault["halted"] = json!(halted);
                fault["stackUnwound"] = json!(halted);
                Ok(json!({
                    "fault": fault,
                    "origin": if halted { "target_halted" } else { "target_live" },
                    "halted": halted,
                }))
            }
            "stackDump" => {
                if !halted {
                    return Err("the target is running; halt first to dump stack".into());
                }
                let dump = self.session()?.stack_dump_snapshot().map_err(fail)?;
                Ok(json!({"dump": dump, "origin": "target_halted", "halted": true}))
            }
            "tasks" => {
                let backtrace = params["backtrace"] == true;
                if backtrace && !halted {
                    return Err("the target is running; halt first for task backtraces".into());
                }
                let (list, traces) = if backtrace {
                    let Some(pair) = self.session()?.tasks_with_backtraces().map_err(fail)? else {
                        return Ok(
                            json!({"rtos": Value::Null, "tasks": [], "kernelTaskCount": 0, "halted": halted}),
                        );
                    };
                    pair
                } else {
                    let Some(list) = self.session()?.task_list().map_err(fail)? else {
                        return Ok(
                            json!({"rtos": Value::Null, "tasks": [], "kernelTaskCount": 0, "halted": halted}),
                        );
                    };
                    let n = list.tasks.len();
                    (list, vec![Vec::new(); n])
                };
                let tasks: Vec<Value> = list
                    .tasks
                    .into_iter()
                    .zip(traces)
                    .map(|(task, frames)| {
                        let bt: Vec<Value> = frames
                            .into_iter()
                            .map(|f| json!({"pc": hex(f.pc), "sp": hex(f.sp), "function": f.function}))
                            .collect();
                        json!({
                            "name": task.name,
                            "state": task.state.name(),
                            "priority": task.priority,
                            "basePriority": task.base_priority,
                            "tcb": hex(task.tcb),
                            "stackBase": hex(task.stack_base),
                            "topOfStack": hex(task.top_of_stack),
                            "stackFreeBytes": task.stack_free_bytes,
                            "backtrace": bt,
                        })
                    })
                    .collect();
                Ok(json!({
                    "rtos": "freertos",
                    "tasks": tasks,
                    "kernelTaskCount": list.kernel_task_count,
                    "origin": if halted { "target_halted" } else { "target_live" },
                    "halted": halted,
                    "stale": !halted,
                }))
            }
            other => Err(format!("unknown diagnostic query {other:?}").into()),
        }
    }

    pub(super) fn device(&mut self) -> Result<Arc<svd::Device>, Diagnostic> {
        self.session()?
            .peripherals()
            .map_err(fail)?
            .ok_or_else(|| "no SVD file: set \"svd\" in .haltd/project.yaml".into())
    }

    pub(super) fn write_peripheral(
        &mut self,
        peripheral: &str,
        register: &str,
        field: Option<&str>,
        text: &str,
    ) -> Handled {
        let device = self.device()?;
        let target = device
            .peripheral(peripheral)
            .and_then(|found| found.register(register))
            .ok_or_else(|| format!("no register {peripheral}.{register}"))?;
        if !target.access.can_write() {
            return Err(format!("{register} is read-only").into());
        }
        let session = self.session()?;
        let Some(field_name) = field else {
            let value = parse_word(text)?;
            session
                .write_peripheral_register(target, value)
                .map_err(fail)?;
            return Ok(json!({"value": register_text(value, target.bits)}));
        };
        let found = target
            .fields
            .iter()
            .find(|candidate| candidate.name == field_name)
            .ok_or_else(|| format!("no field {field_name}"))?;
        if !found.access.can_write() {
            return Err(format!("{field_name} is read-only").into());
        }
        // A write-only register reads as nothing useful, so start from zero.
        let current = if target.access == svd::Access::WriteOnly {
            0
        } else {
            session.read_peripheral_register(target).map_err(fail)?
        };
        let updated = found
            .insert(current, field_value(found, text)?)
            .ok_or_else(|| format!("{text} does not fit in {} bits", found.width))?;
        session
            .write_peripheral_register(target, updated)
            .map_err(fail)?;
        Ok(json!({"value": field_value_text(found, updated)}))
    }

    pub(super) fn peripheral_list(&mut self) -> Handled {
        let Some(device) = self.session()?.peripherals().map_err(fail)? else {
            return Ok(json!({"peripherals": []}));
        };
        let items: Vec<Value> = device
            .peripherals
            .iter()
            .map(|peripheral| {
                json!({
                    "name": peripheral.name,
                    "description": peripheral.description,
                    "base": hex(peripheral.base),
                })
            })
            .collect();
        Ok(json!({"device": device.name, "peripherals": items}))
    }

    /// Current values of a peripheral's registers. `force` names one register
    /// to read even though reading it has side effects.
    pub(super) fn peripheral_read(&mut self, arguments: &Value) -> Handled {
        let name = arguments["peripheral"]
            .as_str()
            .ok_or("peripheralRead needs a peripheral")?;
        let force = arguments["force"].as_str();
        let device = self.device()?;
        let peripheral = device
            .peripheral(name)
            .ok_or_else(|| format!("no peripheral {name}"))?;
        let session = self.session()?;
        let registers: Vec<Value> = peripheral
            .registers
            .iter()
            .map(|register| {
                let forced = force == Some(register.name.as_str());
                let (value, text) = read_svd_register(session, register, forced);
                let fields: Vec<Value> = register
                    .fields
                    .iter()
                    .map(|field| {
                        json!({
                            "name": field.name,
                            "description": field.description,
                            "bits": field_bits(field),
                            "value": value.map(|value| field_value_text(field, value)),
                            "writable": field.access.can_write() && register.access.can_write(),
                        })
                    })
                    .collect();
                json!({
                    "name": register.name,
                    "description": register.description,
                    "address": hex(register.address),
                    "value": text,
                    "known": value.is_some(),
                    "sideEffects": register.read_has_side_effects,
                    "writable": register.access.can_write(),
                    "fields": fields,
                })
            })
            .collect();
        Ok(json!({"registers": registers}))
    }

    pub(super) fn peripheral_write(&mut self, arguments: &Value) -> Handled {
        let peripheral = arguments["peripheral"]
            .as_str()
            .ok_or("needs a peripheral")?;
        let register = arguments["register"].as_str().ok_or("needs a register")?;
        let value = arguments["value"].as_str().ok_or("needs a value")?;
        self.write_peripheral(peripheral, register, arguments["field"].as_str(), value)
    }

    pub(super) fn reload_svd(&mut self, arguments: &Value) -> Handled {
        let path = arguments["path"]
            .as_str()
            .ok_or("reloadSvd needs a \"path\"")?;
        let device = self
            .session()?
            .reload_svd(std::path::Path::new(path))
            .map_err(fail)?;
        Ok(json!({
            "device": device.name,
            "peripherals": device.peripherals.len(),
        }))
    }
}
