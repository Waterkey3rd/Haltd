//! Internal mutable state and panic-safe I/O fence for [`super::ControlBroker`].

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

const MAX_AUDIT_ENTRIES: usize = 2048;
const MAX_SYNC_NOTIFICATIONS: usize = 256;
const MAX_RAM_CACHE_ENTRIES: usize = 256;
const MAX_RATE_LIMIT_CLIENTS: usize = 64;

use haltd_contracts::{Clock, SessionStamp};

use super::policy::{denied, feedback};
use super::tool_types::{ActiveToolTransaction, PendingToolApproval, ToolApprovalId};
use super::types::{
    ApprovalId, AuditEntry, BrokerPhase, ControlFeedback, DenyCode, FeedbackOutcome, GrantId,
    ParamGrant, PendingApproval, PublishedValue, RamRange, ReadBudget, RequestId, Requester,
    StaleReadSnapshot, SyncNotification, TargetIdentity,
};

#[derive(Debug, Clone)]
pub(super) struct CachedRamEntry {
    pub bytes: Vec<u8>,
    pub captured_at_ns: i64,
}

pub(super) struct BrokerState {
    pub stamp: SessionStamp,
    pub owner: Option<Requester>,
    pub target: TargetIdentity,
    pub phase: BrokerPhase,
    pub in_flight_io: bool,
    pub ram_ranges: Vec<RamRange>,
    pub read_budget: ReadBudget,
    pub next_grant_id: u64,
    pub next_approval_id: u64,
    pub next_tool_approval_id: u64,
    pub next_op_sequence: u64,
    pub next_audit_seq: u64,
    pub grants: BTreeMap<GrantId, ParamGrant>,
    pub approvals: BTreeMap<ApprovalId, PendingApproval>,
    pub tool_approvals: BTreeMap<ToolApprovalId, PendingToolApproval>,
    pub active_tool: Option<ActiveToolTransaction>,
    pub published: BTreeMap<Arc<str>, PublishedValue>,
    pub ram_cache: BTreeMap<u32, CachedRamEntry>,
    pub last_ram_read_ns: BTreeMap<Arc<str>, i64>,
    pub sync_notifications: VecDeque<SyncNotification>,
    pub audit: VecDeque<AuditEntry>,
}

impl BrokerState {
    pub(super) fn new(
        stamp: SessionStamp,
        target: TargetIdentity,
        ram_ranges: Vec<RamRange>,
        read_budget: ReadBudget,
    ) -> Self {
        Self {
            stamp,
            owner: None,
            target,
            phase: BrokerPhase::Idle,
            in_flight_io: false,
            ram_ranges,
            read_budget,
            next_grant_id: 1,
            next_approval_id: 1,
            next_tool_approval_id: 1,
            next_op_sequence: 1,
            next_audit_seq: 1,
            grants: BTreeMap::new(),
            approvals: BTreeMap::new(),
            tool_approvals: BTreeMap::new(),
            active_tool: None,
            published: BTreeMap::new(),
            ram_cache: BTreeMap::new(),
            last_ram_read_ns: BTreeMap::new(),
            sync_notifications: VecDeque::new(),
            audit: VecDeque::new(),
        }
    }

    pub(super) fn stale_ram_snapshot(
        &self,
        addr: u32,
        len: usize,
        now_ns: i64,
    ) -> Option<StaleReadSnapshot> {
        let (&base, entry) = self.ram_cache.range(..=addr).next_back()?;
        let offset = (addr - base) as usize;
        Some(StaleReadSnapshot {
            addr,
            bytes: entry.bytes.get(offset..offset.checked_add(len)?)?.to_vec(),
            captured_at_ns: entry.captured_at_ns,
            age_ns: now_ns.saturating_sub(entry.captured_at_ns).max(0),
        })
    }

    pub(super) fn revoke_delegations(&mut self) {
        self.grants.clear();
        self.approvals.clear();
        self.tool_approvals.clear();
        self.active_tool = None;
    }

    pub(super) fn advance_generation(&mut self) {
        if self.stamp.generation.advance().is_err() {
            self.latch_recovery("session generation space exhausted");
        }
    }

