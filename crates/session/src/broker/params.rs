//! Bounded parameter-write grants and double-checked parameter writes.

use std::sync::Arc;

use super::policy::{
    check_param_write, denied, phase_blocks_mutation, validate_grant_spec, ParamCheckInput,
};
use super::state::{lock_or_fail_closed, read_clock, FinishRecord, IoFenceGuard};
use super::types::{
    AdmittedParamWrite, BrokerPhase, ControlFeedback, DenyCode, FeedbackOutcome, GrantId,
    ParamGrant, ParamGrantSpec, ParamWriteRequest, RequestId, Requester,
};
use super::ControlBroker;

impl ControlBroker {
    /// Grant bounded parameter-tuning authority without handing off control.
    ///
    /// Only the active primary controller may mint a grant. The grant binds
    /// grantee, session stamp, target firmware digest, fixed aligned plain-RAM
    /// placement, numeric range, rate limit, TTL, and optimistic version.
    pub fn grant_param(
        &self,
        request_id: RequestId,
        approver: Requester,
        spec: ParamGrantSpec,
        reason: impl Into<Arc<str>>,
    ) -> ControlFeedback {
        self.grant_param_at(request_id, approver, spec, reason, None)
    }

    /// Atomically check the target reviewed in the DAP prompt before minting.
    pub fn grant_param_at(
        &self,
        request_id: RequestId,
        approver: Requester,
        spec: ParamGrantSpec,
        reason: impl Into<Arc<str>>,
        expected: Option<(haltd_contracts::SessionStamp, super::TargetIdentity)>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(request_id, approver.clone(), "param.grant", reason, now_ns);
        if let Err(outcome) = state.require_owner(&approver) {
            return state.finish(rec, outcome);
        }
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return state.finish(rec, blocked);
        }
        if expected.is_some_and(|(stamp, target)| stamp != state.stamp || target != state.target) {
            return state.finish(
                rec,
                denied(DenyCode::StaleGeneration, "reviewed target changed"),
            );
        }
        let (fixed_ram_addr, size_bytes) = match validate_grant_spec(&spec, &state.ram_ranges) {
            Ok(place) => place,
            Err((code, detail)) => return state.finish(rec, denied(code, detail)),
        };
        let Some(expires_at_ns) =
            now_ns.checked_add(i64::try_from(spec.ttl_ns).unwrap_or(i64::MAX))
        else {
            return state.finish(
                rec,
                denied(DenyCode::InvalidRequest, "grant expiry timestamp overflow"),
            );
        };
        let grant_id = GrantId(state.next_grant_id);
        state.next_grant_id += 1;
        let symbol = Arc::clone(&spec.symbol);
        if let Some(initial) = spec.initial_value {
            state.record_published(Arc::clone(&symbol), initial, now_ns);
        }
        let grant = ParamGrant {
            grant_id,
            grantee: spec.grantee,
            stamp: state.stamp,
            target: state.target.clone(),
            symbol: Arc::clone(&symbol),
            type_name: spec.type_name,
            fixed_ram_addr,
            size_bytes,
            min_value: spec.min_value,
            max_value: spec.max_value,
            min_interval_ns: spec.min_interval_ns,
            expires_at_ns,
            version: 0,
            last_write_ns: None,
        };
        state.grants.insert(grant_id, grant);
        state.finish(
            rec,
            FeedbackOutcome::ParamGranted {
                grant_id,
                symbol,
                expires_at_ns,
                version: 0,
            },
        )
    }

    /// Stage 1 of double-checked parameter writes: validate at admission.
    pub fn admit_param_write(
        &self,
        req: ParamWriteRequest,
    ) -> Result<AdmittedParamWrite, Box<ControlFeedback>> {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            req.request_id,
            req.requester.clone(),
            "param.write.admit",
            Arc::clone(&req.reason),
            now_ns,
        );
        if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
            return Err(Box::new(state.finish(rec, blocked)));
        }
        let Some(grant) = state.grants.get(&req.grant_id) else {
            return Err(Box::new(state.finish(
                rec,
                denied(
                    DenyCode::GrantNotFound,
                    "parameter write grant does not exist or was revoked",
                ),
            )));
        };
        let input = ParamCheckInput {
            requester: &req.requester,
            submitted_stamp: req.stamp,
            current_stamp: state.stamp,
            current_target: &state.target,
            value: req.value,
            expected_version: req.expected_version,
            now_ns,
        };
        if let Err(outcome) = check_param_write(grant, &input) {
            return Err(Box::new(state.finish(rec, outcome)));
        }
        Ok(AdmittedParamWrite {
            request_id: req.request_id,
            requester: req.requester,
            stamp: req.stamp,
            firmware_digest: Arc::clone(&grant.target.firmware_digest),
            grant_id: grant.grant_id,
            symbol: Arc::clone(&grant.symbol),
            type_name: Arc::clone(&grant.type_name),
            fixed_ram_addr: grant.fixed_ram_addr,
            size_bytes: grant.size_bytes,
            value: req.value,
            expected_version: req.expected_version,
            reason: req.reason,
        })
    }

    /// Stage 2 of double-checked parameter writes: re-check all invariants
    /// immediately before calling `driver_write`, with zero handoffs and zero
    /// delayed replays on conflict.
    pub fn execute_admitted_param_write(
        &self,
        admitted: AdmittedParamWrite,
        driver_write: impl FnOnce(u32, u8, &str, f64) -> std::result::Result<(), String>,
    ) -> ControlFeedback {
        let pre_ns = read_clock(&self.clock);
        let _fence = {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                admitted.request_id,
                admitted.requester.clone(),
                "param.write",
                Arc::clone(&admitted.reason),
                pre_ns,
            );
            if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
                return state.finish(rec, blocked);
            }
            let Some(grant) = state.grants.get(&admitted.grant_id) else {
                return state.finish(
                    rec,
                    denied(
                        DenyCode::GrantNotFound,
                        "parameter grant was revoked before execution",
                    ),
                );
            };
            if admitted.firmware_digest != state.target.firmware_digest {
                return state.finish(
                    rec,
                    denied(
                        DenyCode::FirmwareMismatch,
                        "firmware changed before execution",
                    ),
                );
            }
            let input = ParamCheckInput {
                requester: &admitted.requester,
                submitted_stamp: admitted.stamp,
                current_stamp: state.stamp,
                current_target: &state.target,
                value: admitted.value,
                expected_version: admitted.expected_version,
                now_ns: pre_ns,
            };
            if let Err(outcome) = check_param_write(grant, &input) {
                return state.finish(rec, outcome);
            }
            IoFenceGuard::enter(&self.state, &mut state)
        };

        let result = driver_write(
            admitted.fixed_ram_addr,
            admitted.size_bytes,
            admitted.type_name.as_ref(),
            admitted.value,
        );

        self.commit_param_write(admitted, result)
    }

    fn commit_param_write(
        &self,
        admitted: AdmittedParamWrite,
        result: std::result::Result<(), String>,
    ) -> ControlFeedback {
        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            admitted.request_id,
            admitted.requester,
            "param.write",
            admitted.reason,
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
                let Some(grant) = state.grants.get_mut(&admitted.grant_id) else {
                    let cause: Arc<str> =
                        Arc::from("grant vanished while parameter write was in flight");
                    state.latch_recovery(Arc::clone(&cause));
                    return state.finish(
                        rec,
                        FeedbackOutcome::RecoveryRequired {
                            reason: cause,
                            stale_read: None,
                        },
                    );
                };
                grant.version = grant.version.saturating_add(1);
                grant.last_write_ns = Some(done_ns);
                let version = grant.version;
                let (addr, size_bytes) = (grant.fixed_ram_addr, grant.size_bytes);
                // A confirmed write invalidates overlapping cache-first reads.
                state.invalidate_ram_cache_span(addr, size_bytes);
                state.sweep_expired(done_ns);
                state.record_published(Arc::clone(&admitted.symbol), admitted.value, done_ns);
                state.finish(
                    rec,
                    FeedbackOutcome::ParamConfirmed {
                        grant_id: admitted.grant_id,
                        symbol: admitted.symbol,
                        value: admitted.value,
                        version,
                    },
                )
            }
            Err(err) => {
                let cause: Arc<str> = format!("parameter write outcome uncertain: {err}").into();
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

    /// Apply one exact value under the current controller identity. The transient
    /// grant cannot be used by RPC callers and is removed even on a failed write.
    pub fn tune_once(
        &self,
        request_id: RequestId,
        expected: (haltd_contracts::SessionStamp, super::TargetIdentity),
        spec: ParamGrantSpec,
        driver_write: impl FnOnce(u32, u8, &str, f64) -> std::result::Result<(), String>,
    ) -> ControlFeedback {
        let stamp = expected.0;
        let value = spec.min_value;
        // grant_param_at requires the grantee itself to hold control here.
        let owner = spec.grantee.clone();
        let reason = "controller parameter edit";
        let grant = self.grant_param_at(request_id, owner.clone(), spec, reason, Some(expected));
        let FeedbackOutcome::ParamGranted {
            grant_id, version, ..
        } = grant.outcome
        else {
            return grant;
        };
        let result = self.write_param(
            ParamWriteRequest {
                request_id,
                requester: owner,
                stamp,
                grant_id,
                value,
                expected_version: version,
                reason: reason.into(),
            },
            driver_write,
        );
        lock_or_fail_closed(&self.state).grants.remove(&grant_id);
        result
    }

    /// Convenience single-step parameter write running admission + pre-exec re-check.
    pub fn write_param(
        &self,
        req: ParamWriteRequest,
        driver_write: impl FnOnce(u32, u8, &str, f64) -> std::result::Result<(), String>,
    ) -> ControlFeedback {
        match self.admit_param_write(req) {
            Ok(admitted) => self.execute_admitted_param_write(admitted, driver_write),
            Err(rejected) => *rejected,
        }
    }
}
