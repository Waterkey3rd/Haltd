//! Unified single-authority control broker for DAP, CLI, WebUI, and Agent.
//!
//! One broker arbitrates every read, parameter write, run-control intent,
//! exclusive transaction, and out-of-band cancel for a session. It never hands
//! raw probe handles to callers, never lets `Agent` inherit IDE identity, and
//! never queues conflicting mutations for delayed post-recovery replay.

mod control;
mod params;
mod policy;
mod reads;
mod state;
mod tool;
mod tool_types;
mod types;

use std::sync::{Arc, Mutex};

use haltd_contracts::{Clock, SessionId, SessionStamp, SystemClock};

use crate::compat::OperationId;
use crate::{Result, SessionError};

use self::policy::{can_claim_vacant, can_receive_handoff, denied, phase_blocks_mutation};
use self::state::{lock_or_fail_closed, read_clock, BrokerState, FinishRecord};

pub use self::reads::{RamBatch, RamReadSession};
pub use self::tool::{
    ActiveToolSummary, PendingToolApproval, ToolApprovalId, ToolFeedback, ToolOutcome,
    ToolStepRequest, ToolTransactionRequest,
};
pub use self::types::{
    AdmittedParamWrite, ApprovalDecision, ApprovalId, AuditEntry, BrokerPhase, ClientRole,
    ControlFeedback, ControlIntentKind, ControlIntentRequest, DenyCode, FeedbackOutcome, GrantId,
    ParamGrant, ParamGrantSpec, ParamPlaceSpec, ParamWriteRequest, PendingApproval, PublishedValue,
    RamRange, RamReadRequest, ReadBudget, ReadOrigin, RequestId, Requester, StaleReadSnapshot,
    SyncNotification, TargetIdentity, UnprotectedEntry,
};

/// Single-authority arbitration state machine for one target session.
pub struct ControlBroker {
    clock: Arc<dyn Clock>,
    state: Mutex<BrokerState>,
}

impl ControlBroker {
    pub fn new(
        target: TargetIdentity,
        ram_ranges: Vec<RamRange>,
        read_budget: ReadBudget,
    ) -> Result<Self> {
        Self::with_clock(
            target,
            ram_ranges,
            read_budget,
            Arc::new(SystemClock::default()),
        )
    }

    pub fn with_clock(
        target: TargetIdentity,
        ram_ranges: Vec<RamRange>,
        read_budget: ReadBudget,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        let id = SessionId::generate().map_err(SessionError::CreateId)?;
        Ok(Self {
            clock,
            state: Mutex::new(BrokerState::new(
                SessionStamp::initial(id),
                target,
                ram_ranges,
                read_budget,
            )),
        })
    }

    pub fn stamp(&self) -> SessionStamp {
        lock_or_fail_closed(&self.state).stamp
    }

    pub fn owner(&self) -> Option<Requester> {
        lock_or_fail_closed(&self.state).owner.clone()
    }

    pub fn phase(&self) -> BrokerPhase {
        lock_or_fail_closed(&self.state).phase.clone()
    }

    pub fn target(&self) -> TargetIdentity {
        lock_or_fail_closed(&self.state).target.clone()
    }

    pub fn ram_ranges(&self) -> Vec<RamRange> {
        lock_or_fail_closed(&self.state).ram_ranges.clone()
    }

