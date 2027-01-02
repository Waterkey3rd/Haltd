//! Approval-gated DAP action requests (`flash`, `break_at`, `read.fault`,
//! `read.tasks`, `read.stackDump`).

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::runtime::PendingActionKind;

use super::broker_rpc::{parse_stamp, u64_param};
use super::entry_gate::parse_rpc_requester;
use super::{invalid, ok, string_param, App, RpcResult};

impl App {
    pub(super) fn preview_action_request(
        &self,
        params: &Value,
        fixed_kind: Option<&str>,
    ) -> RpcResult {
        let preview = self.runtime();
        let requester = parse_rpc_requester(params);
        let stamp = parse_stamp(params, preview.broker().stamp())?;
        let kind_str = match fixed_kind {
            Some(k) => k,
            None => string_param(params, "kind")?,
        };
        let kind = match kind_str {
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
            "read.fault" => PendingActionKind::ReadFault,
            "read.tasks" => PendingActionKind::ReadTasks {
                backtrace: params["backtrace"].as_bool().unwrap_or(false),
            },
            "read.stackDump" => PendingActionKind::ReadStackDump,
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
}
