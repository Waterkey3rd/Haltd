//! Domain types for the unified single-authority [`super::ControlBroker`].
//!
//! These types model requester roles, operation phases, explicit parameter
//! write grants (never raw address whitelists), per-request control approvals,
//! read freshness, and structured feedback / audit records.

use std::sync::Arc;

use haltd_contracts::SessionStamp;

use crate::compat::OperationId;

/// Logical client role. Roles are distinct capabilities, not extra probe handles.
///
/// `Agent` never inherits IDE (`Dap`) identity and cannot acquire primary control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientRole {
    Dap,
    WebUi,
    Cli,
    Agent,
}

impl ClientRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dap => "dap",
            Self::WebUi => "webui",
            Self::Cli => "cli",
            Self::Agent => "agent",
        }
    }
}

/// Authenticated requester identity attached to every broker operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Requester {
    pub id: Arc<str>,
    pub role: ClientRole,
}

impl Requester {
    pub fn new(id: impl Into<Arc<str>>, role: ClientRole) -> Self {
        Self {
            id: id.into(),
            role,
        }
    }
}

/// Caller-supplied correlation ID preserved on every feedback and audit record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub u64);

/// Opaque identifier of an approved parameter write grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GrantId(pub u64);

/// Opaque identifier of a pending primary-controller approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ApprovalId(pub u64);

/// Verified hardware target identity bound to grants and feedback projections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetIdentity {
    pub(crate) uid: Option<[u8; 12]>,
    pub device: Arc<str>,
    pub firmware_digest: Arc<str>,
}

impl TargetIdentity {
    /// Private physical binding; never serialized in status or grant feedback.
    pub fn with_uid(mut self, uid: Option<[u8; 12]>) -> Self {
        self.uid = uid;
        self
    }

    pub(super) fn same_device(&self, other: &Self) -> bool {
        self.device == other.device && self.uid == other.uid
    }

    pub fn new(device: impl Into<Arc<str>>, firmware_digest: impl Into<Arc<str>>) -> Self {
        Self {
            uid: None,
            device: device.into(),
            firmware_digest: firmware_digest.into(),
        }
    }
}

/// Exclusive transaction phase enforced by the broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerPhase {
    Idle,
    Stepping {
        op_id: OperationId,
    },
    /// Placing or removing comparators, including DAP teardown. Not cancellable.
    Breakpoints {
        op_id: OperationId,
    },
    Reloading {
        op_id: OperationId,
        flash_blocked: bool,
    },
    /// Exclusive official controlled Tool transaction (M4/P1-02).
    ToolTransaction {
        op_id: OperationId,
    },
    RecoveryRequired {
        reason: Arc<str>,
    },
}

impl BrokerPhase {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Stepping { .. } => "stepping",
            Self::Breakpoints { .. } => "breakpoints",
            Self::Reloading { .. } => "reloading",
            Self::ToolTransaction { .. } => "tool_transaction",
            Self::RecoveryRequired { .. } => "recovery_required",
        }
    }
}

/// Half-open approved plain-RAM range `[start, start + len)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamRange {
    pub start: u32,
    pub len: u32,
}

impl RamRange {
    pub fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    pub fn contains_span(&self, addr: u32, len: usize) -> bool {
        if len == 0 || self.len == 0 {
            return false;
        }
        let range_start = u64::from(self.start);
        let range_end = range_start + u64::from(self.len);
        let req_start = u64::from(addr);
        let Some(req_end) = req_start.checked_add(len as u64) else {
            return false;
        };
        req_start >= range_start && req_end <= range_end && req_end <= (1u64 << 32)
    }
}

/// Bounded budget for low-priority ad-hoc RAM reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBudget {
    pub max_bytes: usize,
    pub min_interval_ns: u64,
    pub cache_fresh_ns: u64,
}

impl Default for ReadBudget {
    fn default() -> Self {
        Self {
            max_bytes: 256,
            min_interval_ns: 20_000_000, // 20 ms (50 Hz max per requester)
            cache_fresh_ns: 50_000_000,  // 50 ms cache freshness window
        }
    }
}

