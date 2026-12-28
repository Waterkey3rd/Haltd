//! Offline `CapturePlan` contracts, budget policies, and immutable `ResolvedPlan` snapshots.
//!
//! Hardware-aware admission lives in `sampler::capture_plan` (reusing `sampler::planner`),
//! while these pure domain types stay in `haltd-run` so runs, manifests, and offline
//! bundles can record and verify resolved plans with zero hardware dependencies.

use serde::{Deserialize, Serialize};

use crate::types::TimeQuality;

/// Policy applied when disk space or the configured storage budget is exhausted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiskFullPolicy {
    /// Flush what fits, mark `IncompleteReason::StorageFull`, and stop accepting new writes.
    #[default]
    StopRecording,
    /// Drop incoming data under `recorder_dropped` / `bytes_dropped` and keep recording metadata intact.
    DegradeDrop,
}

/// Explicit storage limits evaluated at plan admission and enforced by `RunEngine`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageBudget {
    /// Optional cap on total bytes written across segments in this run.
    pub max_total_bytes: Option<u64>,
    /// Optional cap on sustained write throughput in bytes/sec during plan admission.
    pub max_bytes_per_sec: Option<u64>,
    pub on_full: DiskFullPolicy,
}

/// Hard vs soft constraints declared per signal before touching hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalConstraint {
    /// Reject rather than lowering the sample rate when probe/bandwidth limits are hit.
    pub allow_rate_downgrade: bool,
    /// Reject rather than falling back from hardware stream to host polling.
    pub allow_poll_fallback: bool,
    /// Running target must never be implicitly halted to satisfy this signal.
    pub no_implicit_halt: bool,
}

impl Default for SignalConstraint {
    fn default() -> Self {
        Self {
            allow_rate_downgrade: true,
            allow_poll_fallback: true,
            no_implicit_halt: true,
        }
    }
}

/// Requested signal capture intent before symbol/address/budget resolution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalIntent {
    pub id: u32,
    pub name: String,
    pub expr: String,
    pub unit: Option<String>,
    /// Optional pre-resolved address/size for boardless or address-based plans.
    pub explicit_addr: Option<u32>,
    pub explicit_size: Option<u32>,
    pub rate_hz: u32,
    pub priority: i32,
    pub constraint: SignalConstraint,
}

/// Requested raw RTT channel capture intent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RttChannelIntent {
    pub channel: u32,
    pub name: String,
    pub expected_bytes_per_sec: u32,
    /// When set, requires `TargetSynced` with `estimated_error_ns <= max_error_ns`.
    pub require_target_sync_error_ns: Option<u64>,
}

/// Requested pre/post trigger window intent used for storage budgeting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerWindowIntent {
    pub label: String,
    pub pre_window_ms: u64,
    pub post_window_ms: u64,
}

/// User/experiment capture intent evaluated prior to touching hardware.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturePlan {
    pub signals: Vec<SignalIntent>,
    pub rtt_channels: Vec<RttChannelIntent>,
    pub trigger_window: Option<TriggerWindowIntent>,
    pub storage_budget: StorageBudget,
}

/// Actual acquisition mechanism chosen for one signal after budget admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SignalOrigin {
    HardwareStream {
        block_index: usize,
        byte_offset: u32,
    },
    Polled {
        rate_hz: u32,
    },
}

/// Resolved signal binding, effective rate, time quality, and downgrade explanation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSignal {
    pub id: u32,
    pub name: String,
    pub expr: String,
    pub unit: Option<String>,
    pub addr: u32,
    pub size: u32,
    pub requested_rate_hz: u32,
    pub actual_rate_hz: u32,
    pub origin: SignalOrigin,
    pub time_quality: TimeQuality,
    pub downgrade_reason: Option<String>,
}

/// Resolved raw RTT channel binding and its honest time-source contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRttChannel {
    pub channel: u32,
    pub name: String,
    pub expected_bytes_per_sec: u32,
    pub time_quality: TimeQuality,
    pub note: Option<String>,
}

/// Merged hardware memory read block produced by the planner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedReadBlock {
    pub addr: u32,
    pub num_bytes: u32,
}

