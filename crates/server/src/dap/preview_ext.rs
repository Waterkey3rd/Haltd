//! Authentic `ClientRole::Dap` custom request handlers for M1b preview mode.
//!
//! Because data-channel RPC callers can never self-assert `ClientRole::Dap`,
//! primary-controller parameter grants and Agent approval decisions while DAP
//! owns control arrive over these DAP custom requests.

use std::sync::Arc;

use haltd_session::broker::{
    ApprovalDecision, ApprovalId, ControlIntentKind, RequestId, ToolApprovalId,
};
use serde_json::{json, Value};

use crate::control::Control;
use crate::diagnose::Diagnostic;
use crate::preview::PreviewRuntime;
use crate::rpc::entry_gate::feedback_to_json;
use crate::rpc::preview_rpc::parse_param_grant_spec;
use crate::rpc::preview_tool::{stale_tool_op_json, tool_feedback_to_json};
use crate::rpc::Reply;

use super::{Dap, Handled};

impl Dap {
    fn preview_runtime(&self) -> Result<&Arc<PreviewRuntime>, Diagnostic> {
        self.preview.as_ref().ok_or_else(|| {
            Diagnostic::from(probe_api::ProbeError::Unsupported(
                "preview DAP custom requests require a preview-channel daemon".to_owned(),
            ))
        })
    }

    pub(super) fn controller_io(&mut self, action: impl FnOnce(&mut Self) -> Handled) -> Handled {
        let Some(preview) = self.preview.clone() else {
            return action(self);
        };
        let owner = preview.dap_owner().ok_or("no DAP control")?;
        preview
            .broker()
            .with_dap_io(&owner, || action(self))
            .map_err(|e| Diagnostic::from(e.to_string()))?
    }

