//! Types, validation, and audit projection helpers for controlled Tool transactions.

use std::sync::Arc;

use haltd_contracts::SessionStamp;

use crate::compat::OperationId;

use super::policy::{denied, validate_param_place};
use super::state::{BrokerState, FinishRecord};
use super::types::{
    BrokerPhase, DenyCode, FeedbackOutcome, ParamPlaceSpec, RamRange, RequestId, Requester,
    TargetIdentity,
};

pub(super) const MAX_TOOL_TTL_NS: u64 = 30_000_000_000; // 30 s hard ceiling matching manifest

/// Opaque identifier of a pending official Tool transaction approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ToolApprovalId(pub u64);

/// Request to initiate one official controlled Tool transaction.
#[derive(Debug, Clone)]
pub struct ToolTransactionRequest {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub tool_id: Arc<str>,
    pub symbol: Arc<str>,
    pub type_name: Arc<str>,
    pub place: ParamPlaceSpec,
    pub min_value: f64,
    pub max_value: f64,
    pub min_interval_ns: u64,
    pub max_steps: u32,
    pub ttl_ns: u64,
    pub safe_restore_value: Option<f64>,
    pub reason: Arc<str>,
}

/// Pending official Tool approval awaiting explicit primary-controller review.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingToolApproval {
    pub approval_id: ToolApprovalId,
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub target: TargetIdentity,
    pub tool_id: Arc<str>,
    pub symbol: Arc<str>,
    pub type_name: Arc<str>,
    pub fixed_ram_addr: u32,
    pub size_bytes: u8,
    pub min_value: f64,
    pub max_value: f64,
    pub min_interval_ns: u64,
    pub max_steps: u32,
    pub safe_restore_value: Option<f64>,
    pub created_at_ns: i64,
    pub expires_at_ns: i64,
    pub reason: Arc<str>,
}

/// Internal state of an active exclusive official Tool transaction.
#[derive(Debug, Clone)]
pub(super) struct ActiveToolTransaction {
    pub op_id: OperationId,
    pub approval_id: ToolApprovalId,
    pub tool_id: Arc<str>,
    pub requester: Requester,
    pub approved_by: Requester,
    pub stamp: SessionStamp,
    pub target: TargetIdentity,
    pub symbol: Arc<str>,
    pub type_name: Arc<str>,
    pub fixed_ram_addr: u32,
    pub size_bytes: u8,
    pub min_value: f64,
    pub max_value: f64,
    pub min_interval_ns: u64,
    pub max_steps: u32,
    pub steps_executed: u32,
    pub mutations_started: u32,
    pub safe_restore_value: Option<f64>,
    pub expires_at_ns: i64,
    pub last_write_ns: Option<i64>,
    pub cancelled: bool,
    pub cancel_reason: Option<Arc<str>>,
}

/// Read-only snapshot of the currently active tool transaction (if any).
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveToolSummary {
    pub op_id: OperationId,
    pub approval_id: ToolApprovalId,
    pub tool_id: Arc<str>,
    pub symbol: Arc<str>,
    pub fixed_ram_addr: u32,
    pub steps_executed: u32,
    pub max_steps: u32,
    pub mutations_started: u32,
    pub cancelled: bool,
    pub expires_at_ns: i64,
}

/// Request to execute one bounded numeric step inside an approved Tool transaction.
#[derive(Debug, Clone)]
pub struct ToolStepRequest {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub op_id: OperationId,
    pub value: f64,
    pub reason: Arc<str>,
}