    /// Bind or refresh the verified hardware target identity and approved plain-RAM
    /// bounds when a session attaches or rebinds.
    ///
    /// If the target device or firmware digest changes, all prior grants, pending
    /// approvals, and cached RAM snapshots are immediately invalidated.
    pub fn bind_target(&self, target: TargetIdentity, ram_ranges: Vec<RamRange>) {
        // If a transient ad-hoc RAM read is in flight while Idle, wait briefly
        // for it to release the I/O fence instead of silently dropping rebind.
        for _ in 0..100 {
            let mut state = lock_or_fail_closed(&self.state);
            if !matches!(state.phase, BrokerPhase::Idle) {
                return;
            }
            if !state.in_flight_io {
                if state.target != target {
                    state.revoke_delegations();
                    state.ram_cache.clear();
                    state.target = target;
                }
                if !ram_ranges.is_empty() {
                    state.ram_ranges = ram_ranges;
                }
                return;
            }
            drop(state);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub fn active_grants(&self) -> Vec<ParamGrant> {
        let now = read_clock(&self.clock);
        lock_or_fail_closed(&self.state)
            .grants
            .values()
            .filter(|g| g.expires_at_ns >= now)
            .cloned()
            .collect()
    }

    pub fn pending_approvals(&self) -> Vec<PendingApproval> {
        let now = read_clock(&self.clock);
        lock_or_fail_closed(&self.state)
            .approvals
            .values()
            .filter(|a| a.expires_at_ns >= now)
            .cloned()
            .collect()
    }

    pub fn audit_log(&self) -> Vec<AuditEntry> {
        lock_or_fail_closed(&self.state)
            .audit
            .iter()
            .cloned()
            .collect()
    }

    /// Return bounded control/approval message entries newer than `since_seq`.
    /// When `include_reads` is false, high-frequency `read.*` entries are skipped
    /// so approval and control traffic stays visible in the queue.
    pub fn messages_since(
        &self,
        since_seq: u64,
        limit: usize,
        include_reads: bool,
    ) -> (Vec<AuditEntry>, u64) {
        let state = lock_or_fail_closed(&self.state);
        let latest = state.next_audit_seq.saturating_sub(1);
        let cap = limit.clamp(1, 256);
        let mut items: Vec<_> = if since_seq == 0 {
            state
                .audit
                .iter()
                .rev()
                .filter(|e| include_reads || !e.operation.starts_with("read."))
                .take(cap)
                .cloned()
                .collect()
        } else {
            state
                .audit
                .iter()
                .filter(|e| {
                    e.seq > since_seq && (include_reads || !e.operation.starts_with("read."))
                })
                .take(cap)
                .cloned()
                .collect()
        };
        if since_seq == 0 {
            items.reverse();
        }
        (items, latest)
    }

    pub fn sync_notifications(&self) -> Vec<SyncNotification> {
        lock_or_fail_closed(&self.state)
            .sync_notifications
            .iter()
            .cloned()
            .collect()
    }

    /// Reset a vacant `RecoveryRequired` broker back to `Idle` when a fresh
    /// debug connection arrives after the broken probe/session has been retired.
    /// Advances `generation` and resets `target` to unattached so stale handles
    /// and grants from the failed session can never be reused.
    pub fn reset_vacant_recovery(&self, reason: impl Into<Arc<str>>) -> bool {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        if !matches!(state.phase, BrokerPhase::RecoveryRequired { .. })
            || state.owner.is_some()
            || state.in_flight_io
        {
            return false;
        }
        state.revoke_delegations();
        state.ram_cache.clear();
        state.target = TargetIdentity::new("unattached", "none");
        let _ = state.stamp.generation.advance();
        state.phase = BrokerPhase::Idle;
        let rec = FinishRecord::new(
            RequestId(0),
            Requester::new("dap-recovery", ClientRole::Dap),
            "control.recover_new_session",
            reason,
            now_ns,
        );
        let _ = state.finish(rec, FeedbackOutcome::ControlReleased);
        true
    }

    /// Record a freshly published watch / telemetry value into the read cache.
    pub fn publish_value(&self, symbol: impl Into<Arc<str>>, value: f64) {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        state.record_published(symbol.into(), value, now_ns);
    }

    /// Claim vacant primary debug control.
    ///
    /// `Dap` and explicit `Cli` (when vacant) are allowed; `WebUi` and `Agent`
    /// are denied (`Agent` never inherits IDE identity).
    pub fn claim_control(
        &self,
        request_id: RequestId,
        requester: Requester,
        reason: impl Into<Arc<str>>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            request_id,
            requester.clone(),
            "control.claim",
            reason,
            now_ns,
        );
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return state.finish(rec, blocked);
        }
        if !can_claim_vacant(requester.role) {
            return state.finish(
                rec,
                denied(
                    DenyCode::RoleForbidden,
                    "role is not permitted to acquire primary debug control",
                ),
            );
        }
        match &state.owner {
            None => {
                state.owner = Some(requester);
                state.finish(rec, FeedbackOutcome::ControlClaimed)
            }
            Some(owner) if owner == &requester => {
                state.finish(rec, FeedbackOutcome::ControlClaimed)
            }
            Some(_) => state.finish(
                rec,
                denied(
                    DenyCode::Occupied,
                    "another primary controller currently owns this session",
                ),
            ),
        }
    }