    pub(super) fn handle_preview_request(&mut self, command: &str, arguments: &Value) -> Handled {
        let preview = Arc::clone(self.preview_runtime()?);
        match command {
            "haltd/previewRttWrite" => self.controller_io(|dap| {
                let channel = arguments["ch"]
                    .as_u64()
                    .and_then(|ch| u32::try_from(ch).ok())
                    .ok_or("invalid RTT channel")?;
                let data = arguments["data"].as_str().ok_or("missing RTT data")?;
                let app = dap.app.as_ref().ok_or("no daemon attached")?;
                let written = app
                    .rtt()
                    .write(channel, data.as_bytes().to_vec())
                    .map_err(Diagnostic::from)?;
                Ok(json!({"written": written}))
            }),
            "haltd/previewStatus" => {
                let stamp = preview.broker().stamp();
                let phase = preview.broker().phase();
                let owner = preview
                    .broker()
                    .owner()
                    .map(|o| json!({"id": o.id.as_ref(), "role": o.role.as_str()}));
                Ok(json!({
                    "channel": preview.profile().channel,
                    "sessionId": stamp.session_id.to_string(),
                    "generation": stamp.generation.get(),
                    "owner": owner,
                    "phase": phase.label(),
                    "phaseDetail": crate::rpc::entry_gate::phase_to_json(&phase),
                    "activeStopId": self.handles.active_stop().map(haltd_contracts::StopId::get),
                    "explicitRunActive": preview.has_explicit_run_keepalive(),
                    "activeRunId": preview.runs().active_run_id(),
                }))
            }
            "haltd/previewGrantParam" => {
                let approver = preview.dap_owner().ok_or("no DAP control")?;
                if let Some(raw) = arguments.get("ticket") {
                    let ticket = raw
                        .as_u64()
                        .ok_or_else(|| Diagnostic::from("invalid parameter ticket"))?;
                    let Some((stamp, target, spec)) = preview
                        .take_param_request(ticket, arguments)
                        .map_err(Diagnostic::from)?
                    else {
                        return Ok(json!({"outcome":{"kind":"denied","code":"operator_denied"}}));
                    };
                    let fb = preview.broker().grant_param_at(
                        RequestId(ticket),
                        approver,
                        spec,
                        "DAP Live Watch approval",
                        Some((stamp, target)),
                    );
                    return Ok(feedback_to_json(&fb));
                }
                let spec = parse_param_grant_spec(arguments)
                    .map_err(|err| Diagnostic::from_message(&err.message))?;
                let req_id = RequestId(arguments["requestId"].as_u64().unwrap_or(0));
                let reason = arguments["reason"]
                    .as_str()
                    .unwrap_or("dap approved parameter grant");
                let fb = preview.broker().grant_param(req_id, approver, spec, reason);
                Ok(feedback_to_json(&fb))
            }
            "haltd/previewDecideApproval" => {
                let approver = preview.dap_owner().ok_or("no DAP control")?;
                let approval_id = ApprovalId(
                    arguments["approvalId"]
                        .as_u64()
                        .ok_or_else(|| Diagnostic::from("approvalId must be an integer"))?,
                );
                let decision = approval_decision(arguments);
                let fb =
                    preview
                        .broker()
                        .decide_approval(approver, approval_id, decision, |intent| {
                            // Execute directly on this DAP controller thread when a live session
                            // is attached instead of bouncing back through `ControlBus`, which
                            // would wait on our own incoming queue (self-deadlock).
                            if self.session.is_some() {
                                let cmd = match intent {
                                    ControlIntentKind::Halt => Control::Halt,
                                    ControlIntentKind::Go => Control::Go,
                                    ControlIntentKind::Reset { halt } => Control::Reset { halt },
                                };
                                self.control(cmd).map(|_| ()).map_err(|diag| diag.message)
                            } else {
                                preview.hardware().execute_control(intent)
                            }
                        });
                if let Some(last) = preview
                    .broker()
                    .sync_notifications()
                    .last()
                    .filter(|n| n.approval_id == Some(approval_id))
                {
                    self.client.event(
                        "haltd/previewControlSynced",
                        json!({
                            "requestId": last.request_id.0,
                            "approvalId": last.approval_id.map(|id| id.0),
                            "requester": {
                                "id": last.requester.id.as_ref(),
                                "role": last.requester.role.as_str(),
                            },
                            "atNs": last.at_ns,
                        }),
                    );
                }
                Ok(feedback_to_json(&fb))
            }
            "haltd/previewRunStart" | "haltd/previewRunPin" | "haltd/previewRunStop" => {
                // Use the same plan validation, live ingest and keepalive cleanup as HTTP.
                let app = self.app.as_ref().ok_or("no daemon attached")?;
                let reply = match command {
                    "haltd/previewRunStart" => app.preview_run_start(arguments),
                    "haltd/previewRunPin" => app.preview_run_pin(arguments),
                    _ => app.preview_run_stop(arguments, true),
                }
                .map_err(|err| Diagnostic::from(err.message))?;
                match reply {
                    Reply::Json(value) => Ok(value),
                    Reply::Binary(_) => Err("expected a Run response".into()),
                }
            }
            "haltd/previewToolDecide" => {
                let approver = preview.dap_owner().ok_or("no DAP control")?;
                let approval_id = ToolApprovalId(
                    arguments["approvalId"]
                        .as_u64()
                        .ok_or_else(|| Diagnostic::from("approvalId must be an integer"))?,
                );
                let decision = approval_decision(arguments);
                let fb = preview
                    .broker()
                    .decide_tool_transaction(approver, approval_id, decision);
                Ok(tool_feedback_to_json(&fb))
            }
            "haltd/previewToolCancel" => {
                let actor = preview.dap_owner().ok_or("no DAP control")?;
                let op_seq = arguments["opSequence"]
                    .as_u64()
                    .ok_or_else(|| Diagnostic::from("opSequence must be an integer"))?;
                let req_id = RequestId(arguments["requestId"].as_u64().unwrap_or(0));
                let Some(op_id) = preview.broker().resolve_active_tool_op(op_seq) else {
                    return Ok(stale_tool_op_json(req_id, &actor, preview.broker().stamp()));
                };
                let reason = arguments["reason"]
                    .as_str()
                    .unwrap_or("cancelled by DAP controller");
                let fb = preview
                    .broker()
                    .cancel_tool_transaction(req_id, actor, op_id, reason);
                Ok(tool_feedback_to_json(&fb))
            }
            "haltd/previewToolFinish" => {
                let actor = preview.dap_owner().ok_or("no DAP control")?;
                let op_seq = arguments["opSequence"]
                    .as_u64()
                    .ok_or_else(|| Diagnostic::from("opSequence must be an integer"))?;
                let req_id = RequestId(arguments["requestId"].as_u64().unwrap_or(0));
                let Some(op_id) = preview.broker().resolve_active_tool_op(op_seq) else {
                    return Ok(stale_tool_op_json(req_id, &actor, preview.broker().stamp()));
                };
                let restore = arguments["restoreSafeValue"].as_bool().unwrap_or(false);
                let hw = preview.hardware();
                let fb = preview.broker().finish_tool_transaction(
                    req_id,
                    actor,
                    op_id,
                    restore,
                    |addr, sz, val| hw.write_param(addr, sz, val),
                );
                Ok(tool_feedback_to_json(&fb))
            }
            other => Err(format!("unsupported preview DAP request {other:?}").into()),
        }
    }
}

fn approval_decision(arguments: &Value) -> ApprovalDecision {
    if arguments["approve"] == true {
        ApprovalDecision::Approve
    } else {
        ApprovalDecision::Deny {
            reason: Arc::from(arguments["reason"].as_str().unwrap_or("denied by DAP")),
        }
    }
}