/// Adjudicated outcome for official controlled Tool lifecycle operations.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolOutcome {
    PendingApproval {
        approval_id: ToolApprovalId,
        tool_id: Arc<str>,
        expires_at_ns: i64,
    },
    TransactionStarted {
        op_id: OperationId,
        approval_id: ToolApprovalId,
        tool_id: Arc<str>,
        expires_at_ns: i64,
    },
    StepCommitted {
        op_id: OperationId,
        step_index: u32,
        value: f64,
    },
    Cancelled {
        op_id: OperationId,
        steps_executed: u32,
        mutations_started: u32,
        already_started_actions_not_undone: bool,
    },
    TransactionFinished {
        op_id: OperationId,
        steps_executed: u32,
        restored_safe_value: Option<f64>,
    },
    ProcessExitClean {
        op_id: OperationId,
        reason: Arc<str>,
    },
    Busy {
        phase: BrokerPhase,
    },
    Expired {
        approval_id: Option<ToolApprovalId>,
        op_id: Option<OperationId>,
    },
    Denied {
        code: DenyCode,
        detail: Arc<str>,
    },
    RecoveryRequired {
        reason: Arc<str>,
    },
}

/// Structured feedback returned to callers and CLI/WebUI for every Tool action.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolFeedback {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub firmware_digest: Arc<str>,
    pub at_ns: i64,
    pub outcome: ToolOutcome,
    pub next_step: Arc<str>,
}

pub(super) fn validate_tool_request(
    req: &ToolTransactionRequest,
    ram_ranges: &[RamRange],
) -> Result<(u32, u8), (DenyCode, &'static str)> {
    if req.symbol.trim().is_empty() || req.type_name.trim().is_empty() {
        return Err((
            DenyCode::InvalidRequest,
            "tool transaction requires non-empty symbol and type name",
        ));
    }
    if !req.min_value.is_finite() || !req.max_value.is_finite() || req.min_value > req.max_value {
        return Err((
            DenyCode::InvalidRequest,
            "tool bounds must be finite with min_value <= max_value",
        ));
    }
    if let Some(restore) = req.safe_restore_value {
        if !restore.is_finite() || restore < req.min_value || restore > req.max_value {
            return Err((
                DenyCode::OutOfRange,
                "safe_restore_value must lie within [min_value, max_value]",
            ));
        }
    }
    if req.max_steps == 0 || req.max_steps > 1000 {
        return Err((
            DenyCode::InvalidRequest,
            "tool max_steps must be in 1..=1000",
        ));
    }
    if req.ttl_ns == 0 || req.ttl_ns > MAX_TOOL_TTL_NS {
        return Err((
            DenyCode::InvalidRequest,
            "tool ttl_ns must be > 0 and <= 30 seconds",
        ));
    }
    validate_param_place(req.place, ram_ranges)
}

pub(super) fn validate_active_step(
    active: Option<&ActiveToolTransaction>,
    phase: &BrokerPhase,
    req: &ToolStepRequest,
    current_stamp: SessionStamp,
    current_target: &TargetIdentity,
    now_ns: i64,
) -> Result<(u32, u8, Arc<str>), ToolOutcome> {
    let Some(tx) = active else {
        return Err(tool_denied(
            DenyCode::StaleOperation,
            "no active tool transaction",
        ));
    };
    if !matches!(phase, BrokerPhase::ToolTransaction { op_id } if *op_id == req.op_id)
        || tx.op_id != req.op_id
    {
        return Err(tool_denied(
            DenyCode::StaleOperation,
            "operation does not match active tool transaction",
        ));
    }
    if tx.requester != req.requester && tx.approved_by != req.requester {
        return Err(tool_denied(
            DenyCode::GranteeMismatch,
            "caller does not match approved tool transaction requester",
        ));
    }
    if req.stamp != current_stamp || tx.stamp != current_stamp {
        return Err(tool_denied(
            DenyCode::StaleGeneration,
            "session generation changed; tool lease invalidated",
        ));
    }
    if tx.target != *current_target {
        return Err(tool_denied(
            DenyCode::FirmwareMismatch,
            "target identity or firmware digest changed; tool lease invalidated",
        ));
    }
    if tx.cancelled {
        return Err(tool_denied(
            DenyCode::StaleOperation,
            "tool transaction was cancelled; refusing further steps",
        ));
    }
    if now_ns > tx.expires_at_ns {
        return Err(ToolOutcome::Expired {
            approval_id: None,
            op_id: Some(tx.op_id),
        });
    }
    if tx.steps_executed >= tx.max_steps {
        return Err(tool_denied(
            DenyCode::BudgetExceeded,
            "tool transaction reached approved max_steps limit",
        ));
    }
    if !req.value.is_finite() || req.value < tx.min_value || req.value > tx.max_value {
        return Err(tool_denied(
            DenyCode::OutOfRange,
            "step value is non-finite or outside approved [min, max] bounds",
        ));
    }
    if let Some(last_ns) = tx.last_write_ns {
        let elapsed = now_ns.saturating_sub(last_ns);
        if elapsed < 0 || (elapsed as u64) < tx.min_interval_ns {
            return Err(tool_denied(
                DenyCode::RateLimited,
                "tool step exceeds approved rate limit",
            ));
        }
    }
    Ok((tx.fixed_ram_addr, tx.size_bytes, Arc::clone(&tx.type_name)))
}

