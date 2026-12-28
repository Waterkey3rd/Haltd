//! Pure policy validation helpers for [`super::ControlBroker`].
//!
//! All checks here are side-effect-free so both admission and pre-execution
//! fences share one canonical validation implementation.

use std::sync::Arc;

use haltd_contracts::SessionStamp;

use super::types::{
    BrokerPhase, ClientRole, ControlFeedback, DenyCode, FeedbackOutcome, ParamGrant,
    ParamGrantSpec, ParamPlaceSpec, RamRange, ReadBudget, RequestId, Requester, StaleReadSnapshot,
    TargetIdentity,
};

pub(super) fn can_claim_vacant(role: ClientRole) -> bool {
    matches!(role, ClientRole::Dap | ClientRole::Cli)
}

pub(super) fn can_receive_handoff(role: ClientRole) -> bool {
    matches!(role, ClientRole::Dap | ClientRole::Cli)
}

pub(super) fn is_approved_plain_ram(ranges: &[RamRange], addr: u32, len: usize) -> bool {
    ranges.iter().any(|range| range.contains_span(addr, len))
}

/// Validate that a parameter placement is a fixed, aligned plain-RAM scalar
/// (1, 2, 4, or 8 bytes). Raw hex addresses, bitfields, dynamic pointers, and
/// MMIO locations are rejected with distinct reasons.
pub(super) fn validate_param_place(
    place: ParamPlaceSpec,
    ram_ranges: &[RamRange],
) -> Result<(u32, u8), (DenyCode, &'static str)> {
    match place {
        ParamPlaceSpec::FixedPlainRam { addr, size_bytes } => {
            if !matches!(size_bytes, 1 | 2 | 4 | 8) {
                return Err((
                    DenyCode::UnsupportedPlace,
                    "parameter size must be 1, 2, 4, or 8 bytes",
                ));
            }
            if !addr.is_multiple_of(u32::from(size_bytes)) {
                return Err((
                    DenyCode::UnsupportedPlace,
                    "parameter RAM address must be naturally aligned",
                ));
            }
            if !is_approved_plain_ram(ram_ranges, addr, usize::from(size_bytes)) {
                return Err((
                    DenyCode::ForbiddenRegion,
                    "parameter address is outside approved plain-RAM ranges",
                ));
            }
            Ok((addr, size_bytes))
        }
        ParamPlaceSpec::RawHexAddress { .. } => Err((
            DenyCode::UnsupportedPlace,
            "arbitrary raw hex address writes cannot be granted",
        )),
        ParamPlaceSpec::Bitfield { .. } => Err((
            DenyCode::UnsupportedPlace,
            "bitfield read-modify-write is disabled for parameter tuning",
        )),
        ParamPlaceSpec::DynamicPointer { .. } => Err((
            DenyCode::UnsupportedPlace,
            "dynamic pointer targets cannot be granted",
        )),
        ParamPlaceSpec::Mmio { .. } => Err((
            DenyCode::ForbiddenRegion,
            "MMIO peripheral addresses cannot be granted for parameter tuning",
        )),
    }
}

pub(super) fn validate_grant_spec(
    spec: &ParamGrantSpec,
    ram_ranges: &[RamRange],
) -> Result<(u32, u8), (DenyCode, &'static str)> {
    if spec.symbol.trim().is_empty() || spec.type_name.trim().is_empty() {
        return Err((
            DenyCode::InvalidRequest,
            "grant requires non-empty symbol and type name",
        ));
    }
    if spec.grantee.role == ClientRole::Agent {
        return Err((
            DenyCode::RoleForbidden,
            "agent cannot receive unattended parameter write grants",
        ));
    }
    if !spec.min_value.is_finite() || !spec.max_value.is_finite() || spec.min_value > spec.max_value
    {
        return Err((
            DenyCode::InvalidRequest,
            "grant bounds must be finite with min_value <= max_value",
        ));
    }
    if spec.ttl_ns == 0 {
        return Err((DenyCode::InvalidRequest, "grant ttl_ns must be positive"));
    }
    if let Some(init) = spec.initial_value {
        if !init.is_finite() {
            return Err((DenyCode::InvalidRequest, "initial_value must be finite"));
        }
    }
    validate_param_place(spec.place, ram_ranges)
}

