//! Brokered M1b preview JSON-RPC handlers for status, control arbitration,
//! bounded parameter tuning, and published/plain-RAM reads.

use std::sync::Arc;

use haltd_contracts::{Generation, SessionId, SessionStamp};
use haltd_session::broker::{
    ApprovalDecision, ApprovalId, ClientRole, ControlIntentKind, ControlIntentRequest,
    FeedbackOutcome, GrantId, ParamGrantSpec, ParamPlaceSpec, ParamWriteRequest, RamReadRequest,
    RequestId, Requester,
};
use serde_json::{json, Value};

use crate::runtime::ENABLED_BACKENDS;

use super::entry_gate::{feedback_to_json, parse_rpc_requester};
use super::{invalid, ok, string_param, u32_param, App, RpcError, RpcResult};

impl App {
    pub(super) fn preview_status(&self) -> RpcResult {
        let preview = self.runtime();
        let broker = preview.broker();
        let stamp = broker.stamp();
        let phase = broker.phase();
        let target = broker.target();
        let owner = broker.owner().map(|o| {
            json!({
                "id": o.id.as_ref(),
                "role": o.role.as_str(),
            })
        });
        let pending: Vec<Value> = broker
            .pending_approvals()
            .into_iter()
            .map(|a| {
                json!({
                    "approvalId": a.approval_id.0,
                    "requestId": a.request_id.0,
                    "requester": {"id": a.requester.id.as_ref(), "role": a.requester.role.as_str()},
                    "intent": intent_label(a.intent),
                    "expiresAtNs": a.expires_at_ns,
                })
            })
            .collect();
        let grants: Vec<Value> = broker
            .active_grants()
            .into_iter()
            .map(|g| {
                json!({
                    "grantId": g.grant_id.0,
                    "symbol": g.symbol.as_ref(),
                    "grantee": {"id": g.grantee.id.as_ref(), "role": g.grantee.role.as_str()},
                    "addr": format!("{:#010x}", g.fixed_ram_addr),
                    "sizeBytes": g.size_bytes,
                    "minValue": g.min_value,
                    "maxValue": g.max_value,
                    "version": g.version,
                    "expiresAtNs": g.expires_at_ns,
                })
            })
            .collect();
        let sync_notes: Vec<Value> = broker
            .sync_notifications()
            .into_iter()
            .map(|n| {
                json!({
                    "requestId": n.request_id.0,
                    "approvalId": n.approval_id.map(|id| id.0),
                    "intent": intent_label(n.intent),
                    "requester": {"id": n.requester.id.as_ref(), "role": n.requester.role.as_str()},
                    "approvedBy": {"id": n.approved_by.id.as_ref(), "role": n.approved_by.role.as_str()},
                    "atNs": n.at_ns,
                })
            })
            .collect();
        let pending_tools: Vec<Value> = broker
            .pending_tool_approvals()
            .into_iter()
            .map(|p| {
                json!({
                    "approvalId": p.approval_id.0,
                    "toolId": p.tool_id.as_ref(),
                    "symbol": p.symbol.as_ref(),
                    "typeName": p.type_name.as_ref(),
                    "addr": format!("{:#010x}", p.fixed_ram_addr),
                    "sizeBytes": p.size_bytes,
                    "minValue": p.min_value,
                    "maxValue": p.max_value,
                    "maxSteps": p.max_steps,
                    "safeRestoreValue": p.safe_restore_value,
                    "requester": {"id": p.requester.id.as_ref(), "role": p.requester.role.as_str()},
                    "reason": p.reason.as_ref(),
                    "expiresAtNs": p.expires_at_ns,
                })
            })
            .collect();
        let active_tool = broker.active_tool_summary().map(|t| {
            json!({
                "opSequence": t.op_id.sequence(),
                "approvalId": t.approval_id.0,
                "toolId": t.tool_id.as_ref(),
                "symbol": t.symbol.as_ref(),
                "addr": format!("{:#010x}", t.fixed_ram_addr),
                "stepsExecuted": t.steps_executed,
                "maxSteps": t.max_steps,
                "mutationsStarted": t.mutations_started,
                "cancelled": t.cancelled,
                "expiresAtNs": t.expires_at_ns,
            })
        });
        let profile = preview.profile();
        ok(json!({
            "channel": profile.channel,
            "extensionId": profile.extension_id,
            "httpPort": profile.http_port,
            "dapPort": profile.dap_port,
            "projectWriteDir": profile.project_write_dir,
            "supportedBackends": ENABLED_BACKENDS,
            "sessionId": stamp.session_id.to_string(),
            "generation": stamp.generation.get(),
            "owner": owner,
            "phase": phase.label(),
            "phaseDetail": crate::rpc::entry_gate::phase_to_json(&phase),
            "target": {
                "device": target.device.as_ref(),
                "firmwareDigest": target.firmware_digest.as_ref(),
            },
            "activeGrants": grants,
            "pendingParams":preview.pending_params(),
            "pendingApprovals": pending,
            "pendingToolApprovals": pending_tools,
            "activeTool": active_tool,
            "syncNotifications": sync_notes,
            "explicitRun": {
                "active": preview.has_explicit_run_keepalive(),
                "runId": preview.runs().active_run_id(),
                "flushing": preview.runs().is_flushing(),
            },
            "openViews": preview.runs().open_view_count(),
        }))
    }

