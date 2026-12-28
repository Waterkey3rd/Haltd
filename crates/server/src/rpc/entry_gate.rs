//! Preview entry-point audit table, bypass blocker, and `CONTROL-FEEDBACK@1` projection.
//!
//! Every JSON-RPC method handled by [`super::App::dispatch`] is classified in
//! [`ALL_RPC_METHODS`]. When preview arbitration is enabled on `App`, any
//! unbrokered direct target read, write, or run-control entry is rejected
//! before reaching `Sampler`, `Rtt`, or `ControlBus` (zero hardware calls, no
//! silent fallback to legacy bypass paths).

use haltd_session::broker::{
    BrokerPhase, ClientRole, ControlFeedback, ControlIntentKind, DenyCode, FeedbackOutcome,
    ReadOrigin, RequestId, Requester, StaleReadSnapshot, UnprotectedEntry,
};
use probe_api::ProbeError;
use serde_json::{json, Value};

use crate::diagnose::Diagnostic;

use super::{App, RpcError};

/// Audited access classification for every JSON-RPC method on the data channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RpcAccessClass {
    /// Local / offline metadata, published views, or read-only recording queries.
    ReadOnlyLocal,
    /// Local workspace or cache mutations (no target probe I/O).
    WorkspaceConfigWrite,
    /// Local watch/series display or TSDB recording state (no target probe I/O).
    LocalViewOrRecordControl,
    /// Transaction-protected M1b preview RPC arbitrated by `ControlBroker` / `PreviewRunService`.
    BrokeredPreview,
    /// Unbrokered direct probe memory read (bypasses RAM budget and busy policy).
    DirectTargetRead(UnprotectedEntry),
    /// Unbrokered target write outside `ControlBus` (`watch.write`, `eval.write`, `rtt.write`).
    DirectTargetWrite(UnprotectedEntry),
    /// Unbrokered run-control, HSS reconfiguration, or flash operation.
    DirectRunControl(UnprotectedEntry),
}