pub(super) fn validate_ram_read_bounds(
    addr: u32,
    len: usize,
    ram_ranges: &[RamRange],
    budget: ReadBudget,
) -> Result<(), (DenyCode, &'static str)> {
    if len == 0 {
        return Err((DenyCode::InvalidRequest, "read length must be positive"));
    }
    if len > budget.max_bytes {
        return Err((
            DenyCode::BudgetExceeded,
            "ad-hoc RAM read exceeds configured byte budget",
        ));
    }
    if !is_approved_plain_ram(ram_ranges, addr, len) {
        return Err((
            DenyCode::ForbiddenRegion,
            "ad-hoc read is restricted to approved plain-RAM ranges (MMIO/peripheral reads rejected)",
        ));
    }
    Ok(())
}

pub(super) struct ParamCheckInput<'a> {
    pub requester: &'a Requester,
    pub submitted_stamp: SessionStamp,
    pub current_stamp: SessionStamp,
    pub current_target: &'a TargetIdentity,
    pub value: f64,
    pub expected_version: u64,
    pub now_ns: i64,
}

/// Shared admission + pre-execution check for one parameter write.
pub(super) fn check_param_write(
    grant: &ParamGrant,
    input: &ParamCheckInput<'_>,
) -> Result<(), FeedbackOutcome> {
    if grant.grantee != *input.requester {
        return Err(denied(
            DenyCode::GranteeMismatch,
            "requester does not match grant grantee",
        ));
    }
    if input.submitted_stamp != input.current_stamp || grant.stamp != input.current_stamp {
        return Err(denied(
            DenyCode::StaleGeneration,
            "session stamp or generation no longer matches active session",
        ));
    }
    if grant.target != *input.current_target {
        return Err(denied(
            DenyCode::FirmwareMismatch,
            "target identity or firmware digest changed; grant is invalid",
        ));
    }
    if input.now_ns > grant.expires_at_ns {
        return Err(FeedbackOutcome::Expired {
            grant_id: Some(grant.grant_id),
            approval_id: None,
        });
    }
    if !input.value.is_finite() || input.value < grant.min_value || input.value > grant.max_value {
        return Err(denied(
            DenyCode::OutOfRange,
            "parameter value is NaN, infinite, or outside approved range",
        ));
    }
    if let Some(last_ns) = grant.last_write_ns {
        let elapsed = input.now_ns.saturating_sub(last_ns);
        if elapsed < 0 || (elapsed as u64) < grant.min_interval_ns {
            return Err(denied(
                DenyCode::RateLimited,
                "parameter write exceeds approved rate limit",
            ));
        }
    }
    if grant.version != input.expected_version {
        return Err(FeedbackOutcome::Conflict {
            grant_id: grant.grant_id,
            expected_version: input.expected_version,
            actual_version: grant.version,
        });
    }
    Ok(())
}

pub(super) fn phase_blocks_mutation(
    phase: &BrokerPhase,
    in_flight: bool,
    stale_read: Option<StaleReadSnapshot>,
) -> Option<FeedbackOutcome> {
    match phase {
        BrokerPhase::RecoveryRequired { reason } => Some(FeedbackOutcome::RecoveryRequired {
            reason: Arc::clone(reason),
            stale_read,
        }),
        BrokerPhase::Stepping { .. }
        | BrokerPhase::Breakpoints { .. }
        | BrokerPhase::Reloading { .. }
        | BrokerPhase::ToolTransaction { .. } => Some(FeedbackOutcome::Busy {
            phase: phase.clone(),
            queued: false,
            stale_read,
        }),
        BrokerPhase::Idle if in_flight => Some(FeedbackOutcome::Busy {
            phase: BrokerPhase::Idle,
            queued: false,
            stale_read,
        }),
        BrokerPhase::Idle => None,
    }
}

pub(super) fn denied(code: DenyCode, detail: impl Into<Arc<str>>) -> FeedbackOutcome {
    FeedbackOutcome::Denied {
        code,
        detail: detail.into(),
    }
}

pub(super) fn feedback(
    request_id: RequestId,
    requester: Requester,
    stamp: SessionStamp,
    firmware_digest: &Arc<str>,
    at_ns: i64,
    handoff_occurred: bool,
    outcome: FeedbackOutcome,
) -> ControlFeedback {
    ControlFeedback {
        request_id,
        requester,
        stamp,
        firmware_digest: Arc::clone(firmware_digest),
        at_ns,
        handoff_occurred,
        outcome,
    }
}
