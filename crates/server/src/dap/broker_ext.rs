//! Authentic `ClientRole::Dap` custom request handlers for session status,
//! Run lifecycle, and active Tool termination.

use haltd_session::broker::RequestId;
use serde_json::{json, Value};

use crate::diagnose::Diagnostic;
use crate::rpc::tool_rpc::{stale_tool_op_json, tool_feedback_to_json};
use crate::rpc::Reply;

use super::{Dap, Handled};

impl Dap {
    pub(super) fn controller_io<T>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<T, Diagnostic>,
    ) -> Result<T, Diagnostic> {
        let preview = self.preview.clone();
        let owner = preview.dap_owner().ok_or("no DAP control")?;
        preview
            .broker()
            .with_dap_io(&owner, || action(self))
            .map_err(|e| Diagnostic::from(e.to_string()))?
    }

    pub(super) fn handle_broker_request(&mut self, command: &str, arguments: &Value) -> Handled {
        let preview = self.preview.clone();
        match command {
            "haltd/brokerStatus" => {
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
            "haltd/runStart" | "haltd/runPin" | "haltd/runStop" => {
                // Use the same plan validation, live ingest and keepalive cleanup as HTTP.
                let app = &self.app;
                let reply = match command {
                    "haltd/runStart" => app.preview_run_start(arguments),
                    "haltd/runPin" => app.preview_run_pin(arguments),
                    _ => app.preview_run_stop(arguments, true),
                }
                .map_err(|err| Diagnostic::from(err.message))?;
                match reply {
                    Reply::Json(value) => Ok(value),
                    Reply::Binary(_) => Err("expected a Run response".into()),
                }
            }
            "haltd/toolCancel" => {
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
            "haltd/toolFinish" => {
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
                    |addr, sz, ty, val| hw.write_param(addr, sz, ty, val),
                );
                Ok(tool_feedback_to_json(&fb))
            }
            other => Err(format!("unsupported preview DAP request {other:?}").into()),
        }
    }
}
