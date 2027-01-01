//! Published telemetry reads and bounded cache-first plain-RAM reads.

use std::sync::Arc;

use super::policy::{denied, phase_blocks_mutation, validate_ram_read_bounds};
use super::state::{lock_or_fail_closed, read_clock, CachedRamEntry, FinishRecord, IoFenceGuard};
use super::types::{
    BrokerPhase, ControlFeedback, DenyCode, FeedbackOutcome, RamReadRequest, ReadOrigin, RequestId,
    Requester,
};
use super::ControlBroker;

const MAX_SESSION_HOPS: usize = 8;

/// Multi-hop bounded RAM read session for one expression evaluation.
/// Enforces the per-client rate limit on the first live hop and keeps all
/// subsequent hops bound to the same generation, firmware digest, and freshness window.
pub struct RamReadSession<'a> {
    broker: &'a ControlBroker,
    expected: (haltd_contracts::SessionStamp, &'a str),
    request_id: RequestId,
    requester: Requester,
    oldest_ns: Option<i64>,
    hops: usize,
    charged_rate_limit: bool,
}

impl<'a> RamReadSession<'a> {
    pub fn read(
        &mut self,
        addr: u32,
        len: usize,
        driver_read: impl FnOnce(u32, usize) -> std::result::Result<Vec<u8>, String>,
    ) -> ControlFeedback {
        if self.hops >= MAX_SESSION_HOPS {
            let now_ns = read_clock(&self.broker.clock);
            let mut state = lock_or_fail_closed(&self.broker.state);
            let rec = FinishRecord::new(
                self.request_id,
                self.requester.clone(),
                "read.ram",
                "expression read",
                now_ns,
            );
            return state.finish(
                rec,
                denied(
                    DenyCode::BudgetExceeded,
                    "expression read hop budget exhausted",
                ),
            );
        }
        let req = RamReadRequest {
            request_id: self.request_id,
            requester: self.requester.clone(),
            addr,
            len,
            prefer_cache: false,
            reason: Arc::from("expression read"),
        };
        let fb = self.broker.read_ram_inner(
            req,
            Some(self.expected),
            self.oldest_ns,
            self.charged_rate_limit,
            driver_read,
        );
        if let FeedbackOutcome::RamRead {
            origin,
            captured_at_ns,
            stale: false,
            ..
        } = &fb.outcome
        {
            self.hops += 1;
            self.oldest_ns = Some(
                self.oldest_ns
                    .map_or(*captured_at_ns, |old| old.min(*captured_at_ns)),
            );
            if *origin == ReadOrigin::LiveRam {
                self.charged_rate_limit = true;
            }
        }
        fb
    }

    pub fn is_current(&self) -> bool {
        let state = lock_or_fail_closed(&self.broker.state);
        state.stamp == self.expected.0 && state.target.firmware_digest.as_ref() == self.expected.1
    }

    pub fn now_ns(&self) -> i64 {
        read_clock(&self.broker.clock)
    }
}

impl ControlBroker {
    pub fn read_budget(&self) -> super::ReadBudget {
        lock_or_fail_closed(&self.state).read_budget
    }

