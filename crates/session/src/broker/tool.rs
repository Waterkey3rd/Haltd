//! Controlled official Tool transaction lifecycle inside [`super::ControlBroker`].
//!
//! Proves M4/P1-02 invariants:
//! - Explicit primary-controller approval before entering `BrokerPhase::ToolTransaction`
//! - Fixed plain-RAM scalar bounds only (no raw hex addresses, MMIO, bitfields, or pointers)
//! - Out-of-band cancellation (never claims to undo already-started hardware writes)
//! - Fail-closed `RecoveryRequired` on write failure, transport loss, or mid-transaction
//!   process exit (process exit != target recovery; zero automatic write retries)
//! - Immediate invalidation on generation advance or target/firmware change

use std::sync::Arc;

use crate::compat::OperationId;
use crate::tool_spec::{lookup_official_tool, OFFICIAL_SAFE_PARAM_SWEEP_ID};

use super::policy::phase_blocks_mutation;
use super::state::{lock_or_fail_closed, read_clock, FinishRecord, IoFenceGuard};
use super::tool_types::{
    finish_tool, map_blocked, tool_denied, validate_active_step, validate_tool_request,
    ActiveToolTransaction,
};
use super::types::{ApprovalDecision, BrokerPhase, ClientRole, DenyCode, RequestId, Requester};
use super::ControlBroker;

pub use super::tool_types::{
    ActiveToolSummary, PendingToolApproval, ToolApprovalId, ToolFeedback, ToolOutcome,
    ToolStepRequest, ToolTransactionRequest,
};

impl ControlBroker {
    pub fn pending_tool_approvals(&self) -> Vec<PendingToolApproval> {
        let now = read_clock(&self.clock);
        lock_or_fail_closed(&self.state)
            .tool_approvals
            .values()
            .filter(|a| a.expires_at_ns >= now)
            .cloned()
            .collect()
    }

    /// Drop this process's pending approvals and resolve only its own active
    /// transaction. The operation ID is checked again by on_tool_process_exit.
    pub fn on_tool_requester_exit(
        &self,
        requester: &Requester,
        detail: &str,
    ) -> Option<ToolFeedback> {
        let op = {
            let mut state = lock_or_fail_closed(&self.state);
            state
                .tool_approvals
                .retain(|_, approval| &approval.requester != requester);
            state
                .active_tool
                .as_ref()
                .filter(|tx| &tx.requester == requester)?
                .op_id
        };
        Some(self.on_tool_process_exit(RequestId(0), op, detail))
    }

    pub fn active_tool_summary(&self) -> Option<ActiveToolSummary> {
        lock_or_fail_closed(&self.state)
            .active_tool
            .as_ref()
            .map(|t| ActiveToolSummary {
                op_id: t.op_id,
                approval_id: t.approval_id,
                tool_id: Arc::clone(&t.tool_id),
                symbol: Arc::clone(&t.symbol),
                fixed_ram_addr: t.fixed_ram_addr,
                steps_executed: t.steps_executed,
                max_steps: t.max_steps,
                mutations_started: t.mutations_started,
                cancelled: t.cancelled,
                expires_at_ns: t.expires_at_ns,
            })
    }

    /// Resolve the authentic `OperationId` for an active tool transaction by sequence number.
    /// Keeps `OperationId` unforgeable outside `haltd-session`.
    pub fn resolve_active_tool_op(&self, op_sequence: u64) -> Option<OperationId> {
        lock_or_fail_closed(&self.state)
            .active_tool
            .as_ref()
            .filter(|t| t.op_id.sequence() == op_sequence)
            .map(|t| t.op_id)
    }