    /// Fail closed: keep the first recovery cause, drop active ownership and
    /// delegations, clear cached RAM bytes, and advance generation so late
    /// completions cannot overwrite future state.
    pub(super) fn latch_recovery(&mut self, reason: impl Into<Arc<str>>) {
        let already = matches!(self.phase, BrokerPhase::RecoveryRequired { .. });
        self.revoke_delegations();
        self.ram_cache.clear();
        self.owner = None;
        if !already {
            let _ = self.stamp.generation.advance();
            self.phase = BrokerPhase::RecoveryRequired {
                reason: reason.into(),
            };
        }
    }

    pub(super) fn require_owner(&self, actor: &Requester) -> Result<(), FeedbackOutcome> {
        match &self.owner {
            Some(owner) if owner == actor => Ok(()),
            Some(_) => Err(denied(
                DenyCode::NotController,
                "only the active primary controller may perform this action",
            )),
            None => Err(denied(
                DenyCode::NoController,
                "no primary controller currently owns this session",
            )),
        }
    }

    pub(super) fn record_published(&mut self, symbol: Arc<str>, value: f64, captured_at_ns: i64) {
        let firmware_digest = Arc::clone(&self.target.firmware_digest);
        self.published.insert(
            symbol,
            PublishedValue {
                stamp: self.stamp,
                value,
                captured_at_ns,
                firmware_digest,
            },
        );
    }

    pub(super) fn invalidate_ram_cache_span(&mut self, addr: u32, size_bytes: impl Into<u64>) {
        let lo = u64::from(addr);
        let hi = lo + size_bytes.into();
        let last = u32::try_from(hi.saturating_sub(1)).unwrap_or(u32::MAX);
        while let Some((&base, entry)) = self.ram_cache.range(..=last).next_back() {
            if u64::from(base) + entry.bytes.len() as u64 <= lo {
                break;
            }
            self.ram_cache.remove(&base);
        }
    }

    pub(super) fn insert_ram_cache(&mut self, addr: u32, len: usize, entry: CachedRamEntry) {
        // Non-overlapping blocks make containment a single predecessor lookup.
        if let Some(old) = self.ram_cache.get_mut(&addr) {
            if old.bytes.len() == len {
                *old = entry;
                return;
            }
        }
        self.invalidate_ram_cache_span(addr, len as u64);
        if self.ram_cache.len() >= MAX_RAM_CACHE_ENTRIES {
            if let Some(oldest_key) = self
                .ram_cache
                .iter()
                .min_by_key(|(_, v)| v.captured_at_ns)
                .map(|(k, _)| *k)
            {
                self.ram_cache.remove(&oldest_key);
            }
        }
        self.ram_cache.insert(addr, entry);
    }

    pub(super) fn record_ram_read_client(&mut self, client_id: Arc<str>, now_ns: i64) {
        if self.last_ram_read_ns.len() >= MAX_RATE_LIMIT_CLIENTS
            && !self.last_ram_read_ns.contains_key(&client_id)
        {
            if let Some(oldest) = self
                .last_ram_read_ns
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| Arc::clone(k))
            {
                self.last_ram_read_ns.remove(&oldest);
            }
        }
        self.last_ram_read_ns.insert(client_id, now_ns);
    }

    pub(super) fn sweep_expired(&mut self, now_ns: i64) {
        self.grants.retain(|_, g| g.expires_at_ns >= now_ns);
        self.approvals.retain(|_, a| a.expires_at_ns >= now_ns);
        self.tool_approvals.retain(|_, a| a.expires_at_ns >= now_ns);
    }

    pub(super) fn record_sync(
        &mut self,
        request_id: RequestId,
        approval_id: Option<ApprovalId>,
        intent: super::types::ControlIntentKind,
        requester: Requester,
        approved_by: Requester,
        at_ns: i64,
    ) {
        let stamp = self.stamp;
        let firmware_digest = Arc::clone(&self.target.firmware_digest);
        if self.sync_notifications.len() >= MAX_SYNC_NOTIFICATIONS {
            self.sync_notifications.pop_front();
        }
        self.sync_notifications.push_back(SyncNotification {
            request_id,
            approval_id,
            stamp,
            firmware_digest,
            intent,
            requester,
            approved_by,
            at_ns,
        });
    }

    pub(super) fn finish(
        &mut self,
        rec: FinishRecord,
        outcome: FeedbackOutcome,
    ) -> ControlFeedback {
        if self.audit.len() >= MAX_AUDIT_ENTRIES {
            self.audit.pop_front();
        }
        let seq = self.next_audit_seq;
        self.next_audit_seq += 1;
        let audit_outcome = scrub_audit_outcome(&outcome);
        self.audit.push_back(AuditEntry {
            seq,
            request_id: rec.request_id,
            requester: rec.requester.clone(),
            stamp: self.stamp,
            firmware_digest: Arc::clone(&self.target.firmware_digest),
            operation: Arc::from(rec.operation),
            reason: rec.reason,
            at_ns: rec.now_ns,
            outcome: audit_outcome,
        });
        feedback(
            rec.request_id,
            rec.requester,
            self.stamp,
            &self.target.firmware_digest,
            rec.now_ns,
            rec.handoff_occurred,
            outcome,
        )
    }
}

