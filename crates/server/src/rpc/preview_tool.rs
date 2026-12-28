//! Preview JSON-RPC handlers for M4/P1-02 official controlled Tool transactions
//! and Pack support matrix queries.
//!
//! All hardware mutations pass exclusively through `ControlBroker` and the single
//! `PreviewHardwareExecutor` without ever exposing raw probe handles or raw writes.

use std::path::PathBuf;
use std::sync::Arc;

use haltd_catalog::{official_pack_support_matrix, validate_pack, ChipPackManifest};
use haltd_session::broker::{
    ApprovalDecision, ToolApprovalId, ToolFeedback, ToolOutcome, ToolStepRequest,
    ToolTransactionRequest,
};
use haltd_session::tool_spec::{lookup_official_tool, official_tool_manifests};
use serde_json::{json, Value};

use super::entry_gate::{deny_code_str, parse_rpc_requester, phase_to_json};
use super::preview_rpc::{parse_param_place, parse_stamp, req_id, u64_param};
use super::{invalid, ok, server_error, string_param, App, RpcResult};

impl App {
    pub(super) fn preview_tool_manifest(&self, params: &Value) -> RpcResult {
        let _preview = self.require_preview()?;
        if let Some(id) = params["toolId"].as_str() {
            let Some(m) = lookup_official_tool(id) else {
                return Err(invalid(&format!("unknown official tool {id:?}")));
            };
            let help = m.render_help();
            let verified = m.verify_help_text(&help).is_ok();
            return ok(json!({
                "manifest": serde_json::to_value(&m).map_err(server_error)?,
                "helpText": help,
                "helpVerified": verified,
            }));
        }
        let all = official_tool_manifests();
        ok(json!({
            "tools": serde_json::to_value(&all).map_err(server_error)?,
        }))
    }

    pub(super) fn preview_tool_request(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let tool_id = string_param(params, "toolId")?;
        let symbol = string_param(params, "symbol")?;
        let type_name = params["typeName"].as_str().unwrap_or("f32");
        let place = parse_param_place(params)?;
        let min_value = params["minValue"]
            .as_f64()
            .ok_or_else(|| invalid("minValue must be a finite number"))?;
        let max_value = params["maxValue"]
            .as_f64()
            .ok_or_else(|| invalid("maxValue must be a finite number"))?;
        let min_interval_ns = params["minIntervalNs"].as_u64().unwrap_or(0);
        let max_steps = params["maxSteps"].as_u64().unwrap_or(10) as u32;
        let ttl_ns = params["ttlNs"].as_u64().unwrap_or(10_000_000_000);
        let safe_restore_value = params["safeRestoreValue"].as_f64();
        let reason = params["reason"].as_str().unwrap_or("preview tool request");

        let fb = preview
            .broker()
            .request_tool_transaction(ToolTransactionRequest {
                request_id: req_id(id),
                requester,
                stamp,
                tool_id: Arc::from(tool_id),
                symbol: Arc::from(symbol),
                type_name: Arc::from(type_name),
                place,
                min_value,
                max_value,
                min_interval_ns,
                max_steps,
                ttl_ns,
                safe_restore_value,
                reason: Arc::from(reason),
            });
        ok(tool_feedback_to_json(&fb))
    }

    pub(super) fn preview_tool_decide(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        // Never promote HTTP/WS RPC callers to ClientRole::Dap. When DAP owns
        // control, approvals must arrive over authentic `haltd/previewToolDecide`.
        let approver = parse_rpc_requester(params);
        let approval_id = ToolApprovalId(u64_param(params, "approvalId")?);
        let approve = params["approve"]
            .as_bool()
            .ok_or_else(|| invalid("approve must be a boolean"))?;
        let decision = if approve {
            ApprovalDecision::Approve
        } else {
            let reason = params["reason"].as_str().unwrap_or("denied by controller");
            ApprovalDecision::Deny {
                reason: Arc::from(reason),
            }
        };
        let fb = preview
            .broker()
            .decide_tool_transaction(approver, approval_id, decision);
        ok(tool_feedback_to_json(&fb))
    }

