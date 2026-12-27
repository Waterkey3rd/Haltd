//! Control intents, primary-controller approvals, cancel, and bypass rejection.

use std::sync::Arc;

use haltd_contracts::SessionStamp;

use crate::compat::OperationId;

use super::policy::{denied, phase_blocks_mutation};
use super::state::{lock_or_fail_closed, read_clock, FinishRecord, IoFenceGuard};
use super::types::{
    ApprovalDecision, ApprovalId, BrokerPhase, ControlFeedback, ControlIntentKind,
    ControlIntentRequest, DenyCode, FeedbackOutcome, PendingApproval, RequestId, Requester,
    UnprotectedEntry,
};
use super::ControlBroker;

struct ControlExecMeta {
    request_id: RequestId,
    approval_id: Option<ApprovalId>,
    requester: Requester,
    approved_by: Requester,
    intent: ControlIntentKind,
    reason: Arc<str>,
}

impl ControlBroker {
    /// Submit a control intent (Reset / Halt / Go) from a non-owner such as an
    /// Agent for explicit primary-controller approval. Never touches hardware.
    pub fn request_control_intent(&self, req: ControlIntentRequest) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            req.request_id,
            req.requester.clone(),
            "control.request",
            Arc::clone(&req.reason),
            now_ns,
        );
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return state.finish(rec, blocked);
        }
        if state.owner.is_none() {
            return state.finish(
                rec,
                denied(
                    DenyCode::NoController,
                    "no primary controller available to approve request",
                ),
            );
        }
        if req.stamp != state.stamp {
            return state.finish(
                rec,
                denied(
                    DenyCode::StaleGeneration,
                    "control intent bound to stale generation",
                ),
            );
        }
        if req.ttl_ns == 0 {
            return state.finish(
                rec,
                denied(
                    DenyCode::InvalidRequest,
                    "control intent ttl_ns must be positive",
                ),
            );
        }
        let Some(expires_at_ns) = now_ns.checked_add(i64::try_from(req.ttl_ns).unwrap_or(i64::MAX))
        else {
            return state.finish(
                rec,
                denied(
                    DenyCode::InvalidRequest,
                    "approval expiry timestamp overflow",
                ),
            );
        };
        let approval_id = ApprovalId(state.next_approval_id);
        state.next_approval_id += 1;
        let stamp = state.stamp;
        let firmware_digest = Arc::clone(&state.target.firmware_digest);
        state.approvals.insert(
            approval_id,
            PendingApproval {
                approval_id,
                request_id: req.request_id,
                requester: req.requester,
                stamp,
                firmware_digest,
                intent: req.intent,
                reason: req.reason,
                created_at_ns: now_ns,
                expires_at_ns,
            },
        );
        state.finish(
            rec,
            FeedbackOutcome::PendingApproval {
                approval_id,
                intent: req.intent,
                expires_at_ns,
            },
        )
    }

    /// Primary controller approves or denies one pending control intent.
    ///
    /// Denied, expired, stale, or busy requests execute zero hardware calls.
    /// Approved requests execute once and publish a sync notification.
    pub fn decide_approval(
        &self,
        approver: Requester,
        approval_id: ApprovalId,
        decision: ApprovalDecision,
        driver_exec: impl FnOnce(ControlIntentKind) -> std::result::Result<(), String>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let (pending, fence) = {
            let mut state = lock_or_fail_closed(&self.state);
            let req_id = state
                .approvals
                .get(&approval_id)
                .map_or(RequestId(0), |a| a.request_id);
            if let Err(outcome) = state.require_owner(&approver) {
                let rec = FinishRecord::new(
                    req_id,
                    approver,
                    "control.decide",
                    "non-controller decision attempt",
                    now_ns,
                );
                return state.finish(rec, outcome);
            }
            let Some(pending) = state.approvals.remove(&approval_id) else {
                let rec = FinishRecord::new(
                    RequestId(0),
                    approver,
                    "control.decide",
                    "unknown or already decided approval",
                    now_ns,
                );
                return state.finish(
                    rec,
                    denied(
                        DenyCode::ApprovalNotFound,
                        "approval does not exist or already resolved",
                    ),
                );
            };
            let rec = FinishRecord::new(
                pending.request_id,
                pending.requester.clone(),
                "control.decide",
                Arc::clone(&pending.reason),
                now_ns,
            );
            if pending.stamp != state.stamp {
                return state.finish(
                    rec,
                    denied(
                        DenyCode::StaleGeneration,
                        "approval generation no longer matches",
                    ),
                );
            }
            if pending.firmware_digest != state.target.firmware_digest {
                return state.finish(
                    rec,
                    denied(
                        DenyCode::FirmwareMismatch,
                        "firmware changed while approval was pending",
                    ),
                );
            }
            if now_ns > pending.expires_at_ns {
                return state.finish(
                    rec,
                    FeedbackOutcome::Expired {
                        grant_id: None,
                        approval_id: Some(approval_id),
                    },
                );
            }
            if let ApprovalDecision::Deny { reason } = decision {
                let deny_rec = FinishRecord::new(
                    pending.request_id,
                    pending.requester,
                    "control.decide",
                    Arc::clone(&reason),
                    now_ns,
                );
                return state.finish(deny_rec, denied(DenyCode::OperatorDenied, reason));
            }
            if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
                return state.finish(rec, blocked);
            }
            (pending, IoFenceGuard::enter(&self.state, &mut state))
        };

        let result = driver_exec(pending.intent);
        drop(fence);

        self.commit_control_exec(
            ControlExecMeta {
                request_id: pending.request_id,
                approval_id: Some(pending.approval_id),
                requester: pending.requester,
                approved_by: approver,
                intent: pending.intent,
                reason: pending.reason,
            },
            result,
        )
    }

    /// Direct run-control execution by the current primary controller (`Dap`,
    /// or `Cli` after acquiring vacant control).
    pub fn execute_owner_control(
        &self,
        request_id: RequestId,
        owner: Requester,
        stamp: SessionStamp,
        intent: ControlIntentKind,
        reason: impl Into<Arc<str>>,
        driver_exec: impl FnOnce(ControlIntentKind) -> std::result::Result<(), String>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let reason: Arc<str> = reason.into();
        let fence = {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                request_id,
                owner.clone(),
                "control.owner",
                Arc::clone(&reason),
                now_ns,
            );
            if let Err(outcome) = state.require_owner(&owner) {
                return state.finish(rec, outcome);
            }
            if stamp != state.stamp {
                return state.finish(
                    rec,
                    denied(
                        DenyCode::StaleGeneration,
                        "owner control bound to stale generation",
                    ),
                );
            }
            if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
                return state.finish(rec, blocked);
            }
            IoFenceGuard::enter(&self.state, &mut state)
        };

        let result = driver_exec(intent);
        drop(fence);

        self.commit_control_exec(
            ControlExecMeta {
                request_id,
                approval_id: None,
                requester: owner.clone(),
                approved_by: owner,
                intent,
                reason,
            },
            result,
        )
    }

    fn commit_control_exec(
        &self,
        meta: ControlExecMeta,
        result: std::result::Result<(), String>,
    ) -> ControlFeedback {
        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            meta.request_id,
            meta.requester.clone(),
            "control.execute",
            meta.reason,
            done_ns,
        );
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let outcome = FeedbackOutcome::RecoveryRequired {
                reason: Arc::clone(reason),
                stale_read: None,
            };
            return state.finish(rec, outcome);
        }
        match result {
            Ok(()) => {
                state.record_sync(
                    meta.request_id,
                    meta.approval_id,
                    meta.intent,
                    meta.requester,
                    meta.approved_by,
                    done_ns,
                );
                state.finish(
                    rec,
                    FeedbackOutcome::ControlExecuted {
                        intent: meta.intent,
                        approval_id: meta.approval_id,
                        synced_to_controller: true,
                    },
                )
            }
            Err(err) => {
                let cause: Arc<str> = format!("control execution outcome uncertain: {err}").into();
                state.latch_recovery(Arc::clone(&cause));
                state.finish(
                    rec,
                    FeedbackOutcome::RecoveryRequired {
                        reason: cause,
                        stale_read: None,
                    },
                )
            }
        }
    }

    /// Dedicated out-of-band cancel path allowed while `Stepping(op_id)`.
    ///
    /// Never waits behind the stepping queue and never permits unauthorized
    /// callers or stale operation IDs.
    pub fn cancel_operation(
        &self,
        request_id: RequestId,
        requester: Requester,
        op_id: OperationId,
        reason: impl Into<Arc<str>>,
        cancel_fn: impl FnOnce(OperationId) -> std::result::Result<(), String>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let reason: Arc<str> = reason.into();
        {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                request_id,
                requester.clone(),
                "control.cancel",
                Arc::clone(&reason),
                now_ns,
            );
            if let Err(outcome) = state.require_owner(&requester) {
                return state.finish(rec, outcome);
            }
            match state.phase {
                BrokerPhase::Stepping { op_id: active } if active == op_id => {}
                _ => {
                    return state.finish(
                        rec,
                        denied(DenyCode::StaleOperation, "operation is not the active step"),
                    );
                }
            }
        }
        let outcome = match cancel_fn(op_id) {
            Ok(()) => FeedbackOutcome::Cancelled { op_id },
            Err(err) => denied(DenyCode::StaleOperation, err),
        };
        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(request_id, requester, "control.cancel", reason, done_ns);
        state.finish(rec, outcome)
    }

    /// Explicitly reject and audit any unprotected or legacy bypass entry point
    /// (raw hex writes, bitfields, dynamic pointers, RTT downlink, unbrokered
    /// RPCs) with zero hardware calls and no fallback.
    pub fn reject_unprotected_entry(
        &self,
        request_id: RequestId,
        requester: Requester,
        entry: UnprotectedEntry,
        reason: impl Into<Arc<str>>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let detail = format!(
            "entry '{}' is disabled in preview without transaction protection; legacy bypass fallback is forbidden",
            entry.as_str()
        );
        let rec = FinishRecord::new(request_id, requester, entry.as_str(), reason, now_ns);
        state.finish(rec, denied(DenyCode::UnprotectedEntryDisabled, detail))
    }
}
