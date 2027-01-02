//! Approval-gated exclusive DAP action requests (`flash` and `break_at`)
//! and halted-target stack-dump snapshots.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::runtime::PendingActionKind;

use super::broker_rpc::{parse_stamp, req_id, u64_param};
use super::entry_gate::{feedback_to_json, parse_rpc_requester};
use super::{invalid, ok, server_error, string_param, App, RpcResult};

impl App {
    pub(super) fn preview_action_request(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let kind = match string_param(params, "kind")? {
            "flash" => PendingActionKind::Flash {
                elf: params["elf"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from),
                halt: params["halt"].as_bool().unwrap_or(false),
            },
            "break_at" => PendingActionKind::BreakAt {
                target: string_param(params, "target")?.to_owned(),
                timeout_ms: params["timeoutMs"]
                    .as_u64()
                    .unwrap_or(5000)
                    .clamp(50, 30_000),
                locals: params["locals"].as_bool().unwrap_or(false),
                backtrace: params["backtrace"].as_bool().unwrap_or(false),
                resume: params["resume"].as_bool().unwrap_or(false),
            },
            other => return Err(invalid(&format!("unknown action kind {other:?}"))),
        };
        let reason = params["reason"].as_str().unwrap_or(kind.label()).to_owned();
        let ticket = preview
            .request_action(stamp, requester, kind, reason)
            .map_err(|e| invalid(&e))?;
        ok(json!({
            "kind": "pending_approval",
            "executed": false,
            "ticket": ticket,
            "sessionId": stamp.session_id.to_string(),
            "generation": stamp.generation.get(),
        }))
    }

    pub(super) fn preview_action_status(&self, params: &Value) -> RpcResult {
        let ticket = u64_param(params, "ticket")?;
        ok(self.runtime().action_status(ticket))
    }

    pub(super) fn preview_read_stack_dump(&self) -> RpcResult {
        if !self.control.has_controller() {
            return Err(invalid("no active DAP controller"));
        }
        if self.runtime().debug_stop().is_none() {
            return Err(invalid("the target is running; halt first to dump stack"));
        }
        let dump = self
            .control
            .diag("stackDump", json!({}))
            .map_err(|d| server_error(d.message))?;
        ok(json!({
            "outcome": {"kind": "stack_dump_read"},
            "dump": dump,
            "origin": "target_halted",
            "capturedAtNs": self.tsdb().now_ns(),
            "ageNs": 0,
            "stale": false,
            "halted": true,
        }))
    }

    pub(super) fn preview_read_fault(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let current_stamp = preview.broker().stamp();
        let stamp = parse_stamp(params, current_stamp)?;
        let fw_digest = preview.broker().target().firmware_digest;
        if params
            .get("firmwareDigest")
            .is_some_and(|v| v != fw_digest.as_ref())
        {
            return Err(invalid("stale fault binding"));
        }
        let reason = params["reason"].as_str().unwrap_or("preview fault read");
        if self.control.has_controller() && preview.debug_stop().is_some() {
            if let Ok(fault) = self.control.diag("fault", json!({})) {
                return ok(json!({
                    "outcome": {"kind": "fault_read"},
                    "fault": fault,
                    "origin": "target_halted",
                    "capturedAtNs": self.tsdb().now_ns(),
                    "ageNs": 0,
                    "stale": false,
                    "halted": true,
                }));
            }
        }
        let hw = preview.hardware();
        let (regs, halted, captured_at_ns) = match preview.broker().run_diagnostic_read(
            req_id(id),
            requester,
            "read.fault",
            reason,
            Some((stamp, fw_digest.as_ref())),
            || hw.read_fault_registers(),
        ) {
            Ok(((regs, halted), ts)) => (regs, halted, ts),
            Err(fb) => return ok(feedback_to_json(&fb)),
        };
        let causes = engine::fault::decode_causes(&regs);
        let (exception_name, summary) = if causes.is_empty() {
            ("None".to_owned(), "No latched fault bits".to_owned())
        } else {
            let inferred = if regs.hfsr != 0 {
                3
            } else {
                match causes[0].register {
                    "MMFSR" => 4,
                    "BFSR" => 5,
                    "UFSR" => 6,
                    _ => 3,
                }
            };
            (
                engine::fault::exception_name(inferred),
                engine::fault::summarize(inferred, &regs),
            )
        };
        let mut fault = crate::dap::fault_json(&engine::session::FaultReport {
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
        });
        fault["halted"] = json!(halted);
        fault["stackUnwound"] = json!(false);
        ok(json!({
            "outcome": {"kind": "fault_read"},
            "fault": fault,
            "origin": if halted { "target_halted" } else { "target_live" },
            "capturedAtNs": captured_at_ns,
            "ageNs": 0,
            "stale": false,
            "halted": halted,
        }))
    }

