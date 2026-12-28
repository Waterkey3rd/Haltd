//! Authentic `ClientRole::Dap` custom request handlers for M1b preview mode.
//!
//! Because data-channel RPC callers can never self-assert `ClientRole::Dap`,
//! primary-controller parameter grants and Agent approval decisions while DAP
//! owns control arrive over these DAP custom requests.

use std::path::PathBuf;
use std::sync::Arc;

use haltd_run::{SourceDesc, SourceId, TimeQuality};
use haltd_session::broker::{
    ApprovalDecision, ApprovalId, ClientRole, ControlIntentKind, RequestId, Requester,
    ToolApprovalId,
};
use serde_json::{json, Value};

use crate::control::Control;
use crate::diagnose::Diagnostic;
use crate::preview::{ExplicitRunStart, PreviewRuntime};
use crate::rpc::entry_gate::feedback_to_json;
use crate::rpc::preview_rpc::parse_param_grant_spec;
use crate::rpc::preview_runs::{coverage_to_json, summary_to_json};
use crate::rpc::preview_tool::{stale_tool_op_json, tool_feedback_to_json};

use super::{Dap, Handled};

impl Dap {
    fn preview_runtime(&self) -> Result<&Arc<PreviewRuntime>, Diagnostic> {
        self.preview.as_ref().ok_or_else(|| {
            Diagnostic::from(probe_api::ProbeError::Unsupported(
                "preview DAP custom requests require a preview-channel daemon".to_owned(),
            ))
        })
    }

    fn dap_requester(preview: &PreviewRuntime) -> Requester {
        preview
            .dap_owner()
            .unwrap_or_else(|| Requester::new("dap-client", ClientRole::Dap))
    }

    pub(super) fn handle_preview_request(&mut self, command: &str, arguments: &Value) -> Handled {
        let preview = Arc::clone(self.preview_runtime()?);
        match command {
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
                let approver = Self::dap_requester(&preview);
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
                let approver = Self::dap_requester(&preview);
                let approval_id = ApprovalId(
                    arguments["approvalId"]
                        .as_u64()
                        .ok_or_else(|| Diagnostic::from("approvalId must be an integer"))?,
                );
                let decision = if arguments["approve"].as_bool().unwrap_or(false) {
                    ApprovalDecision::Approve
                } else {
                    let reason = arguments["reason"].as_str().unwrap_or("denied by DAP");
                    ApprovalDecision::Deny {
                        reason: Arc::from(reason),
                    }
                };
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
                if let Some(last) = preview.broker().sync_notifications().last() {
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
            "haltd/previewRunStart" => {
                let _guard = preview.try_run_transition().map_err(Diagnostic::from)?;
                let base_dir = arguments["dir"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        let ws = self.sampler.workspace();
                        preview.preview_runs_root(ws.as_deref())
                    });
                let sources = parse_dap_sources(arguments);
                let stamp = preview.broker().stamp();
                let target = preview.broker().target();
                let started = preview
                    .runs()
                    .start_explicit_run(ExplicitRunStart {
                        dir: base_dir,
                        session_id: Some(stamp.session_id),
                        firmware_digest: Some(target.firmware_digest.to_string()),
                        sources,
                        rtt_channels: Vec::new(),
                        resolved_plan: None,
                        storage_budget: haltd_run::StorageBudget::default(),
                        clock: None,
                        max_segment_samples: arguments["maxSegmentSamples"]
                            .as_u64()
                            .map(|n| n as usize),
                        max_retained_segments: arguments["maxRetainedSegments"]
                            .as_u64()
                            .map(|n| n as usize),
                    })
                    .map_err(|e| Diagnostic::from(e.to_string()))?;
                Ok(json!({
                    "runId": started.run_id,
                    "dir": started.dir.to_string_lossy(),
                    "revision": started.revision.0,
                    "keepalive": true,
                }))
            }
            "haltd/previewRunPin" => {
                let run_id = arguments["runId"].as_str();
                let start_ns = arguments["plannedStartNs"]
                    .as_i64()
                    .ok_or_else(|| Diagnostic::from("plannedStartNs must be an integer"))?;
                let end_ns = arguments["plannedEndNs"]
                    .as_i64()
                    .ok_or_else(|| Diagnostic::from("plannedEndNs must be an integer"))?;
                let cov = preview
                    .runs()
                    .pin_window(run_id, start_ns, end_ns)
                    .map_err(|e| Diagnostic::from(e.to_string()))?;
                Ok(coverage_to_json(&cov))
            }
            "haltd/previewRunStop" => {
                let _guard = preview.try_run_transition().map_err(Diagnostic::from)?;
                let live = preview.runs().active_has_live_ingest();
                let run_id = arguments["runId"].as_str();
                let (summary, dir) = preview
                    .runs()
                    .stop_explicit_run(run_id)
                    .map_err(|e| Diagnostic::from(e.to_string()))?;
                if live {
                    self.sampler
                        .timeline_apply_batch(true, None, &[])
                        .map_err(Diagnostic::from)?;
                }
                Ok(json!({
                    "dir": dir.to_string_lossy(),
                    "keepalive": false,
                    "summary": summary_to_json(&summary),
                }))
            }
            "haltd/previewToolDecide" => {
                let approver = Self::dap_requester(&preview);
                let approval_id = ToolApprovalId(
                    arguments["approvalId"]
                        .as_u64()
                        .ok_or_else(|| Diagnostic::from("approvalId must be an integer"))?,
                );
                let decision = if arguments["approve"].as_bool().unwrap_or(false) {
                    ApprovalDecision::Approve
                } else {
                    let reason = arguments["reason"].as_str().unwrap_or("denied by DAP");
                    ApprovalDecision::Deny {
                        reason: Arc::from(reason),
                    }
                };
                let fb = preview
                    .broker()
                    .decide_tool_transaction(approver, approval_id, decision);
                Ok(tool_feedback_to_json(&fb))
            }
            "haltd/previewToolCancel" => {
                let actor = Self::dap_requester(&preview);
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
                let actor = Self::dap_requester(&preview);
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

fn parse_dap_sources(arguments: &Value) -> Vec<SourceDesc> {
    let Some(items) = arguments["sources"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let id = SourceId(u32::try_from(item["id"].as_u64()?).ok()?);
            let name = item["name"].as_str()?.to_owned();
            Some(SourceDesc {
                id,
                name,
                unit: item["unit"].as_str().map(str::to_owned),
                schema_rev: item["schemaRev"].as_u64().unwrap_or(1) as u32,
                time_quality: TimeQuality::HostCaptureOnly,
            })
        })
        .collect()
}