/// Placement descriptor validated when creating a parameter grant.
///
/// Only [`Self::FixedPlainRam`] is accepted; raw addresses, bitfields, dynamic
/// pointers, and MMIO regions are explicitly rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamPlaceSpec {
    FixedPlainRam {
        addr: u32,
        size_bytes: u8,
    },
    RawHexAddress {
        addr: u32,
        size_bytes: u8,
    },
    Bitfield {
        addr: u32,
        bit_offset: u8,
        bit_size: u8,
    },
    DynamicPointer {
        expr_addr: u32,
    },
    Mmio {
        addr: u32,
        size_bytes: u8,
    },
}

/// Input specification for granting bounded parameter-tuning authority.
#[derive(Debug, Clone)]
pub struct ParamGrantSpec {
    pub grantee: Requester,
    pub symbol: Arc<str>,
    pub type_name: Arc<str>,
    pub place: ParamPlaceSpec,
    pub min_value: f64,
    pub max_value: f64,
    pub min_interval_ns: u64,
    pub ttl_ns: u64,
    pub initial_value: Option<f64>,
}

/// Active parameter-write authorization bound to identity, firmware, and bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamGrant {
    pub grant_id: GrantId,
    pub grantee: Requester,
    pub stamp: SessionStamp,
    pub target: TargetIdentity,
    pub symbol: Arc<str>,
    pub type_name: Arc<str>,
    pub fixed_ram_addr: u32,
    pub size_bytes: u8,
    pub min_value: f64,
    pub max_value: f64,
    pub min_interval_ns: u64,
    pub expires_at_ns: i64,
    pub version: u64,
    pub(super) last_write_ns: Option<i64>,
}

/// Request to write one approved parameter.
#[derive(Debug, Clone)]
pub struct ParamWriteRequest {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub grant_id: GrantId,
    pub value: f64,
    pub expected_version: u64,
    pub reason: Arc<str>,
}

/// Result of admission validation before hardware execution.
///
/// Passing this into [`super::ControlBroker::execute_admitted_param_write`]
/// triggers a second pre-execution re-check of phase, generation, firmware
/// digest, TTL, rate limit, value range, and optimistic version.
#[derive(Debug, Clone)]
pub struct AdmittedParamWrite {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub firmware_digest: Arc<str>,
    pub grant_id: GrantId,
    pub symbol: Arc<str>,
    pub type_name: Arc<str>,
    pub fixed_ram_addr: u32,
    pub size_bytes: u8,
    pub value: f64,
    pub expected_version: u64,
    pub reason: Arc<str>,
}

/// Request for a bounded, cache-first ad-hoc plain-RAM read.
#[derive(Debug, Clone)]
pub struct RamReadRequest {
    pub request_id: RequestId,
    pub requester: Requester,
    pub addr: u32,
    pub len: usize,
    pub prefer_cache: bool,
    pub reason: Arc<str>,
}

/// Published telemetry / watch value stored by the session.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishedValue {
    pub stamp: SessionStamp,
    pub value: f64,
    pub captured_at_ns: i64,
    pub firmware_digest: Arc<str>,
}

/// Source of a read result so UI/CLI always distinguishes cache vs live probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOrigin {
    PublishedCache,
    RamCache,
    LiveRam,
}

impl ReadOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PublishedCache => "published_cache",
            Self::RamCache => "ram_cache",
            Self::LiveRam => "live_ram",
        }
    }
}

/// Timed stale RAM snapshot returned alongside `Busy` or `RecoveryRequired`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleReadSnapshot {
    pub addr: u32,
    pub bytes: Vec<u8>,
    pub captured_at_ns: i64,
    pub age_ns: i64,
}

/// Run-control intent requiring primary-controller authority or approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlIntentKind {
    Halt,
    Go,
    Reset { halt: bool },
}

/// Request from a non-owner (e.g. Agent) asking the primary controller to act.
#[derive(Debug, Clone)]
pub struct ControlIntentRequest {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub intent: ControlIntentKind,
    pub ttl_ns: u64,
    pub reason: Arc<str>,
}

/// Primary controller's decision on a pending approval item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    Deny { reason: Arc<str> },
}

/// Pending approval item waiting for explicit primary-controller review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub approval_id: ApprovalId,
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub firmware_digest: Arc<str>,
    pub intent: ControlIntentKind,
    pub reason: Arc<str>,
    pub created_at_ns: i64,
    pub expires_at_ns: i64,
}