/// Complete inventory of all JSON-RPC methods dispatched by [`App::dispatch`].
pub(crate) const ALL_RPC_METHODS: &[(&str, RpcAccessClass)] = &[
    ("session.status", RpcAccessClass::ReadOnlyLocal),
    ("session.stats", RpcAccessClass::ReadOnlyLocal),
    ("project.discover", RpcAccessClass::ReadOnlyLocal),
    ("project.patch", RpcAccessClass::WorkspaceConfigWrite),
    ("svd.resolve", RpcAccessClass::ReadOnlyLocal),
    ("svd.fetch", RpcAccessClass::WorkspaceConfigWrite),
    ("paths.info", RpcAccessClass::ReadOnlyLocal),
    ("probe.list", RpcAccessClass::ReadOnlyLocal),
    ("probe.select", RpcAccessClass::WorkspaceConfigWrite),
    ("devices.list", RpcAccessClass::ReadOnlyLocal),
    ("target.describe", RpcAccessClass::ReadOnlyLocal),
    ("symbols.complete", RpcAccessClass::ReadOnlyLocal),
    ("symbols.inspect", RpcAccessClass::ReadOnlyLocal),
    ("symbols.resolve", RpcAccessClass::ReadOnlyLocal),
    ("symbols.list", RpcAccessClass::ReadOnlyLocal),
    ("symbols.sizes", RpcAccessClass::ReadOnlyLocal),
    ("symbols.memoryMap", RpcAccessClass::ReadOnlyLocal),
    (
        "watch.add",
        RpcAccessClass::DirectTargetRead(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    (
        "watch.modify",
        RpcAccessClass::DirectTargetRead(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    ("watch.remove", RpcAccessClass::LocalViewOrRecordControl),
    ("watch.list", RpcAccessClass::ReadOnlyLocal),
    (
        "watch.write",
        RpcAccessClass::DirectTargetWrite(UnprotectedEntry::UnbrokeredWatchWrite),
    ),
    (
        "watch.expand",
        RpcAccessClass::DirectTargetRead(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    ("watch.collapse", RpcAccessClass::LocalViewOrRecordControl),
    ("watch.setRate", RpcAccessClass::LocalViewOrRecordControl),
    (
        "timeline.add",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    (
        "timeline.remove",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    (
        "timeline.clear",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    (
        "timeline.applyBatch",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    ("timeline.presets.list", RpcAccessClass::ReadOnlyLocal),
    (
        "timeline.presets.save",
        RpcAccessClass::WorkspaceConfigWrite,
    ),
    (
        "timeline.presets.delete",
        RpcAccessClass::WorkspaceConfigWrite,
    ),
    (
        "timeline.presets.rename",
        RpcAccessClass::WorkspaceConfigWrite,
    ),
    (
        "timeline.presets.setActive",
        RpcAccessClass::WorkspaceConfigWrite,
    ),
    (
        "timeline.presets.appendSignals",
        RpcAccessClass::WorkspaceConfigWrite,
    ),
    (
        "timeline.presets.removeSignal",
        RpcAccessClass::WorkspaceConfigWrite,
    ),
    ("timeline.list", RpcAccessClass::ReadOnlyLocal),
    ("timeline.update", RpcAccessClass::LocalViewOrRecordControl),
    ("timeline.rate", RpcAccessClass::ReadOnlyLocal),
    (
        "timeline.setRate",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredSamplingPlan),
    ),
    ("timeline.query", RpcAccessClass::ReadOnlyLocal),
    ("timeline.stats", RpcAccessClass::ReadOnlyLocal),
    ("timeline.search", RpcAccessClass::ReadOnlyLocal),
    ("analysis.spectrum", RpcAccessClass::ReadOnlyLocal),
    ("timeline.subscribe", RpcAccessClass::ReadOnlyLocal),
    ("timeline.unsubscribe", RpcAccessClass::ReadOnlyLocal),
    ("events.query", RpcAccessClass::ReadOnlyLocal),
    ("rtt.status", RpcAccessClass::ReadOnlyLocal),
    ("rtt.channels", RpcAccessClass::ReadOnlyLocal),
    ("rtt.signals", RpcAccessClass::ReadOnlyLocal),
    ("rtt.subscribe", RpcAccessClass::ReadOnlyLocal),
    ("rtt.unsubscribe", RpcAccessClass::ReadOnlyLocal),
    ("rtt.read", RpcAccessClass::ReadOnlyLocal),
    (
        "rtt.write",
        RpcAccessClass::DirectTargetWrite(UnprotectedEntry::RttDownlinkWrite),
    ),
    ("record.status", RpcAccessClass::ReadOnlyLocal),
    ("record.list", RpcAccessClass::ReadOnlyLocal),
    ("record.open", RpcAccessClass::ReadOnlyLocal),
    ("record.close", RpcAccessClass::ReadOnlyLocal),
    ("record.saveRolling", RpcAccessClass::ReadOnlyLocal),
    ("record.delete", RpcAccessClass::WorkspaceConfigWrite),
    ("record.start", RpcAccessClass::LocalViewOrRecordControl),
    ("record.stop", RpcAccessClass::LocalViewOrRecordControl),
    ("record.export", RpcAccessClass::ReadOnlyLocal),
    ("record.saveHlrec", RpcAccessClass::ReadOnlyLocal),
    (
        "eval.read",
        RpcAccessClass::DirectTargetRead(UnprotectedEntry::UnbrokeredEvalRead),
    ),
    (
        "eval.readBatch",
        RpcAccessClass::DirectTargetRead(UnprotectedEntry::UnbrokeredEvalRead),
    ),
    (
        "eval.truthy",
        RpcAccessClass::DirectTargetRead(UnprotectedEntry::UnbrokeredEvalRead),
    ),
    (
        "eval.write",
        RpcAccessClass::DirectTargetWrite(UnprotectedEntry::UnbrokeredEvalWrite),
    ),
    ("visualizers.reload", RpcAccessClass::WorkspaceConfigWrite),
    (
        "session.fault",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredControl),
    ),
    (
        "target.halt",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredControl),
    ),
    (
        "target.go",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredControl),
    ),
    (
        "target.reset",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredControl),
    ),
    (
        "target.tasks",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredControl),
    ),
    (
        "target.breakAt",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredControl),
    ),
    (
        "flash.reload",
        RpcAccessClass::DirectRunControl(UnprotectedEntry::UnbrokeredReload),
    ),
    ("preview.status", RpcAccessClass::BrokeredPreview),
    ("preview.control.claim", RpcAccessClass::BrokeredPreview),
    ("preview.control.handoff", RpcAccessClass::BrokeredPreview),
    ("preview.control.release", RpcAccessClass::BrokeredPreview),
    ("preview.control.request", RpcAccessClass::BrokeredPreview),
    ("preview.control.decide", RpcAccessClass::BrokeredPreview),
    ("preview.param.request", RpcAccessClass::BrokeredPreview),
    ("preview.param.grant", RpcAccessClass::BrokeredPreview),
    ("preview.param.write", RpcAccessClass::BrokeredPreview),
    ("preview.read.published", RpcAccessClass::BrokeredPreview),
    ("preview.read.ram", RpcAccessClass::BrokeredPreview),
    ("preview.run.start", RpcAccessClass::BrokeredPreview),
    ("preview.run.append", RpcAccessClass::BrokeredPreview),
    ("preview.run.pin", RpcAccessClass::BrokeredPreview),
    ("preview.run.stop", RpcAccessClass::BrokeredPreview),
    ("preview.run.status", RpcAccessClass::BrokeredPreview),
    ("preview.run.list", RpcAccessClass::BrokeredPreview),
    ("preview.run.summary", RpcAccessClass::BrokeredPreview),
    ("preview.view.open", RpcAccessClass::BrokeredPreview),
    ("preview.view.snapshot", RpcAccessClass::BrokeredPreview),
    ("preview.view.close", RpcAccessClass::BrokeredPreview),
    ("preview.plan.admit", RpcAccessClass::BrokeredPreview),
    ("preview.plan.apply", RpcAccessClass::BrokeredPreview),
    ("preview.run.appendRtt", RpcAccessClass::BrokeredPreview),
    ("preview.run.reanchorClock", RpcAccessClass::BrokeredPreview),
    ("preview.run.recordFault", RpcAccessClass::BrokeredPreview),
    ("preview.bundle.export", RpcAccessClass::BrokeredPreview),
    ("preview.bundle.inspect", RpcAccessClass::BrokeredPreview),
    ("preview.analyze.operator", RpcAccessClass::BrokeredPreview),
    ("preview.analyze.diff", RpcAccessClass::BrokeredPreview),
    ("preview.tool.manifest", RpcAccessClass::BrokeredPreview),
    ("preview.tool.request", RpcAccessClass::BrokeredPreview),
    ("preview.tool.decide", RpcAccessClass::BrokeredPreview),
    ("preview.tool.step", RpcAccessClass::BrokeredPreview),
    ("preview.tool.cancel", RpcAccessClass::BrokeredPreview),
    ("preview.tool.finish", RpcAccessClass::BrokeredPreview),
    ("preview.tool.processExit", RpcAccessClass::BrokeredPreview),
    ("preview.pack.matrix", RpcAccessClass::BrokeredPreview),
    ("preview.pack.validate", RpcAccessClass::BrokeredPreview),
];

pub(crate) fn classify_rpc_method(method: &str) -> Option<RpcAccessClass> {
    ALL_RPC_METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, class)| *class)
}

/// Extract non-privileged requester identity from data-channel params.
///
/// Data-channel callers can NEVER self-assert `ClientRole::Dap`; any `"dap"`
/// claim over JSON-RPC is downgraded to `ClientRole::WebUi`.
pub(crate) fn parse_rpc_requester(params: &Value) -> Requester {
    let role = match params["_clientRole"].as_str() {
        Some("agent") => ClientRole::Agent,
        Some("cli") => ClientRole::Cli,
        _ => ClientRole::WebUi,
    };
    let id = params["_clientId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("rpc-client");
    Requester::new(id, role)
}

fn parse_request_id(id: &Value) -> RequestId {
    RequestId(id.as_u64().unwrap_or(0))
}

fn refine_entry(method: &str, params: &Value, default_entry: UnprotectedEntry) -> UnprotectedEntry {
    if method == "eval.write" {
        if let Some(target) = params["target"].as_str() {
            if symbols::parse_hex_addr(target).is_some() {
                return UnprotectedEntry::RawAddressWrite;
            }
        }
    }
    default_entry
}

impl App {
    /// Enforce preview transaction protection before dispatching any legacy
    /// RPC handler. Returns `Ok(())` immediately when preview arbitration is
    /// not active (preserving 0.10.1 production behavior).
    pub(super) fn check_preview_entry_gate(
        &self,
        method: &str,
        params: &Value,
        id: &Value,
    ) -> Result<(), RpcError> {
        let Some(preview) = &self.preview else {
            return Ok(());
        };
        let broker = preview.broker();
        let blocked_entry =
            if method == "session.stats" && params["includeCalls"].as_bool().unwrap_or(false) {
                UnprotectedEntry::UnbrokeredEvalRead
            } else {
                match classify_rpc_method(method) {
                    Some(
                        RpcAccessClass::DirectTargetWrite(entry)
                        | RpcAccessClass::DirectTargetRead(entry)
                        | RpcAccessClass::DirectRunControl(entry),
                    ) => refine_entry(method, params, entry),
                    Some(
                        RpcAccessClass::ReadOnlyLocal
                        | RpcAccessClass::WorkspaceConfigWrite
                        | RpcAccessClass::LocalViewOrRecordControl
                        | RpcAccessClass::BrokeredPreview,
                    )
                    | None => return Ok(()),
                }
            };
        let requester = parse_rpc_requester(params);
        let request_id = parse_request_id(id);
        let fb = broker.reject_unprotected_entry(
            request_id,
            requester,
            blocked_entry,
            format!("preview entry gate blocked RPC '{method}'"),
        );
        let detail = feedback_to_json(&fb).to_string();
        let mut diag = Diagnostic::from(ProbeError::Unsupported(format!(
            "preview arbitration blocks unprotected RPC '{method}' (entry: {})",
            blocked_entry.as_str()
        )));
        diag.detail = Some(detail);
        Err(RpcError::from_diagnostic(diag))
    }
}

/// Project an adjudicated [`ControlFeedback`] into a `CONTROL-FEEDBACK@1`-ready
/// JSON value for presentation-layer adapters (`UI-12`).
pub(crate) fn feedback_to_json(fb: &ControlFeedback) -> Value {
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
        "handoffOccurred": fb.handoff_occurred,
        "outcome": outcome_to_json(&fb.outcome),
    })
}