    pub(super) fn preview_tool_step(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let op_seq = u64_param(params, "opSequence")?;
        let Some(op_id) = preview.broker().resolve_active_tool_op(op_seq) else {
            return ok(stale_tool_op_json(req_id(id), &requester, stamp));
        };
        let value = params["value"]
            .as_f64()
            .ok_or_else(|| invalid("value must be a finite number"))?;
        let reason = params["reason"].as_str().unwrap_or("preview tool step");
        let hw = preview.hardware();
        let fb = preview.broker().execute_tool_step(
            ToolStepRequest {
                request_id: req_id(id),
                requester,
                stamp,
                op_id,
                value,
                reason: Arc::from(reason),
            },
            |addr, sz, val| hw.write_param(addr, sz, val),
        );
        ok(tool_feedback_to_json(&fb))
    }

    pub(super) fn preview_tool_cancel(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let actor = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let op_seq = u64_param(params, "opSequence")?;
        let Some(op_id) = preview.broker().resolve_active_tool_op(op_seq) else {
            return ok(stale_tool_op_json(req_id(id), &actor, stamp));
        };
        let reason = params["reason"].as_str().unwrap_or("preview tool cancel");
        let fb = preview
            .broker()
            .cancel_tool_transaction(req_id(id), actor, op_id, reason);
        ok(tool_feedback_to_json(&fb))
    }

    pub(super) fn preview_tool_finish(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let actor = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let op_seq = u64_param(params, "opSequence")?;
        let Some(op_id) = preview.broker().resolve_active_tool_op(op_seq) else {
            return ok(stale_tool_op_json(req_id(id), &actor, stamp));
        };
        let restore = params["restoreSafeValue"].as_bool().unwrap_or(false);
        let hw = preview.hardware();
        let fb = preview.broker().finish_tool_transaction(
            req_id(id),
            actor,
            op_id,
            restore,
            |addr, sz, val| hw.write_param(addr, sz, val),
        );
        ok(tool_feedback_to_json(&fb))
    }

    pub(super) fn preview_tool_process_exit(&self, params: &Value, id: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let op_seq = u64_param(params, "opSequence")?;
        let Some(op_id) = preview.broker().resolve_active_tool_op(op_seq) else {
            return ok(stale_tool_op_json(req_id(id), &requester, stamp));
        };
        let detail = params["detail"]
            .as_str()
            .unwrap_or("tool client process exited unexpectedly");
        let fb = preview
            .broker()
            .on_tool_process_exit(req_id(id), op_id, detail);
        ok(tool_feedback_to_json(&fb))
    }

    pub(super) fn preview_pack_matrix(&self) -> RpcResult {
        let _preview = self.require_preview()?;
        let matrix = official_pack_support_matrix();
        ok(serde_json::to_value(&matrix).map_err(server_error)?)
    }