    pub fn ram_read_session<'a>(
        &'a self,
        request_id: RequestId,
        requester: Requester,
        stamp: haltd_contracts::SessionStamp,
        firmware: &'a str,
    ) -> RamReadSession<'a> {
        RamReadSession {
            broker: self,
            expected: (stamp, firmware),
            request_id,
            requester,
            oldest_ns: None,
            hops: 0,
            charged_rate_limit: false,
        }
    }
    /// Read a published watch / telemetry value without touching hardware.
    ///
    /// Remains available during stepping, reload, and recovery with explicit
    /// staleness and firmware-digest provenance.
    pub fn read_published(
        &self,
        request_id: RequestId,
        requester: Requester,
        symbol: &str,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let outcome = match state.published.get(symbol) {
            Some(entry) => {
                let stale = !matches!(state.phase, BrokerPhase::Idle)
                    || entry.stamp != state.stamp
                    || entry.firmware_digest != state.target.firmware_digest;
                FeedbackOutcome::PublishedRead {
                    symbol: Arc::from(symbol),
                    value: entry.value,
                    captured_at_ns: entry.captured_at_ns,
                    age_ns: now_ns.saturating_sub(entry.captured_at_ns).max(0),
                    stale,
                    phase: state.phase.clone(),
                    value_firmware_digest: Arc::clone(&entry.firmware_digest),
                }
            }
            None => denied(
                DenyCode::NotFound,
                format!("no published value for {symbol}"),
            ),
        };
        let rec = FinishRecord::new(request_id, requester, "read.published", symbol, now_ns);
        state.finish(rec, outcome)
    }

    /// Cache-first, bounded, low-priority plain-RAM ad-hoc read.
    ///
    /// Rejects MMIO / unapproved regions and oversized reads with zero driver
    /// calls. During stepping, reload, or recovery returns explicit `Busy` or
    /// `RecoveryRequired` carrying any timed stale snapshot without calling the
    /// driver.
    pub fn read_ram(
        &self,
        req: RamReadRequest,
        driver_read: impl FnOnce(u32, usize) -> std::result::Result<Vec<u8>, String>,
    ) -> ControlFeedback {
        self.read_ram_at(req, None, driver_read)
    }

    /// Bind addresses resolved by a viewer to the same generation under the I/O fence.
    pub fn read_ram_at(
        &self,
        req: RamReadRequest,
        expected: Option<(haltd_contracts::SessionStamp, &str)>,
        driver_read: impl FnOnce(u32, usize) -> std::result::Result<Vec<u8>, String>,
    ) -> ControlFeedback {
        self.read_ram_inner(req, expected, None, false, driver_read)
    }

    fn read_ram_inner(
        &self,
        req: RamReadRequest,
        expected: Option<(haltd_contracts::SessionStamp, &str)>,
        oldest_ns: Option<i64>,
        skip_rate_limit: bool,
        driver_read: impl FnOnce(u32, usize) -> std::result::Result<Vec<u8>, String>,
    ) -> ControlFeedback {
        let now_ns = read_clock(&self.clock);
        let _fence = {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                req.request_id,
                req.requester.clone(),
                "read.ram",
                Arc::clone(&req.reason),
                now_ns,
            );
            if expected.is_some_and(|(stamp, fw)| {
                stamp != state.stamp || fw != state.target.firmware_digest.as_ref()
            }) {
                return state.finish(
                    rec,
                    denied(DenyCode::StaleGeneration, "RAM binding expired"),
                );
            }
            if oldest_ns
                .is_some_and(|t| now_ns.saturating_sub(t) as u64 > state.read_budget.cache_fresh_ns)
            {
                return state.finish(
                    rec,
                    denied(DenyCode::StaleOperation, "expression input expired"),
                );
            }
            if let Err((code, detail)) =
                validate_ram_read_bounds(req.addr, req.len, &state.ram_ranges, state.read_budget)
            {
                return state.finish(rec, denied(code, detail));
            }
            let stale = state.stale_ram_snapshot(req.addr, req.len, now_ns);
            if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, stale) {
                return state.finish(rec, blocked);
            }
            if let Some(cached) = state.ram_cache.get(&(req.addr, req.len)) {
                let age_ns = now_ns.saturating_sub(cached.captured_at_ns).max(0);
                let fresh = (age_ns as u64) <= state.read_budget.cache_fresh_ns;
                if fresh || req.prefer_cache {
                    let outcome = FeedbackOutcome::RamRead {
                        addr: req.addr,
                        bytes: cached.bytes.clone(),
                        origin: ReadOrigin::RamCache,
                        captured_at_ns: cached.captured_at_ns,
                        age_ns,
                        stale: !fresh,
                    };
                    return state.finish(rec, outcome);
                }
            }
            if !skip_rate_limit {
                if let Some(&last_ns) = state.last_ram_read_ns.get(&req.requester.id) {
                    let elapsed = now_ns.saturating_sub(last_ns);
                    if elapsed < 0 || (elapsed as u64) < state.read_budget.min_interval_ns {
                        return state.finish(
                            rec,
                            denied(DenyCode::RateLimited, "ad-hoc RAM read exceeds rate budget"),
                        );
                    }
                }
            }
            IoFenceGuard::enter(&self.state, &mut state)
        };

        let result = driver_read(req.addr, req.len);

        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let rec = FinishRecord::new(
            req.request_id,
            req.requester.clone(),
            "read.ram",
            req.reason,
            done_ns,
        );
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let outcome = FeedbackOutcome::RecoveryRequired {
                reason: Arc::clone(reason),
                stale_read: None,
            };
            return state.finish(rec, outcome);
        }
        let outcome = match result {
            Ok(bytes) if bytes.len() == req.len => {
                state.record_ram_read_client(Arc::clone(&req.requester.id), done_ns);
                state.insert_ram_cache(
                    req.addr,
                    req.len,
                    CachedRamEntry {
                        bytes: bytes.clone(),
                        captured_at_ns: done_ns,
                    },
                );
                state.sweep_expired(done_ns);
                FeedbackOutcome::RamRead {
                    addr: req.addr,
                    bytes,
                    origin: ReadOrigin::LiveRam,
                    captured_at_ns: done_ns,
                    age_ns: 0,
                    stale: false,
                }
            }
            Ok(bytes) => denied(
                DenyCode::InvalidRequest,
                format!(
                    "driver returned {} bytes, expected {}",
                    bytes.len(),
                    req.len
                ),
            ),
            Err(err) => denied(DenyCode::InvalidRequest, format!("RAM read failed: {err}")),
        };
        state.finish(rec, outcome)
    }
}