pub(crate) fn phase_to_json(phase: &BrokerPhase) -> Value {
    match phase {
        BrokerPhase::Idle => json!({"kind": "idle"}),
        BrokerPhase::Stepping { op_id } => json!({
            "kind": "stepping",
            "opSequence": op_id.sequence(),
        }),
        BrokerPhase::Breakpoints { op_id } => json!({
            "kind": "breakpoints",
            "opSequence": op_id.sequence(),
        }),
        BrokerPhase::Reloading {
            op_id,
            flash_blocked,
        } => json!({
            "kind": "reloading",
            "opSequence": op_id.sequence(),
            "flashBlocked": flash_blocked,
        }),
        BrokerPhase::ToolTransaction { op_id } => json!({
            "kind": "tool_transaction",
            "opSequence": op_id.sequence(),
        }),
        BrokerPhase::RecoveryRequired { reason } => json!({
            "kind": "recovery_required",
            "flashBlocked": true,
            "reason": reason.as_ref(),
        }),
    }
}

fn stale_read_to_json(snap: &StaleReadSnapshot) -> Value {
    json!({
        "addr": format!("{:#010x}", snap.addr),
        "bytes": snap.bytes,
        "capturedAtNs": snap.captured_at_ns,
        "ageNs": snap.age_ns,
    })
}