pub(super) fn tool_denied(code: DenyCode, detail: impl Into<Arc<str>>) -> ToolOutcome {
    ToolOutcome::Denied {
        code,
        detail: detail.into(),
    }
}

pub(super) fn map_blocked(outcome: FeedbackOutcome) -> ToolOutcome {
    match outcome {
        FeedbackOutcome::RecoveryRequired { reason, .. } => {
            ToolOutcome::RecoveryRequired { reason }
        }
        FeedbackOutcome::Busy { phase, .. } => ToolOutcome::Busy { phase },
        FeedbackOutcome::Denied { code, detail } => ToolOutcome::Denied { code, detail },
        _ => tool_denied(
            DenyCode::InvalidRequest,
            "tool action blocked by broker state",
        ),
    }
}

pub(super) fn next_step_for(outcome: &ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::PendingApproval { .. } => {
            "Await explicit primary-controller approval or denial; zero hardware calls made."
        }
        ToolOutcome::TransactionStarted { .. } => {
            "Execute bounded steps within TTL or cancel out-of-band before finishing."
        }
        ToolOutcome::StepCommitted { .. } => {
            "Proceed to next bounded step or call finish_tool_transaction."
        }
        ToolOutcome::Cancelled { .. } => {
            "Call finish_tool_transaction (optionally restoring safe value); already-started hardware writes were not undone."
        }
        ToolOutcome::TransactionFinished { .. } | ToolOutcome::ProcessExitClean { .. } => {
            "Session returned to idle."
        }
        ToolOutcome::Busy { .. } => {
            "Wait for active exclusive operation to finish; request was not queued."
        }
        ToolOutcome::Expired { .. } => "Request a fresh explicit approval if still needed.",
        ToolOutcome::Denied { .. } => {
            "Review denial code; do not bypass controller or issue raw memory writes."
        }
        ToolOutcome::RecoveryRequired { .. } => {
            "Do NOT retry writes. Inspect hardware and run explicit recovery verifying device, UID, and firmware digest."
        }
    }
}

pub(super) fn finish_tool(
    state: &mut BrokerState,
    rec: FinishRecord,
    outcome: ToolOutcome,
) -> ToolFeedback {
    let audit_outcome = match &outcome {
        ToolOutcome::RecoveryRequired { reason } => FeedbackOutcome::RecoveryRequired {
            reason: Arc::clone(reason),
            stale_read: None,
        },
        ToolOutcome::Busy { phase } => FeedbackOutcome::Busy {
            phase: phase.clone(),
            queued: false,
            stale_read: None,
        },
        ToolOutcome::Denied { code, detail } => denied(*code, Arc::clone(detail)),
        ToolOutcome::Expired { .. } => FeedbackOutcome::Expired {
            grant_id: None,
            approval_id: None,
        },
        ToolOutcome::Cancelled { op_id, .. } => FeedbackOutcome::Cancelled { op_id: *op_id },
        _ => FeedbackOutcome::ControlClaimed,
    };
    let fb = state.finish(rec, audit_outcome);
    ToolFeedback {
        request_id: fb.request_id,
        requester: fb.requester,
        stamp: fb.stamp,
        firmware_digest: fb.firmware_digest,
        at_ns: fb.at_ns,
        next_step: Arc::from(next_step_for(&outcome)),
        outcome,
    }
}