    pub(super) fn preview_control_claim(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let reason = params["reason"].as_str().unwrap_or("preview rpc claim");
        let fb = preview
            .broker()
            .claim_control(req_id(id), requester, reason);
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_control_handoff(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let from = parse_rpc_requester(params);
        let to_id = string_param(params, "targetId")?;
        let to_role = parse_target_role(string_param(params, "targetRole")?)?;
        let reason = params["reason"].as_str().unwrap_or("preview rpc handoff");
        let fb = preview.broker().handoff_control(
            req_id(id),
            from,
            Requester::new(to_id, to_role),
            reason,
        );
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_control_release(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let from = parse_rpc_requester(params);
        let reason = params["reason"].as_str().unwrap_or("preview rpc release");
        let fb = preview.broker().release_control(req_id(id), from, reason);
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_control_request(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let intent = parse_intent(params)?;
        let ttl_ns = params["ttlNs"].as_u64().unwrap_or(30_000_000_000);
        let reason = params["reason"]
            .as_str()
            .unwrap_or("preview control intent request");
        let fb = preview
            .broker()
            .request_control_intent(ControlIntentRequest {
                request_id: req_id(id),
                requester,
                stamp,
                intent,
                ttl_ns,
                reason: Arc::from(reason),
            });
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_control_decide(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let approver = parse_rpc_requester(params);
        let approval_id = ApprovalId(u64_param(params, "approvalId")?);
        let decision = if params["approve"].as_bool().unwrap_or(false) {
            ApprovalDecision::Approve
        } else {
            let reason = params["reason"].as_str().unwrap_or("operator denied");
            ApprovalDecision::Deny {
                reason: Arc::from(reason),
            }
        };
        let hw = preview.hardware();
        let fb = preview
            .broker()
            .decide_approval(approver, approval_id, decision, |intent| {
                hw.execute_control(intent)
            });
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_param_request(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let target = self
            .sampler
            .capture_target()
            .ok_or_else(|| invalid("no target bound"))?;
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        if params["firmwareDigest"] != target.symbols.hash()
            || !params["generation"].is_u64()
            || !params["sessionId"].is_string()
        {
            return Err(invalid("missing or stale firmware binding"));
        }
        let visualizers = target
            .visualizers
            .as_ref()
            .map(|v| v as &dyn symbols::VirtualMembers);
        let ticket = preview
            .request_param(
                &target.symbols,
                visualizers,
                stamp,
                parse_rpc_requester(params),
                string_param(params, "symbol")?,
                params["value"]
                    .as_f64()
                    .ok_or_else(|| invalid("invalid value"))?,
            )
            .map_err(|e| invalid(&e))?;
        ok(json!({"ticket":ticket,"kind":"pending_approval","executed":false}))
    }

    pub(super) fn preview_param_grant(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let approver = parse_rpc_requester(params);
        let spec = parse_param_grant_spec(params)?;
        let reason = params["reason"].as_str().unwrap_or("preview param grant");
        let fb = preview
            .broker()
            .grant_param(req_id(id), approver, spec, reason);
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_param_write(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let grant_id = GrantId(u64_param(params, "grantId")?);
        let value = params["value"]
            .as_f64()
            .ok_or_else(|| invalid("value must be a finite number"))?;
        let expected_version = u64_param(params, "expectedVersion")?;
        let reason = params["reason"].as_str().unwrap_or("preview param write");
        let hw = preview.hardware();
        let fb = preview.broker().write_param(
            ParamWriteRequest {
                request_id: req_id(id),
                requester,
                stamp,
                grant_id,
                value,
                expected_version,
                reason: Arc::from(reason),
            },
            |addr, size_bytes, ty, val| hw.write_param(addr, size_bytes, ty, val),
        );
        ok(feedback_to_json(&fb))
    }

    pub(super) fn preview_read_published(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let symbol = string_param(params, "symbol")?;
        let fb = preview
            .broker()
            .read_published(req_id(id), requester, symbol);
        ok(feedback_to_json(&fb))
    }

    /// Evaluate conditions through the same bounded, stamped RAM reader as
    /// live `symbols.inspect`. Busy or stale snapshots cannot satisfy a capture trigger.
    pub(super) fn preview_read_truthy(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let current_stamp = preview.broker().stamp();
        let stamp = parse_stamp(params, current_stamp)?;
        if stamp != current_stamp {
            return Err(invalid("stale condition session or generation"));
        }
        let target = self
            .sampler
            .capture_target()
            .ok_or_else(|| invalid("no live target"))?;
        let db = &target.symbols;
        if params["firmwareDigest"] != db.hash() {
            return Err(invalid("stale condition binding"));
        }
        let expr = symbols::parse(string_param(params, "expr")?).map_err(super::server_error)?;
        let visualizers = target
            .visualizers
            .as_ref()
            .map(|v| v as &dyn symbols::VirtualMembers);
        let mut reads =
            preview.broker_reads(db, stamp, req_id(id), parse_rpc_requester(params), false);
        let value = db.evaluate_number_virtual(&expr, &mut reads, &[], visualizers);
        if let Some(fb) = reads.failure {
            return Err(super::server_error(format!(
                "condition read rejected: {}",
                feedback_to_json(&fb)["outcome"]
            )));
        }
        if reads.finish().map_err(super::server_error)?.stale {
            return Err(super::server_error("stale condition input"));
        }
        let value = value.map_err(super::server_error)?;
        ok(json!({"truthy":value.is_true(),"value":value.to_string()}))
    }

    pub(super) fn preview_read_ram(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        // Resolve static scalars without a probe read. Pointer chasing and
        // aggregates never fall through to the legacy expression evaluator.
        let mut display = None;
        let (addr, len) = if let Some(symbol) = params["symbol"]
            .as_str()
            .filter(|_| params.get("addr").is_none())
        {
            let target = self
                .sampler
                .capture_target()
                .ok_or_else(|| invalid("no live target"))?;
            let db = &target.symbols;
            if params["firmwareDigest"] != db.hash() {
                return Err(invalid("missing or stale firmware binding"));
            }
            let expr = symbols::parse(symbol).map_err(super::server_error)?;
            let visualizers = target
                .visualizers
                .as_ref()
                .map(|v| v as &dyn symbols::VirtualMembers);
            let (_, place) = db
                .static_place_virtual(&expr, visualizers)
                .map_err(super::server_error)?;
            let scalar = symbols::Scalar::of(db, &place)
                .ok_or_else(|| invalid("expected a static RAM scalar"))?;
            display = Some((scalar, db.type_name(place.ty)));
            (place.addr, scalar.size as usize)
        } else {
            (
                parse_addr_u32(&params["addr"])?,
                u32_param(params, "len")? as usize,
            )
        };
        let prefer_cache = params["preferCache"].as_bool().unwrap_or(false);
        let reason = params["reason"].as_str().unwrap_or("preview ram read");
        let hw = preview.hardware();
        let expected = if params.get("firmwareDigest").is_some() {
            Some((
                parse_stamp(params, preview.broker().stamp())?,
                string_param(params, "firmwareDigest")?,
            ))
        } else {
            None
        };
        let fb = preview.broker().read_ram_at(
            RamReadRequest {
                request_id: req_id(id),
                requester,
                addr,
                len,
                prefer_cache,
                reason: Arc::from(reason),
            },
            expected,
            |a, l| hw.read_ram(a, l),
        );
        let mut reply = feedback_to_json(&fb);
        if let Some((scalar, ty)) = display {
            let bytes = match &fb.outcome {
                FeedbackOutcome::RamRead { bytes, .. } => Some(bytes),
                FeedbackOutcome::Busy {
                    stale_read: Some(snapshot),
                    ..
                } => Some(&snapshot.bytes),
                _ => None,
            };
            if let Some(bytes) = bytes {
                reply["value"] = json!(scalar.number(bytes).to_string());
                reply["type"] = json!(ty);
            }
        }
        ok(reply)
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
        let target = self
            .sampler
            .capture_target()
            .ok_or_else(|| invalid("no live target"))?;
        let db = &target.symbols;
        if params.get("firmwareDigest").is_some_and(|v| v != db.hash()) {
            return Err(invalid("stale tasks binding"));
        }
        let Some(rtos) =
            engine::rtos::freertos::FreeRtos::detect(db).map_err(super::server_error)?
        else {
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

pub(crate) fn parse_param_grant_spec(params: &Value) -> Result<ParamGrantSpec, RpcError> {
    let grantee_id = string_param(params, "granteeId")?;
    let grantee_role = parse_target_role(params["granteeRole"].as_str().unwrap_or("webui"))?;
    let symbol = string_param(params, "symbol")?;
    let type_name = params["typeName"].as_str().unwrap_or("f32");
    let min_value = params["minValue"]
        .as_f64()
        .ok_or_else(|| invalid("minValue must be a finite number"))?;
    let max_value = params["maxValue"]
        .as_f64()
        .ok_or_else(|| invalid("maxValue must be a finite number"))?;
    let min_interval_ns = params["minIntervalNs"].as_u64().unwrap_or(0);
    let ttl_ns = params["ttlNs"].as_u64().unwrap_or(60_000_000_000);
    let initial_value = params["initialValue"].as_f64();
    let place = parse_param_place(params)?;
    Ok(ParamGrantSpec {
        grantee: Requester::new(grantee_id, grantee_role),
        symbol: Arc::from(symbol),
        type_name: Arc::from(type_name),
        place,
        min_value,
        max_value,
        min_interval_ns,
        ttl_ns,
        initial_value,
    })
}

pub(super) fn parse_param_place(params: &Value) -> Result<ParamPlaceSpec, RpcError> {
    match params["placeKind"].as_str().unwrap_or("fixed_plain_ram") {
        "fixed_plain_ram" => Ok(ParamPlaceSpec::FixedPlainRam {
            addr: parse_addr_u32(&params["addr"])?,
            size_bytes: u8::try_from(u32_param(params, "sizeBytes")?)
                .map_err(|_| invalid("sizeBytes out of u8 range"))?,
        }),
        "raw_hex" => Ok(ParamPlaceSpec::RawHexAddress {
            addr: parse_addr_u32(&params["addr"])?,
            size_bytes: params["sizeBytes"].as_u64().unwrap_or(4) as u8,
        }),
        "bitfield" => Ok(ParamPlaceSpec::Bitfield {
            addr: parse_addr_u32(&params["addr"])?,
            bit_offset: params["bitOffset"].as_u64().unwrap_or(0) as u8,
            bit_size: params["bitSize"].as_u64().unwrap_or(1) as u8,
        }),
        "dynamic_pointer" => Ok(ParamPlaceSpec::DynamicPointer {
            expr_addr: parse_addr_u32(&params["addr"]).unwrap_or(0),
        }),
        "mmio" => Ok(ParamPlaceSpec::Mmio {
            addr: parse_addr_u32(&params["addr"])?,
            size_bytes: params["sizeBytes"].as_u64().unwrap_or(4) as u8,
        }),
        other => Err(invalid(&format!("unknown placeKind {other:?}"))),
    }
}

pub(super) fn u64_param(params: &Value, name: &str) -> Result<u64, RpcError> {
    params[name]
        .as_u64()
        .ok_or_else(|| invalid(&format!("{name} must be a non-negative integer")))
}

pub(super) fn req_id(id: &Value) -> RequestId {
    RequestId(id.as_u64().unwrap_or(0))
}

fn parse_addr_u32(val: &Value) -> Result<u32, RpcError> {
    if let Some(n) = val.as_u64() {
        return u32::try_from(n).map_err(|_| invalid("addr out of u32 range"));
    }
    if let Some(raw) = val.as_str() {
        if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            return u32::from_str_radix(hex, 16)
                .map_err(|_| invalid(&format!("invalid hex addr {raw:?}")));
        }
        return raw
            .parse::<u32>()
            .map_err(|_| invalid(&format!("invalid addr {raw:?}")));
    }
    Err(invalid("addr must be a u32 number or 0x hex string"))
}

fn parse_target_role(raw: &str) -> Result<ClientRole, RpcError> {
    match raw {
        "dap" => Ok(ClientRole::Dap),
        "cli" => Ok(ClientRole::Cli),
        "webui" => Ok(ClientRole::WebUi),
        "agent" => Ok(ClientRole::Agent),
        other => Err(invalid(&format!("unknown client role {other:?}"))),
    }
}

pub(super) fn parse_stamp(
    params: &Value,
    fallback: SessionStamp,
) -> Result<SessionStamp, RpcError> {
    let session_id = match params["sessionId"].as_str() {
        Some(raw) => raw
            .parse::<SessionId>()
            .map_err(|e| invalid(&format!("invalid sessionId: {e}")))?,
        None => fallback.session_id,
    };
    let generation = match params["generation"].as_u64() {
        Some(raw) => Generation::new(raw).ok_or_else(|| invalid("generation must be >= 1"))?,
        None => fallback.generation,
    };
    Ok(SessionStamp {
        session_id,
        generation,
    })
}

pub(crate) fn parse_intent(params: &Value) -> Result<ControlIntentKind, RpcError> {
    match string_param(params, "intent")? {
        "halt" => Ok(ControlIntentKind::Halt),
        "go" => Ok(ControlIntentKind::Go),
        "reset" => Ok(ControlIntentKind::Reset {
            halt: params["halt"].as_bool().unwrap_or(false),
        }),
        other => Err(invalid(&format!("unknown control intent {other:?}"))),
    }
}

fn intent_label(intent: ControlIntentKind) -> &'static str {
    match intent {
        ControlIntentKind::Halt => "halt",
        ControlIntentKind::Go => "go",
        ControlIntentKind::Reset { halt: true } => "reset_halt",
        ControlIntentKind::Reset { halt: false } => "reset_run",
    }
}