fn intent_to_json(intent: ControlIntentKind) -> Value {
    match intent {
        ControlIntentKind::Halt => json!({"kind": "halt"}),
        ControlIntentKind::Go => json!({"kind": "go"}),
        ControlIntentKind::Reset { halt } => json!({"kind": "reset", "halt": halt}),
    }
}

fn origin_str(origin: ReadOrigin) -> &'static str {
    match origin {
        ReadOrigin::PublishedCache => "published_cache",
        ReadOrigin::RamCache => "ram_cache",
        ReadOrigin::LiveRam => "live_ram",
    }
}

pub(crate) fn deny_code_str(code: DenyCode) -> &'static str {
    match code {
        DenyCode::RoleForbidden => "role_forbidden",
        DenyCode::Occupied => "occupied",
        DenyCode::NotController => "not_controller",
        DenyCode::NoController => "no_controller",
        DenyCode::StaleGeneration => "stale_generation",
        DenyCode::FirmwareMismatch => "firmware_mismatch",
        DenyCode::StaleOperation => "stale_operation",
        DenyCode::GrantNotFound => "grant_not_found",
        DenyCode::GranteeMismatch => "grantee_mismatch",
        DenyCode::ForbiddenRegion => "forbidden_region",
        DenyCode::UnsupportedPlace => "unsupported_place",
        DenyCode::OutOfRange => "out_of_range",
        DenyCode::RateLimited => "rate_limited",
        DenyCode::BudgetExceeded => "budget_exceeded",
        DenyCode::NotFound => "not_found",
        DenyCode::OperatorDenied => "operator_denied",
        DenyCode::ApprovalNotFound => "approval_not_found",
        DenyCode::UnprotectedEntryDisabled => "unprotected_entry_disabled",
        DenyCode::InvalidRequest => "invalid_request",
    }
}