/// Immutable plan snapshot bound to a firmware digest and probe capabilities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPlan {
    pub plan_digest: String,
    pub firmware_digest: Option<String>,
    pub probe_kind: String,
    pub speed_khz: u32,
    pub stream_rate_hz: u32,
    pub stream_blocks: Vec<PlannedReadBlock>,
    pub stream_record_cost_bytes: u32,
    pub stream_budget_bytes: Option<u32>,
    pub signals: Vec<ResolvedSignal>,
    pub rtt_channels: Vec<ResolvedRttChannel>,
    pub trigger_window: Option<TriggerWindowIntent>,
    pub storage_budget: StorageBudget,
    pub estimated_bytes_per_sec: u64,
    pub estimated_window_bytes: u64,
    pub deferred_layout_verification: bool,
}

impl ResolvedPlan {
    /// Compute canonical deterministic `blake3` digest over the plan payload
    /// (with `plan_digest` cleared so repeated digests are identical).
    pub fn compute_digest(&self) -> String {
        let mut normalized = self.clone();
        normalized.plan_digest.clear();
        let bytes = serde_json::to_vec(&normalized).unwrap_or_default();
        blake3::hash(&bytes).to_hex().to_string()
    }
}

/// Explicit rejection reason returned before any hardware command is issued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "camelCase")]
pub enum PlanRejection {
    EmptyPlan,
    MissingElf {
        signal: String,
    },
    MissingSymbol {
        signal: String,
        expr: String,
    },
    ForbiddenRegion {
        signal: String,
        addr: u32,
        size: u32,
    },
    HardRateUnsupported {
        signal: String,
        requested_hz: u32,
        max_hz: u32,
    },
    HardStreamBudgetExceeded {
        signal: String,
        reason: String,
    },
    RttUnsupported {
        channel: u32,
    },
    InsufficientTimeQuality {
        channel: u32,
        required_error_ns: u64,
        actual: TimeQuality,
    },
    StorageBudgetExceeded {
        estimated_bytes_per_sec: u64,
        estimated_window_bytes: u64,
        budget: StorageBudget,
    },
}

/// Result of evaluating a [`CapturePlan`] against target symbols, probe caps, and budgets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum PlanAdmission {
    Admitted { plan: Box<ResolvedPlan> },
    Rejected { reasons: Vec<PlanRejection> },
}

/// Actual parameters reported by the device right after enabling capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActualHardwareLayout {
    pub actual_stream_rate_hz: u32,
    pub actual_blocks: Vec<PlannedReadBlock>,
    pub rtt_control_block: Option<u32>,
}

/// Verification outcome comparing post-start actual device parameters against `ResolvedPlan`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum LayoutVerification {
    Confirmed,
    Mismatch { reasons: Vec<String> },
}

/// Verify post-start actual hardware layout against a previously admitted [`ResolvedPlan`].
pub fn verify_actual_layout(
    plan: &ResolvedPlan,
    actual: &ActualHardwareLayout,
) -> LayoutVerification {
    let mut reasons = Vec::new();
    if !plan.stream_blocks.is_empty() && actual.actual_blocks != plan.stream_blocks {
        reasons.push(format!(
            "stream block layout mismatch: planned {} block(s), device reported {}",
            plan.stream_blocks.len(),
            actual.actual_blocks.len()
        ));
    }
    if plan.stream_rate_hz > 0 && actual.actual_stream_rate_hz < plan.stream_rate_hz {
        let hard_rate_violated = plan.signals.iter().any(|s| {
            matches!(s.origin, SignalOrigin::HardwareStream { .. }) && s.downgrade_reason.is_none()
        });
        if hard_rate_violated {
            reasons.push(format!(
                "actual stream rate {} Hz is below planned {} Hz",
                actual.actual_stream_rate_hz, plan.stream_rate_hz
            ));
        }
    }
    if !plan.rtt_channels.is_empty() && actual.rtt_control_block.is_none() {
        reasons.push("RTT channels planned but target RTT control block was not found".to_owned());
    }
    if reasons.is_empty() {
        LayoutVerification::Confirmed
    } else {
        LayoutVerification::Mismatch { reasons }
    }
}