/// Legacy or unprotected read/write entry point explicitly blocked in preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnprotectedEntry {
    RawAddressWrite,
    BitfieldWrite,
    DynamicPointerWrite,
    RttDownlinkWrite,
    UnbrokeredWatchWrite,
    UnbrokeredEvalWrite,
    UnbrokeredEvalRead,
    UnbrokeredSamplingPlan,
    UnbrokeredControl,
    UnbrokeredReload,
}

impl UnprotectedEntry {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RawAddressWrite => "raw_address_write",
            Self::BitfieldWrite => "bitfield_write",
            Self::DynamicPointerWrite => "dynamic_pointer_write",
            Self::RttDownlinkWrite => "rtt_downlink_write",
            Self::UnbrokeredWatchWrite => "watch.write",
            Self::UnbrokeredEvalWrite => "eval.write",
            Self::UnbrokeredEvalRead => "eval.read",
            Self::UnbrokeredSamplingPlan => "sampling.plan",
            Self::UnbrokeredControl => "control.direct",
            Self::UnbrokeredReload => "flash.reload",
        }
    }
}

/// Machine-readable denial reason preserved in feedback and audit logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyCode {
    RoleForbidden,
    Occupied,
    NotController,
    NoController,
    StaleGeneration,
    FirmwareMismatch,
    StaleOperation,
    GrantNotFound,
    GranteeMismatch,
    ForbiddenRegion,
    UnsupportedPlace,
    OutOfRange,
    RateLimited,
    BudgetExceeded,
    NotFound,
    OperatorDenied,
    ApprovalNotFound,
    UnprotectedEntryDisabled,
    InvalidRequest,
}

/// Adjudicated outcome returned to callers and UI-12 / CONTROL-FEEDBACK@1 views.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedbackOutcome {
    ControlClaimed,
    ControlHandedOff {
        new_owner: Requester,
    },
    ControlReleased,
    PublishedRead {
        symbol: Arc<str>,
        value: f64,
        captured_at_ns: i64,
        age_ns: i64,
        stale: bool,
        phase: BrokerPhase,
        value_firmware_digest: Arc<str>,
    },
    RamRead {
        addr: u32,
        bytes: Vec<u8>,
        origin: ReadOrigin,
        captured_at_ns: i64,
        age_ns: i64,
        stale: bool,
    },
    ParamGranted {
        grant_id: GrantId,
        symbol: Arc<str>,
        expires_at_ns: i64,
        version: u64,
    },
    ParamConfirmed {
        grant_id: GrantId,
        symbol: Arc<str>,
        value: f64,
        version: u64,
    },
    PendingApproval {
        approval_id: ApprovalId,
        intent: ControlIntentKind,
        expires_at_ns: i64,
    },
    ControlExecuted {
        intent: ControlIntentKind,
        approval_id: Option<ApprovalId>,
        synced_to_controller: bool,
    },
    Cancelled {
        op_id: OperationId,
    },
    Busy {
        phase: BrokerPhase,
        queued: bool,
        stale_read: Option<StaleReadSnapshot>,
    },
    Expired {
        grant_id: Option<GrantId>,
        approval_id: Option<ApprovalId>,
    },
    Conflict {
        grant_id: GrantId,
        expected_version: u64,
        actual_version: u64,
    },
    Denied {
        code: DenyCode,
        detail: Arc<str>,
    },
    RecoveryRequired {
        reason: Arc<str>,
        stale_read: Option<StaleReadSnapshot>,
    },
}

/// Adjudicated operation feedback ready for `CONTROL-FEEDBACK@1` / `UI-12`.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlFeedback {
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub firmware_digest: Arc<str>,
    pub at_ns: i64,
    pub handoff_occurred: bool,
    pub outcome: FeedbackOutcome,
}

/// Notification broadcast to the primary controller (DAP) and views when an
/// approved control intent executes on hardware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNotification {
    pub request_id: RequestId,
    pub approval_id: Option<ApprovalId>,
    pub stamp: SessionStamp,
    pub firmware_digest: Arc<str>,
    pub intent: ControlIntentKind,
    pub requester: Requester,
    pub approved_by: Requester,
    pub at_ns: i64,
}

/// Structured audit record for every control, write, approval, or blocked bypass.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditEntry {
    pub seq: u64,
    pub request_id: RequestId,
    pub requester: Requester,
    pub stamp: SessionStamp,
    pub firmware_digest: Arc<str>,
    pub operation: Arc<str>,
    pub reason: Arc<str>,
    pub at_ns: i64,
    pub outcome: FeedbackOutcome,
}