    pub(super) fn preview_read_tasks(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let current_stamp = preview.broker().stamp();
        let stamp = parse_stamp(params, current_stamp)?;
        if params["backtrace"] == true {
            if !self.control.has_controller() || preview.debug_stop().is_none() {
                return Err(invalid("target is running; halt first for task backtraces"));
            }
            let res = self
                .control
                .diag("tasks", json!({"backtrace": true}))
                .map_err(|d| server_error(d.message))?;
            return ok(json!({
                "outcome": {"kind": "tasks_read"},
                "rtos": res["rtos"],
                "tasks": res["tasks"],
                "kernelTaskCount": res["kernelTaskCount"],
                "origin": "target_halted",
                "capturedAtNs": self.tsdb().now_ns(),
                "ageNs": 0,
                "stale": false,
                "halted": true,
            }));
        }
        let target = self
            .sampler
            .capture_target()
            .ok_or_else(|| invalid("no live target"))?;
        let db = &target.symbols;
        if params.get("firmwareDigest").is_some_and(|v| v != db.hash()) {
            return Err(invalid("stale tasks binding"));
        }
        let Some(rtos) = engine::rtos::freertos::FreeRtos::detect(db).map_err(server_error)? else {
            return ok(json!({
                "outcome": {"kind": "tasks_read"},
                "tasks": [],
                "rtos": Value::Null,
                "kernelTaskCount": 0,
            }));
        };
        let ram = preview.broker().ram_ranges();
        let reason = params["reason"].as_str().unwrap_or("preview tasks read");
        let hw = preview.hardware();
        let (list, halted, captured_at_ns) = match preview.broker().run_diagnostic_read(
            req_id(id),
            requester,
            "read.tasks",
            reason,
            Some((stamp, db.hash())),
            || {
                let halted = hw.is_halted().unwrap_or(false);
                let mut reader = BoundedDiagRamReader::new(hw.as_ref(), &ram);
                let list = rtos
                    .tasks(&mut reader)
                    .map_err(|e| format!("FreeRTOS walk failed: {e}"))?;
                Ok((list, halted))
            },
        ) {
            Ok(((list, halted), ts)) => (list, halted, ts),
            Err(fb) => return ok(feedback_to_json(&fb)),
        };
        let tasks: Vec<Value> = list
            .tasks
            .into_iter()
            .map(|task| {
                json!({
                    "name": task.name,
                    "state": task.state.name(),
                    "priority": task.priority,
                    "basePriority": task.base_priority,
                    "tcb": format!("{:#010x}", task.tcb),
                    "stackBase": format!("{:#010x}", task.stack_base),
                    "topOfStack": format!("{:#010x}", task.top_of_stack),
                    "stackFreeBytes": task.stack_free_bytes,
                    "backtrace": [],
                })
            })
            .collect();
        ok(json!({
            "outcome": {"kind": "tasks_read"},
            "rtos": "freertos",
            "tasks": tasks,
            "kernelTaskCount": list.kernel_task_count,
            "origin": if halted { "target_halted" } else { "target_live" },
            "capturedAtNs": captured_at_ns,
            "ageNs": 0,
            "stale": !halted,
            "halted": halted,
        }))
    }
}

const MAX_TASKS_READ_HOPS: usize = 1024;
const MAX_TASKS_READ_BYTES: usize = 128 * 1024;

struct BoundedDiagRamReader<'a> {
    hw: &'a dyn crate::runtime::HardwareExecutor,
    ram: &'a [haltd_session::broker::RamRange],
    hops: usize,
    bytes: usize,
}

impl<'a> BoundedDiagRamReader<'a> {
    fn new(
        hw: &'a dyn crate::runtime::HardwareExecutor,
        ram: &'a [haltd_session::broker::RamRange],
    ) -> Self {
        Self {
            hw,
            ram,
            hops: 0,
            bytes: 0,
        }
    }
}

impl symbols::MemoryReader for BoundedDiagRamReader<'_> {
    fn read(&mut self, addr: u32, out: &mut [u8]) -> Result<(), String> {
        if out.is_empty() {
            return Ok(());
        }
        if !self.ram.iter().any(|r| r.contains_span(addr, out.len())) {
            return Err(format!("address {addr:#010x} outside approved RAM ranges"));
        }
        let next_bytes = self
            .bytes
            .checked_add(out.len())
            .filter(|&n| n <= MAX_TASKS_READ_BYTES)
            .ok_or_else(|| "diagnostic RAM read byte budget exceeded".to_owned())?;
        if self.hops >= MAX_TASKS_READ_HOPS {
            return Err("diagnostic RAM read hop budget exceeded".to_owned());
        }
        self.hops += 1;
        self.bytes = next_bytes;
        let data = self.hw.read_ram(addr, out.len())?;
        if data.len() != out.len() {
            return Err(format!("short RAM read: {} != {}", data.len(), out.len()));
        }
        out.copy_from_slice(&data);
        Ok(())
    }
}