    pub(super) fn preview_pack_validate(&self, params: &Value) -> RpcResult {
        let _preview = self.require_preview()?;
        let manifest_path = PathBuf::from(string_param(params, "manifestPath")?);
        let root = params["root"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let raw = match std::fs::read_to_string(&manifest_path) {
            Ok(s) => s,
            Err(e) => {
                return ok(json!({
                    "ok": false,
                    "path": manifest_path.to_string_lossy(),
                    "error": format!("cannot read pack manifest: {e}"),
                }));
            }
        };
        let parsed: ChipPackManifest = match serde_json::from_str(&raw) {
            Ok(m) => m,
            Err(e) => {
                return ok(json!({
                    "ok": false,
                    "path": manifest_path.to_string_lossy(),
                    "error": format!("invalid pack manifest JSON: {e}"),
                }));
            }
        };
        match validate_pack(&parsed, root.as_deref()) {
            Ok(pack) => ok(json!({
                "ok": true,
                "path": manifest_path.to_string_lossy(),
                "pack": serde_json::to_value(&pack).map_err(server_error)?,
            })),
            Err(err) => ok(json!({
                "ok": false,
                "path": manifest_path.to_string_lossy(),
                "error": err.to_string(),
            })),
        }
    }
}

pub(crate) fn stale_tool_op_json(
    request_id: haltd_session::broker::RequestId,
    requester: &haltd_session::broker::Requester,
    stamp: haltd_contracts::SessionStamp,
) -> Value {
    json!({
        "requestId": request_id.0,
        "requester": {
            "id": requester.id.as_ref(),
            "role": requester.role.as_str(),
        },
        "sessionId": stamp.session_id.to_string(),
        "generation": stamp.generation.get(),
        "nextStep": "Review denial code; do not bypass controller or issue raw memory writes.",
        "outcome": {
            "kind": "denied",
            "code": "stale_operation",
            "detail": "operation sequence does not match an active tool transaction",
        },
    })
}

pub(crate) fn tool_feedback_to_json(fb: &ToolFeedback) -> Value {
    let outcome = match &fb.outcome {
        ToolOutcome::PendingApproval {
            approval_id,
            tool_id,
            expires_at_ns,
        } => json!({
            "kind": "pending_approval",
            "approvalId": approval_id.0,
            "toolId": tool_id.as_ref(),
            "expiresAtNs": expires_at_ns,
        }),
        ToolOutcome::TransactionStarted {
            op_id,
            approval_id,
            tool_id,
            expires_at_ns,
        } => json!({
            "kind": "transaction_started",
            "opSequence": op_id.sequence(),
            "approvalId": approval_id.0,
            "toolId": tool_id.as_ref(),
            "expiresAtNs": expires_at_ns,
        }),
        ToolOutcome::StepCommitted {
            op_id,
            step_index,
            value,
        } => json!({
            "kind": "step_committed",
            "opSequence": op_id.sequence(),
            "stepIndex": step_index,
            "value": value,
        }),
        ToolOutcome::Cancelled {
            op_id,
            steps_executed,
            mutations_started,
            already_started_actions_not_undone,
        } => json!({
            "kind": "cancelled",
            "opSequence": op_id.sequence(),
            "stepsExecuted": steps_executed,
            "mutationsStarted": mutations_started,
            "alreadyStartedActionsNotUndone": already_started_actions_not_undone,
        }),
        ToolOutcome::TransactionFinished {
            op_id,
            steps_executed,
            restored_safe_value,
        } => json!({
            "kind": "transaction_finished",
            "opSequence": op_id.sequence(),
            "stepsExecuted": steps_executed,
            "restoredSafeValue": restored_safe_value,
        }),
        ToolOutcome::ProcessExitClean { op_id, reason } => json!({
            "kind": "process_exit_clean",
            "opSequence": op_id.sequence(),
            "reason": reason.as_ref(),
        }),
        ToolOutcome::Busy { phase } => json!({
            "kind": "busy",
            "phase": phase_to_json(phase),
        }),
        ToolOutcome::Expired { approval_id, op_id } => json!({
            "kind": "expired",
            "approvalId": approval_id.map(|a| a.0),
            "opSequence": op_id.map(|o| o.sequence()),
        }),
        ToolOutcome::Denied { code, detail } => json!({
            "kind": "denied",
            "code": deny_code_str(*code),
            "detail": detail.as_ref(),
        }),
        ToolOutcome::RecoveryRequired { reason } => json!({
            "kind": "recovery_required",
            "reason": reason.as_ref(),
        }),
    };
    json!({
        "requestId": fb.request_id.0,
        "requester": {
            "id": fb.requester.id.as_ref(),
            "role": fb.requester.role.as_str(),
        },
        "sessionId": fb.stamp.session_id.to_string(),
        "generation": fb.stamp.generation.get(),
        "firmwareDigest": fb.firmware_digest.as_ref(),
        "atNs": fb.at_ns,
        "nextStep": fb.next_step.as_ref(),
        "outcome": outcome,
    })
}