    /// Explicit primary-controller handoff. Advances `generation` and revokes
    /// all prior grants and pending approvals.
    pub fn handoff_control(
        &self,
        request_id: RequestId,
        from: Requester,
        to: Requester,
        reason: impl Into<Arc<str>>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(request_id, from.clone(), "control.handoff", reason, now_ns);
        if let Err(outcome) = state.require_owner(&from) {
            return state.finish(rec, outcome);
        }
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return state.finish(rec, blocked);
        }
        if !can_receive_handoff(to.role) {
            return state.finish(
                rec,
                denied(
                    DenyCode::RoleForbidden,
                    "target role cannot receive primary debug control",
                ),
            );
        }
        state.revoke_delegations();
        state.advance_generation();
        if let BrokerPhase::RecoveryRequired { reason: cause } = &state.phase {
            let outcome = FeedbackOutcome::RecoveryRequired {
                reason: Arc::clone(cause),
                stale_read: None,
            };
            return state.finish(rec, outcome);
        }
        state.owner = Some(to.clone());
        state.finish(
            rec.with_handoff(),
            FeedbackOutcome::ControlHandedOff { new_owner: to },
        )
    }

    /// Relinquish primary control, advancing `generation` and revoking grants.
    pub fn release_control(
        &self,
        request_id: RequestId,
        from: Requester,
        reason: impl Into<Arc<str>>,
    ) -> ControlFeedback {
        self.release_after_cleanup(request_id, from, reason, None)
    }

    /// Retire the final debug operation and its controller in one critical section. No
    /// delegated write may slip between cleanup and revocation on disconnect.
    pub fn release_after_cleanup(
        &self,
        request_id: RequestId,
        from: Requester,
        reason: impl Into<Arc<str>>,
        cleanup: Option<OperationId>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(request_id, from.clone(), "control.release", reason, now_ns);
        if let Err(outcome) = state.require_owner(&from) {
            return state.finish(rec, outcome);
        }
        if let Some(op_id) = cleanup {
            if !matches!(state.phase,
                BrokerPhase::Stepping { op_id: active } | BrokerPhase::Breakpoints { op_id: active }
                    if active == op_id)
            {
                return state.finish(
                    rec,
                    denied(DenyCode::StaleOperation, "not the active cleanup"),
                );
            }
            state.phase = BrokerPhase::Idle;
        }
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return state.finish(rec, blocked);
        }
        state.revoke_delegations();
        state.owner = None;
        state.advance_generation();
        state.finish(rec.with_handoff(), FeedbackOutcome::ControlReleased)
    }

    /// One synchronous DAP operation on the controller thread. The fence
    /// excludes external writes, step/reload and ownership changes during I/O.
    pub fn with_dap_io<T>(&self, owner: &Requester, io: impl FnOnce() -> T) -> Result<T> {
        let _fence = {
            let mut state = lock_or_fail_closed(&self.state);
            if owner.role != ClientRole::Dap {
                return Err(SessionError::NotOwner);
            }
            Self::check_debug_access(&state, owner)?;
            state::IoFenceGuard::enter(&self.state, &mut state)
        };
        Ok(io())
    }

    /// Bind a paired controller RAM edit to a generation and exclude concurrent
    /// broker reads and transitions while its symbol is resolved and written.
    pub fn with_dap_ram_edit<T>(
        &self,
        owner: &Requester,
        stamp: SessionStamp,
        edit: impl FnOnce(Vec<RamRange>) -> T,
    ) -> Result<T> {
        let (_fence, ranges) = {
            let mut state = lock_or_fail_closed(&self.state);
            if owner.role != ClientRole::Dap || state.stamp != stamp {
                return Err(SessionError::NotOwner);
            }
            Self::check_debug_access(&state, owner)?;
            state.ram_cache.clear();
            let ranges = state.ram_ranges.clone();
            (state::IoFenceGuard::enter(&self.state, &mut state), ranges)
        };
        Ok(edit(ranges))
    }

    /// A queued background read must never wait for a controller holding broker state.
    pub fn try_snapshot_io<T>(
        &self,
        owner: &Requester,
        stamp: SessionStamp,
        io: impl FnOnce() -> T,
    ) -> Result<T> {
        let _fence = {
            let mut state = self.state.try_lock().map_err(|_| SessionError::InFlight)?;
            if owner.role != ClientRole::Dap || stamp != state.stamp {
                return Err(SessionError::NotOwner);
            }
            Self::check_debug_access(&state, owner)?;
            state::IoFenceGuard::enter(&self.state, &mut state)
        };
        Ok(io())
    }

    /// Enter an exclusive stepping transaction owned by the primary controller.
    pub fn begin_stepping(&self, owner: &Requester) -> Result<OperationId> {
        self.begin_debug(owner, |op_id| BrokerPhase::Stepping { op_id })
    }

    /// Fence hardware breakpoint changes, including cleanup without an active step.
    pub fn begin_breakpoints(&self, owner: &Requester) -> Result<OperationId> {
        self.begin_debug(owner, |op_id| BrokerPhase::Breakpoints { op_id })
    }

    fn check_debug_access(state: &BrokerState, owner: &Requester) -> Result<()> {
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            return Err(SessionError::RecoveryRequired(Arc::clone(reason)));
        }
        if state.owner.as_ref() != Some(owner) {
            return Err(SessionError::NotOwner);
        }
        if !matches!(state.phase, BrokerPhase::Idle) || state.in_flight_io {
            return Err(SessionError::InFlight);
        }
        Ok(())
    }

    fn begin_debug(
        &self,
        owner: &Requester,
        phase: fn(OperationId) -> BrokerPhase,
    ) -> Result<OperationId> {
        let mut state = lock_or_fail_closed(&self.state);
        Self::check_debug_access(&state, owner)?;
        let op_id = Self::allocate_operation(&mut state)?;
        state.phase = phase(op_id);
        Ok(op_id)
    }

    fn allocate_operation(state: &mut BrokerState) -> Result<OperationId> {
        let seq = state.next_op_sequence;
        state.next_op_sequence = seq.checked_add(1).ok_or(SessionError::Retired)?;
        let op_id = OperationId::new(state.stamp, seq);
        Ok(op_id)
    }

    /// Complete the active stepping transaction and return to `Idle`.
    pub fn end_stepping(&self, owner: &Requester, op_id: OperationId) -> Result<()> {
        self.end_debug(owner, BrokerPhase::Stepping { op_id })
    }

    pub fn end_breakpoints(&self, owner: &Requester, op_id: OperationId) -> Result<()> {
        self.end_debug(owner, BrokerPhase::Breakpoints { op_id })
    }

    fn end_debug(&self, owner: &Requester, expected: BrokerPhase) -> Result<()> {
        let mut state = lock_or_fail_closed(&self.state);
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            return Err(SessionError::RecoveryRequired(Arc::clone(reason)));
        }
        if state.owner.as_ref() != Some(owner) {
            return Err(SessionError::NotOwner);
        }
        if state.phase != expected {
            return Err(SessionError::StaleOperation);
        }
        state.phase = BrokerPhase::Idle;
        Ok(())
    }

    /// Enter exclusive Reload (`flash_blocked = true`), immediately banning new
    /// writes, clearing RAM cache, and revoking all grants and approvals.
    pub fn begin_reload(&self, owner: &Requester) -> Result<OperationId> {
        let mut state = lock_or_fail_closed(&self.state);
        Self::check_debug_access(&state, owner)?;
        let op_id = Self::allocate_operation(&mut state)?;
        state.revoke_delegations();
        state.ram_cache.clear();
        state.phase = BrokerPhase::Reloading {
            op_id,
            flash_blocked: true,
        };
        Ok(op_id)
    }

    /// A failed old operation must not quarantine its replacement.
    pub fn fail_reload(&self, op: OperationId, reason: impl Into<Arc<str>>) -> bool {
        let mut state = lock_or_fail_closed(&self.state);
        if !matches!(state.phase, BrokerPhase::Reloading { op_id, .. } if op_id == op) {
            return false;
        }
        state.latch_recovery(reason);
        true
    }

    /// Complete Reload after successful flash + reset + rebind, updating the
    /// verified target identity and advancing `generation`.
    pub fn complete_reload(
        &self,
        owner: &Requester,
        op: OperationId,
        new_target: TargetIdentity,
        new_ram_ranges: Option<Vec<RamRange>>,
    ) -> Result<SessionStamp> {
        let mut state = lock_or_fail_closed(&self.state);
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            return Err(SessionError::RecoveryRequired(Arc::clone(reason)));
        }
        if state.owner.as_ref() != Some(owner) {
            return Err(SessionError::NotOwner);
        }
        if !matches!(state.phase, BrokerPhase::Reloading { op_id, .. } if op_id == op)
            || state.in_flight_io
        {
            return Err(SessionError::StaleOperation);
        }
        if !state.target.same_device(&new_target)
            || new_target.device.trim().is_empty()
            || matches!(new_target.firmware_digest.trim(), "" | "none")
        {
            let reason: Arc<str> = "reload device or firmware identity mismatch".into();
            state.latch_recovery(Arc::clone(&reason));
            return Err(SessionError::RecoveryRequired(reason));
        }
        state.revoke_delegations();
        state.ram_cache.clear();
        state.target = new_target;
        if let Some(ranges) = new_ram_ranges {
            state.ram_ranges = ranges;
        }
        state.advance_generation();
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            return Err(SessionError::RecoveryRequired(Arc::clone(reason)));
        }
        state.phase = BrokerPhase::Idle;
        Ok(state.stamp)
    }

    /// Fail closed on link loss, reload failure, or uncertain target identity.
    /// Return true only for the first report of this loss, so callers can
    /// record one capture gap even when both the poller and sampler noticed.
    pub fn transport_lost(&self, reason: impl Into<Arc<str>>) -> bool {
        let mut state = lock_or_fail_closed(&self.state);
        let first = !matches!(state.phase, BrokerPhase::RecoveryRequired { .. });
        state.latch_recovery(reason);
        first
    }

    /// Leave `RecoveryRequired` only after explicit identity re-verification
    /// by an eligible primary controller (`Dap` or `Cli`).
    pub fn complete_recovery(
        &self,
        request_id: RequestId,
        verifier: Requester,
        expected: SessionStamp,
        verified_target: TargetIdentity,
        reason: impl Into<Arc<str>>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            request_id,
            verifier.clone(),
            "control.recover",
            reason,
            now_ns,
        );
        if !can_claim_vacant(verifier.role) {
            return state.finish(
                rec,
                denied(
                    DenyCode::RoleForbidden,
                    "role is not permitted to re-verify and recover the session",
                ),
            );
        }
        if verified_target.device.trim().is_empty()
            || matches!(verified_target.firmware_digest.trim(), "" | "none")
            || state.target != verified_target
        {
            return state.finish(
                rec,
                denied(
                    DenyCode::InvalidRequest,
                    "recovery must verify the original device, UID and firmware digest",
                ),
            );
        }
        if !matches!(state.phase, BrokerPhase::RecoveryRequired { .. })
            || state.in_flight_io
            || expected != state.stamp
        {
            return state.finish(
                rec,
                denied(
                    DenyCode::StaleOperation,
                    "session is not awaiting recovery or an I/O call is still running",
                ),
            );
        }
        state.revoke_delegations();
        state.ram_cache.clear();
        if state.stamp.generation.advance().is_err() {
            return state.finish(
                rec,
                denied(DenyCode::StaleGeneration, "session generation exhausted"),
            );
        }
        state.owner = Some(verifier);
        state.phase = BrokerPhase::Idle;
        state.finish(rec.with_handoff(), FeedbackOutcome::ControlClaimed)
    }
}