/// Keep audit ring memory bounded: drop raw RAM byte buffers from archived audit
/// entries while preserving operation metadata, addresses, origins, and codes.
fn scrub_audit_outcome(outcome: &FeedbackOutcome) -> FeedbackOutcome {
    match outcome {
        FeedbackOutcome::RamRead {
            addr,
            origin,
            captured_at_ns,
            age_ns,
            stale,
            ..
        } => FeedbackOutcome::RamRead {
            addr: *addr,
            bytes: Vec::new(),
            origin: *origin,
            captured_at_ns: *captured_at_ns,
            age_ns: *age_ns,
            stale: *stale,
        },
        FeedbackOutcome::Busy {
            phase,
            queued,
            stale_read,
        } => FeedbackOutcome::Busy {
            phase: phase.clone(),
            queued: *queued,
            stale_read: stale_read.as_ref().map(|s| StaleReadSnapshot {
                addr: s.addr,
                bytes: Vec::new(),
                captured_at_ns: s.captured_at_ns,
                age_ns: s.age_ns,
            }),
        },
        FeedbackOutcome::RecoveryRequired { reason, stale_read } => {
            FeedbackOutcome::RecoveryRequired {
                reason: Arc::clone(reason),
                stale_read: stale_read.as_ref().map(|s| StaleReadSnapshot {
                    addr: s.addr,
                    bytes: Vec::new(),
                    captured_at_ns: s.captured_at_ns,
                    age_ns: s.age_ns,
                }),
            }
        }
        other => other.clone(),
    }
}

pub(super) struct FinishRecord {
    pub request_id: RequestId,
    pub requester: Requester,
    pub operation: &'static str,
    pub reason: Arc<str>,
    pub now_ns: i64,
    pub handoff_occurred: bool,
}

impl FinishRecord {
    pub(super) fn new(
        request_id: RequestId,
        requester: Requester,
        operation: &'static str,
        reason: impl Into<Arc<str>>,
        now_ns: i64,
    ) -> Self {
        Self {
            request_id,
            requester,
            operation,
            reason: reason.into(),
            now_ns,
            handoff_occurred: false,
        }
    }

    pub(super) fn with_handoff(mut self) -> Self {
        self.handoff_occurred = true;
        self
    }
}

pub(super) fn lock_or_fail_closed(state: &Mutex<BrokerState>) -> MutexGuard<'_, BrokerState> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            guard.latch_recovery("broker state lock poisoned");
            guard
        }
    }
}

pub(super) fn read_clock(clock: &Arc<dyn Clock>) -> i64 {
    clock.now_ns()
}

/// Keep this guard alive through committing the result: otherwise a new
/// generation could be admitted between driver return and cache publication.
/// Ensures `in_flight_io` is cleared even if a driver callback panics, and
/// latches fail-closed recovery on panic so uncertain hardware state cannot be
/// reused.
pub(super) struct IoFenceGuard<'a> {
    state: &'a Mutex<BrokerState>,
}

impl<'a> IoFenceGuard<'a> {
    pub(super) fn enter(state: &'a Mutex<BrokerState>, guard: &mut BrokerState) -> Self {
        guard.in_flight_io = true;
        Self { state }
    }
}

impl Drop for IoFenceGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock_or_fail_closed(self.state);
        guard.in_flight_io = false;
        if std::thread::panicking() {
            guard.latch_recovery("broker driver callback panicked");
        }
    }
}