    /// Submit a request for an official controlled Tool transaction. Never touches hardware.
    pub fn request_tool_transaction(&self, req: ToolTransactionRequest) -> ToolFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            req.request_id,
            req.requester.clone(),
            "tool.request",
            Arc::clone(&req.reason),
            now_ns,
        );
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return finish_tool(&mut state, rec, map_blocked(blocked));
        }
        if state.owner.is_none() {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::NoController,
                    "no primary controller available to approve tool transaction",
                ),
            );
        }
        if req.stamp != state.stamp {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::StaleGeneration,
                    "tool request bound to stale session generation",
                ),
            );
        }
        let Some(manifest) = lookup_official_tool(&req.tool_id) else {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::InvalidRequest,
                    "only fixed official controlled tools may request hardware transactions",
                ),
            );
        };
        if manifest.tool_id != OFFICIAL_SAFE_PARAM_SWEEP_ID || !manifest.raw_memory_write_disabled {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::UnprotectedEntryDisabled,
                    "tool manifest does not enforce M4 read-only/bounded policy",
                ),
            );
        }
        let (addr, size_bytes) = match validate_tool_request(&req, &state.ram_ranges) {
            Ok(pair) => pair,
            Err((code, detail)) => return finish_tool(&mut state, rec, tool_denied(code, detail)),
        };
        let Some(expires_at_ns) = now_ns.checked_add(i64::try_from(req.ttl_ns).unwrap_or(i64::MAX))
        else {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(DenyCode::InvalidRequest, "tool TTL overflow"),
            );
        };
        let approval_id = ToolApprovalId(state.next_tool_approval_id);
        state.next_tool_approval_id += 1;
        let target = state.target.clone();
        let stamp = state.stamp;
        let tool_id: Arc<str> = Arc::from(manifest.tool_id);
        state.tool_approvals.insert(
            approval_id,
            PendingToolApproval {
                approval_id,
                request_id: req.request_id,
                requester: req.requester,
                stamp,
                target,
                tool_id: Arc::clone(&tool_id),
                symbol: req.symbol,
                type_name: req.type_name,
                fixed_ram_addr: addr,
                size_bytes,
                min_value: req.min_value,
                max_value: req.max_value,
                min_interval_ns: req.min_interval_ns,
                max_steps: req.max_steps,
                safe_restore_value: req.safe_restore_value,
                created_at_ns: now_ns,
                expires_at_ns,
                reason: req.reason,
            },
        );
        finish_tool(
            &mut state,
            rec,
            ToolOutcome::PendingApproval {
                approval_id,
                tool_id,
                expires_at_ns,
            },
        )
    }

    /// Primary controller explicitly approves or denies a pending Tool transaction.
    pub fn decide_tool_transaction(
        &self,
        approver: Requester,
        approval_id: ToolApprovalId,
        decision: ApprovalDecision,
    ) -> ToolFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let req_id = state
            .tool_approvals
            .get(&approval_id)
            .map_or(RequestId(0), |a| a.request_id);
        if let Err(outcome) = state.require_owner(&approver) {
            let rec = FinishRecord::new(
                req_id,
                approver,
                "tool.decide",
                "non-controller tool approval attempt",
                now_ns,
            );
            return finish_tool(&mut state, rec, map_blocked(outcome));
        }
        let Some(pending) = state.tool_approvals.remove(&approval_id) else {
            let rec = FinishRecord::new(
                RequestId(0),
                approver,
                "tool.decide",
                "unknown or already decided tool approval",
                now_ns,
            );
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::ApprovalNotFound,
                    "tool approval does not exist or already resolved",
                ),
            );
        };
        let rec = FinishRecord::new(
            pending.request_id,
            pending.requester.clone(),
            "tool.decide",
            Arc::clone(&pending.reason),
            now_ns,
        );
        if pending.stamp != state.stamp {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::StaleGeneration,
                    "session generation changed while tool approval was pending",
                ),
            );
        }
        if pending.target != state.target {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::FirmwareMismatch,
                    "target device, UID, or firmware digest changed before approval",
                ),
            );
        }
        if now_ns > pending.expires_at_ns {
            return finish_tool(
                &mut state,
                rec,
                ToolOutcome::Expired {
                    approval_id: Some(approval_id),
                    op_id: None,
                },
            );
        }
        if let ApprovalDecision::Deny { reason } = decision {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(DenyCode::OperatorDenied, reason),
            );
        }
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return finish_tool(&mut state, rec, map_blocked(blocked));
        }
        let op_id = match Self::allocate_operation(&mut state) {
            Ok(id) => id,
            Err(_) => {
                return finish_tool(
                    &mut state,
                    rec,
                    tool_denied(DenyCode::StaleGeneration, "operation sequence exhausted"),
                );
            }
        };
        let tool_id = Arc::clone(&pending.tool_id);
        let expires_at_ns = pending.expires_at_ns;
        state.phase = BrokerPhase::ToolTransaction { op_id };
        state.active_tool = Some(ActiveToolTransaction {
            op_id,
            approval_id,
            tool_id: Arc::clone(&tool_id),
            requester: pending.requester,
            approved_by: approver,
            stamp: state.stamp,
            target: state.target.clone(),
            symbol: pending.symbol,
            type_name: pending.type_name,
            fixed_ram_addr: pending.fixed_ram_addr,
            size_bytes: pending.size_bytes,
            min_value: pending.min_value,
            max_value: pending.max_value,
            min_interval_ns: pending.min_interval_ns,
            max_steps: pending.max_steps,
            steps_executed: 0,
            mutations_started: 0,
            safe_restore_value: pending.safe_restore_value,
            expires_at_ns,
            last_write_ns: None,
            cancelled: false,
            cancel_reason: None,
        });
        finish_tool(
            &mut state,
            rec,
            ToolOutcome::TransactionStarted {
                op_id,
                approval_id,
                tool_id,
                expires_at_ns,
            },
        )
    }

    /// Execute one bounded step inside an active `BrokerPhase::ToolTransaction`.
    pub fn execute_tool_step(
        &self,
        req: ToolStepRequest,
        driver_write: impl FnOnce(u32, u8, &str, f64) -> std::result::Result<(), String>,
    ) -> ToolFeedback {
        let now_ns = read_clock(&self.clock);
        let (addr, size_bytes, type_name, _fence) = {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                req.request_id,
                req.requester.clone(),
                "tool.step",
                Arc::clone(&req.reason),
                now_ns,
            );
            if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
                let r = Arc::clone(reason);
                return finish_tool(&mut state, rec, ToolOutcome::RecoveryRequired { reason: r });
            }
            if state.in_flight_io {
                let phase = state.phase.clone();
                return finish_tool(&mut state, rec, ToolOutcome::Busy { phase });
            }
            let current_stamp = state.stamp;
            let current_target = state.target.clone();
            let (addr, size_bytes, type_name) = match validate_active_step(
                state.active_tool.as_ref(),
                &state.phase,
                &req,
                current_stamp,
                &current_target,
                now_ns,
            ) {
                Ok(triple) => triple,
                Err(outcome) => return finish_tool(&mut state, rec, outcome),
            };
            if let Some(active) = state.active_tool.as_mut() {
                active.mutations_started = active.mutations_started.saturating_add(1);
            }
            (
                addr,
                size_bytes,
                type_name,
                IoFenceGuard::enter(&self.state, &mut state),
            )
        };

        let write_result = driver_write(addr, size_bytes, type_name.as_ref(), req.value);

        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            req.request_id,
            req.requester,
            "tool.step",
            req.reason,
            done_ns,
        );
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let r = Arc::clone(reason);
            return finish_tool(&mut state, rec, ToolOutcome::RecoveryRequired { reason: r });
        }
        match write_result {
            Ok(()) => {
                let Some(active) = state.active_tool.as_mut().filter(|a| a.op_id == req.op_id)
                else {
                    let cause: Arc<str> =
                        "tool transaction disappeared before write completion".into();
                    state.latch_recovery(Arc::clone(&cause));
                    return finish_tool(
                        &mut state,
                        rec,
                        ToolOutcome::RecoveryRequired { reason: cause },
                    );
                };
                active.steps_executed = active.steps_executed.saturating_add(1);
                active.last_write_ns = Some(done_ns);
                let step_index = active.steps_executed;
                let symbol = Arc::clone(&active.symbol);
                state.invalidate_ram_cache_span(addr, size_bytes);
                state.record_published(symbol, req.value, done_ns);
                finish_tool(
                    &mut state,
                    rec,
                    ToolOutcome::StepCommitted {
                        op_id: req.op_id,
                        step_index,
                        value: req.value,
                    },
                )
            }
            Err(err) => {
                let cause: Arc<str> =
                    format!("tool step write outcome uncertain (no auto-retry): {err}").into();
                state.latch_recovery(Arc::clone(&cause));
                finish_tool(
                    &mut state,
                    rec,
                    ToolOutcome::RecoveryRequired { reason: cause },
                )
            }
        }
    }

    /// Out-of-band cancellation path for an active Tool transaction.
    pub fn cancel_tool_transaction(
        &self,
        request_id: RequestId,
        actor: Requester,
        op_id: OperationId,
        reason: impl Into<Arc<str>>,
    ) -> ToolFeedback {
        let now_ns = read_clock(&self.clock);
        let reason: Arc<str> = reason.into();
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            request_id,
            actor.clone(),
            "tool.cancel",
            Arc::clone(&reason),
            now_ns,
        );
        if let BrokerPhase::RecoveryRequired { reason: cause } = &state.phase {
            let r = Arc::clone(cause);
            return finish_tool(&mut state, rec, ToolOutcome::RecoveryRequired { reason: r });
        }
        let authorized = state.owner.as_ref() == Some(&actor)
            || state
                .active_tool
                .as_ref()
                .is_some_and(|a| a.op_id == op_id && a.requester == actor);
        if !authorized {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::NotController,
                    "only the primary controller or tool transaction requester may cancel",
                ),
            );
        }
        let Some(active) = state.active_tool.as_mut().filter(|a| a.op_id == op_id) else {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(
                    DenyCode::StaleOperation,
                    "tool transaction is not currently active",
                ),
            );
        };
        active.cancelled = true;
        active.cancel_reason = Some(reason);
        let steps_executed = active.steps_executed;
        let mutations_started = active.mutations_started;
        finish_tool(
            &mut state,
            rec,
            ToolOutcome::Cancelled {
                op_id,
                steps_executed,
                mutations_started,
                already_started_actions_not_undone: mutations_started > 0,
            },
        )
    }

    /// Cleanly exit an active Tool transaction, optionally restoring `safe_restore_value`.
    pub fn finish_tool_transaction(
        &self,
        request_id: RequestId,
        actor: Requester,
        op_id: OperationId,
        restore_safe_value: bool,
        driver_write: impl FnOnce(u32, u8, &str, f64) -> std::result::Result<(), String>,
    ) -> ToolFeedback {
        let now_ns = read_clock(&self.clock);
        let restore_plan = {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                request_id,
                actor.clone(),
                "tool.finish",
                "finish controlled tool transaction",
                now_ns,
            );
            if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
                let r = Arc::clone(reason);
                return finish_tool(&mut state, rec, ToolOutcome::RecoveryRequired { reason: r });
            }
            if state.in_flight_io {
                let phase = state.phase.clone();
                return finish_tool(&mut state, rec, ToolOutcome::Busy { phase });
            }
            let Some(active) = state.active_tool.as_ref().filter(|a| a.op_id == op_id) else {
                return finish_tool(
                    &mut state,
                    rec,
                    tool_denied(
                        DenyCode::StaleOperation,
                        "no matching active tool transaction",
                    ),
                );
            };
            let allowed = state.owner.as_ref() == Some(&actor)
                || active.requester == actor
                || active.approved_by == actor;
            if !allowed {
                return finish_tool(
                    &mut state,
                    rec,
                    tool_denied(
                        DenyCode::NotController,
                        "caller is not permitted to close this tool transaction",
                    ),
                );
            }
            let restore_target = restore_safe_value
                .then_some(active.safe_restore_value)
                .flatten()
                .map(|val| {
                    (
                        active.fixed_ram_addr,
                        active.size_bytes,
                        Arc::clone(&active.type_name),
                        val,
                    )
                });
            restore_target.map(|(addr, sz, ty, val)| {
                let fence = IoFenceGuard::enter(&self.state, &mut state);
                (addr, sz, ty, val, fence)
            })
        };

        // Keep `_fence` alive until after `state` is re-locked and `active_tool`
        // is cleared so no concurrent `execute_tool_step` can slip in between.
        let (restored_safe_value, _finish_fence) = match restore_plan {
            Some((addr, size_bytes, type_name, val, fence)) => {
                if let Err(err) = driver_write(addr, size_bytes, type_name.as_ref(), val) {
                    let done_ns = read_clock(&self.clock);
                    let mut state = lock_or_fail_closed(&self.state);
                    let rec = FinishRecord::new(
                        request_id,
                        actor,
                        "tool.finish",
                        "safe restore write failed",
                        done_ns,
                    );
                    let cause: Arc<str> =
                        format!("tool safe-restore write outcome uncertain (no auto-retry): {err}")
                            .into();
                    state.latch_recovery(Arc::clone(&cause));
                    return finish_tool(
                        &mut state,
                        rec,
                        ToolOutcome::RecoveryRequired { reason: cause },
                    );
                }
                (Some((addr, size_bytes, val)), Some(fence))
            }
            None => (None, None),
        };

        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            request_id,
            actor,
            "tool.finish",
            "tool transaction completed",
            done_ns,
        );
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let r = Arc::clone(reason);
            return finish_tool(&mut state, rec, ToolOutcome::RecoveryRequired { reason: r });
        }
        let steps_executed = state.active_tool.take().map_or(0, |active| {
            if let Some((addr, size_bytes, val)) = restored_safe_value {
                state.invalidate_ram_cache_span(addr, size_bytes);
                state.record_published(active.symbol, val, done_ns);
            }
            active.steps_executed
        });
        state.phase = BrokerPhase::Idle;
        state.sweep_expired(done_ns);
        let restored_val = restored_safe_value.map(|(_, _, v)| v);
        let fb = finish_tool(
            &mut state,
            rec,
            ToolOutcome::TransactionFinished {
                op_id,
                steps_executed,
                restored_safe_value: restored_val,
            },
        );
        drop(state);
        drop(_finish_fence);
        fb
    }

    /// Handle unexpected tool process exit / crash / EOF (`DOC-42` A3 invariant).
    pub fn on_tool_process_exit(
        &self,
        request_id: RequestId,
        op_id: OperationId,
        exit_detail: impl Into<Arc<str>>,
    ) -> ToolFeedback {
        let now_ns = read_clock(&self.clock);
        let exit_detail: Arc<str> = exit_detail.into();
        let mut state = lock_or_fail_closed(&self.state);
        let requester = state.active_tool.as_ref().map_or_else(
            || Requester::new("tool-host", ClientRole::Cli),
            |a| a.requester.clone(),
        );
        let rec = FinishRecord::new(
            request_id,
            requester,
            "tool.process_exit",
            Arc::clone(&exit_detail),
            now_ns,
        );
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let r = Arc::clone(reason);
            return finish_tool(&mut state, rec, ToolOutcome::RecoveryRequired { reason: r });
        }
        let Some(active) = state.active_tool.as_ref().filter(|a| a.op_id == op_id) else {
            return finish_tool(
                &mut state,
                rec,
                tool_denied(DenyCode::StaleOperation, "tool transaction is not active"),
            );
        };
        if active.mutations_started == 0 && !state.in_flight_io {
            state.active_tool = None;
            state.phase = BrokerPhase::Idle;
            return finish_tool(
                &mut state,
                rec,
                ToolOutcome::ProcessExitClean {
                    op_id,
                    reason: exit_detail,
                },
            );
        }
        let cause: Arc<str> = format!(
            "tool process exited mid-transaction after {} mutation(s) ({exit_detail}); \
             process exit is not target recovery",
            active.mutations_started
        )
        .into();
        state.latch_recovery(Arc::clone(&cause));
        finish_tool(
            &mut state,
            rec,
            ToolOutcome::RecoveryRequired { reason: cause },
        )
    }
}