fn outcome_to_json(outcome: &FeedbackOutcome) -> Value {
    match outcome {
        FeedbackOutcome::ControlClaimed => json!({"kind": "control_claimed"}),
        FeedbackOutcome::ControlHandedOff { new_owner } => json!({
            "kind": "control_handed_off",
            "newOwner": {"id": new_owner.id.as_ref(), "role": new_owner.role.as_str()},
        }),
        FeedbackOutcome::ControlReleased => json!({"kind": "control_released"}),
        FeedbackOutcome::PublishedRead {
            symbol,
            value,
            captured_at_ns,
            age_ns,
            stale,
            phase,
            value_firmware_digest,
        } => json!({
            "kind": "published_read",
            "symbol": symbol.as_ref(),
            "value": value,
            "capturedAtNs": captured_at_ns,
            "ageNs": age_ns,
            "stale": stale,
            "phase": phase_to_json(phase),
            "valueFirmwareDigest": value_firmware_digest.as_ref(),
        }),
        FeedbackOutcome::RamRead {
            addr,
            bytes,
            origin,
            captured_at_ns,
            age_ns,
            stale,
        } => json!({
            "kind": "ram_read",
            "addr": format!("{addr:#010x}"),
            "bytes": bytes,
            "origin": origin_str(*origin),
            "capturedAtNs": captured_at_ns,
            "ageNs": age_ns,
            "stale": stale,
        }),
        FeedbackOutcome::ParamGranted {
            grant_id,
            symbol,
            expires_at_ns,
            version,
        } => json!({
            "kind": "param_granted",
            "grantId": grant_id.0,
            "symbol": symbol.as_ref(),
            "expiresAtNs": expires_at_ns,
            "version": version,
        }),
        FeedbackOutcome::ParamConfirmed {
            grant_id,
            symbol,
            value,
            version,
        } => json!({
            "kind": "param_confirmed",
            "grantId": grant_id.0,
            "symbol": symbol.as_ref(),
            "value": value,
            "version": version,
        }),
        FeedbackOutcome::PendingApproval {
            approval_id,
            intent,
            expires_at_ns,
        } => json!({
            "kind": "pending_approval",
            "approvalId": approval_id.0,
            "intent": intent_to_json(*intent),
            "expiresAtNs": expires_at_ns,
            "executed": false,
        }),
        FeedbackOutcome::ControlExecuted {
            intent,
            approval_id,
            synced_to_controller,
        } => json!({
            "kind": "control_executed",
            "intent": intent_to_json(*intent),
            "approvalId": approval_id.map(|id| id.0),
            "syncedToController": synced_to_controller,
        }),
        FeedbackOutcome::Cancelled { op_id } => json!({
            "kind": "cancelled",
            "opSequence": op_id.sequence(),
        }),
        FeedbackOutcome::Busy {
            phase,
            queued,
            stale_read,
        } => json!({
            "kind": "busy",
            "phase": phase_to_json(phase),
            "queued": queued,
            "staleRead": stale_read.as_ref().map(stale_read_to_json),
        }),
        FeedbackOutcome::Expired {
            grant_id,
            approval_id,
        } => json!({
            "kind": "expired",
            "grantId": grant_id.map(|id| id.0),
            "approvalId": approval_id.map(|id| id.0),
        }),
        FeedbackOutcome::Conflict {
            grant_id,
            expected_version,
            actual_version,
        } => json!({
            "kind": "conflict",
            "grantId": grant_id.0,
            "expectedVersion": expected_version,
            "actualVersion": actual_version,
        }),
        FeedbackOutcome::Denied { code, detail } => json!({
            "kind": "denied",
            "code": deny_code_str(*code),
            "detail": detail.as_ref(),
        }),
        FeedbackOutcome::RecoveryRequired { reason, stale_read } => json!({
            "kind": "recovery_required",
            "reason": reason.as_ref(),
            "staleRead": stale_read.as_ref().map(stale_read_to_json),
        }),
    }
}
