//! Published telemetry reads and bounded cache-first plain-RAM reads.

use std::sync::Arc;

use super::policy::{denied, phase_blocks_mutation, validate_ram_read_bounds};
use super::state::{lock_or_fail_closed, read_clock, CachedRamEntry, FinishRecord, IoFenceGuard};
use super::types::{
    BrokerPhase, ControlFeedback, DenyCode, FeedbackOutcome, RamReadRequest, ReadOrigin, RequestId,
    Requester,
};
use super::ControlBroker;

const MAX_SESSION_HOPS: usize = 16;
const MAX_SESSION_BYTES: usize = 4096;
const MAX_SPANS: usize = 128;
/// Wall-clock budget for a live snapshot, including queued probe work.
const LIVE_EVALUATION_TIMEOUT_NS: u64 = 5_000_000_000;
pub type RamBatch = Vec<Result<Vec<u8>, String>>;

/// Multi-hop bounded RAM read session for one expression evaluation.
/// Enforces the per-client rate limit on the first live hop and keeps all
/// subsequent hops bound to the same generation, firmware digest, and evaluation window.
pub struct RamReadSession<'a> {
    broker: &'a ControlBroker,
    expected: (haltd_contracts::SessionStamp, &'a str),
    request_id: RequestId,
    requester: Requester,
    started_ns: Option<i64>,
    hops: usize,
    bytes: usize,
    charged_rate_limit: bool,
}

impl<'a> RamReadSession<'a> {
    pub fn read(
        &mut self,
        addr: u32,
        len: usize,
        driver_read: impl FnOnce(u32, usize) -> std::result::Result<Vec<u8>, String>,
    ) -> ControlFeedback {
        self.execute(&[(addr, len)], false, |_| vec![driver_read(addr, len)])
            .remove(0)
    }

    /// One dependent stage of a live evaluation. Only this evaluation may reuse
    /// its snapshot. Fresh samples must not be satisfied by a previous tick.
    pub fn scatter(
        &mut self,
        spans: &[(u32, usize)],
        driver: impl FnOnce(&[(u32, usize)]) -> RamBatch,
    ) -> Vec<ControlFeedback> {
        self.execute(spans, true, driver)
    }

    fn execute(
        &mut self,
        spans: &[(u32, usize)],
        live: bool,
        driver: impl FnOnce(&[(u32, usize)]) -> RamBatch,
    ) -> Vec<ControlFeedback> {
        let now = self.now_ns();
        let started = *self.started_ns.get_or_insert(now);
        let (addr, len) = spans.first().copied().unwrap_or_default();
        let req = RamReadRequest {
            request_id: self.request_id,
            requester: self.requester.clone(),
            addr,
            len,
            prefer_cache: false,
            reason: Arc::from("expression read"),
        };
        let mut issued = false;
        let result = self.broker.read_ram_inner(
            req,
            spans,
            Some(Stage {
                expected: self.expected,
                started,
                charged: self.charged_rate_limit,
                remaining: if self.hops >= MAX_SESSION_HOPS {
                    0
                } else {
                    MAX_SESSION_BYTES - self.bytes
                },
                live,
            }),
            |blocks| {
                issued = true;
                self.bytes += blocks.iter().map(|b| b.1).sum::<usize>();
                driver(blocks)
            },
        );
        if issued {
            self.charged_rate_limit = true;
            self.hops += 1;
        }
        result
    }

    pub fn is_current(&self) -> bool {
        let state = lock_or_fail_closed(&self.broker.state);
        state.stamp == self.expected.0 && state.target.firmware_digest.as_ref() == self.expected.1
    }

    pub fn now_ns(&self) -> i64 {
        read_clock(&self.broker.clock)
    }
}

struct Stage<'a> {
    expected: (haltd_contracts::SessionStamp, &'a str),
    started: i64,
    charged: bool,
    remaining: usize,
    live: bool,
}

impl Stage<'_> {
    fn expired(&self, now: i64, cache_fresh_ns: u64) -> bool {
        let limit = if self.live {
            LIVE_EVALUATION_TIMEOUT_NS
        } else {
            cache_fresh_ns.saturating_mul(4)
        };
        now.saturating_sub(self.started).max(0) as u64 > limit
    }
}

fn binding_matches(
    state: &super::state::BrokerState,
    expected: Option<(haltd_contracts::SessionStamp, &str)>,
) -> bool {
    expected.is_none_or(|(stamp, fw)| {
        stamp == state.stamp && fw == state.target.firmware_digest.as_ref()
    })
}

fn is_read_rate_limited(
    state: &super::state::BrokerState,
    client_id: &Arc<str>,
    now_ns: i64,
) -> bool {
    state
        .last_ram_read_ns
        .get(client_id)
        .is_some_and(|&last_ns| {
            let elapsed = now_ns.saturating_sub(last_ns);
            elapsed < 0 || (elapsed as u64) < state.read_budget.min_interval_ns
        })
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
            started_ns: None,
            hops: 0,
            bytes: 0,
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
        let (addr, len) = (req.addr, req.len);
        self.read_ram_inner(
            req,
            &[(addr, len)],
            expected.map(|expected| Stage {
                expected,
                started: read_clock(&self.clock),
                charged: false,
                remaining: usize::MAX,
                live: false,
            }),
            |_| vec![driver_read(addr, len)],
        )
        .remove(0)
    }

    fn read_ram_inner(
        &self,
        req: RamReadRequest,
        spans: &[(u32, usize)],
        stage: Option<Stage<'_>>,
        driver_read: impl FnOnce(&[(u32, usize)]) -> RamBatch,
    ) -> Vec<ControlFeedback> {
        let expected = stage.as_ref().map(|s| s.expected);
        let skip_rate_limit = stage.as_ref().is_some_and(|s| s.charged);
        let live = stage.as_ref().is_some_and(|s| s.live);
        let mut blocks: Vec<(u32, usize)> = Vec::new();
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
            if !binding_matches(&state, expected) {
                return vec![state.finish(
                    rec,
                    denied(DenyCode::StaleGeneration, "RAM binding expired"),
                )];
            }
            if stage
                .as_ref()
                .is_some_and(|s| s.expired(now_ns, state.read_budget.cache_fresh_ns))
            {
                return vec![state.finish(
                    rec,
                    denied(DenyCode::StaleOperation, "expression evaluation timed out"),
                )];
            }
            if spans.is_empty() || spans.len() > MAX_SPANS {
                return vec![state.finish(
                    rec,
                    denied(DenyCode::BudgetExceeded, "invalid RAM batch size"),
                )];
            }
            for &(addr, len) in spans {
                if let Err((code, detail)) =
                    validate_ram_read_bounds(addr, len, &state.ram_ranges, state.read_budget)
                {
                    return vec![state.finish(rec, denied(code, detail))];
                }
            }
            let mut sorted = spans.to_vec();
            sorted.sort_unstable();
            for (addr, len) in sorted {
                if let Some((base, size)) = blocks.last_mut() {
                    let offset = (addr - *base) as usize;
                    let end = offset.saturating_add(len).max(*size);
                    if offset <= size.saturating_add(8)
                        && validate_ram_read_bounds(
                            *base,
                            end,
                            &state.ram_ranges,
                            state.read_budget,
                        )
                        .is_ok()
                    {
                        *size = end;
                        continue;
                    }
                }
                blocks.push((addr, len));
            }
            let total = blocks.iter().fold(0usize, |sum, b| sum.saturating_add(b.1));
            if stage.as_ref().is_some_and(|s| total > s.remaining) {
                return vec![state.finish(
                    rec,
                    denied(DenyCode::BudgetExceeded, "expression read budget exhausted"),
                )];
            }
            let cached = (spans.len() == 1)
                .then(|| state.stale_ram_snapshot(req.addr, req.len, now_ns))
                .flatten();
            if let Some(blocked) =
                phase_blocks_mutation(&state.phase, state.in_flight_io, cached.clone())
            {
                return vec![state.finish(rec, blocked)];
            }
            if let Some(cached) = cached.filter(|_| !live) {
                let fresh = (cached.age_ns as u64) <= state.read_budget.cache_fresh_ns;
                if fresh || req.prefer_cache {
                    return vec![state.finish(
                        rec,
                        FeedbackOutcome::RamRead {
                            addr: req.addr,
                            bytes: cached.bytes,
                            origin: ReadOrigin::RamCache,
                            captured_at_ns: cached.captured_at_ns,
                            age_ns: cached.age_ns,
                            stale: !fresh,
                        },
                    )];
                }
            }
            if !skip_rate_limit && is_read_rate_limited(&state, &req.requester.id, now_ns) {
                return vec![state.finish(
                    rec,
                    denied(DenyCode::RateLimited, "ad-hoc RAM read exceeds rate budget"),
                )];
            }
            IoFenceGuard::enter(&self.state, &mut state)
        };

        let results = driver_read(&blocks);
        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let record = || {
            FinishRecord::new(
                req.request_id,
                req.requester.clone(),
                "read.ram",
                req.reason.clone(),
                done_ns,
            )
        };
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let outcome = FeedbackOutcome::RecoveryRequired {
                reason: reason.clone(),
                stale_read: None,
            };
            return vec![state.finish(record(), outcome)];
        }
        if !binding_matches(&state, expected) {
            return vec![state.finish(
                record(),
                denied(DenyCode::StaleGeneration, "RAM binding expired"),
            )];
        }
        state.record_ram_read_client(req.requester.id.clone(), done_ns);
        if stage
            .as_ref()
            .is_some_and(|s| s.live && s.expired(done_ns, state.read_budget.cache_fresh_ns))
        {
            return vec![state.finish(
                record(),
                denied(DenyCode::StaleOperation, "expression evaluation timed out"),
            )];
        }
        state.sweep_expired(done_ns);
        if results.len() != blocks.len() {
            return vec![state.finish(
                record(),
                denied(DenyCode::InvalidRequest, "incomplete RAM batch"),
            )];
        }
        blocks
            .into_iter()
            .zip(results)
            .map(|((addr, len), result)| {
                let outcome = match result {
                    Ok(bytes) if bytes.len() == len => {
                        state.insert_ram_cache(
                            addr,
                            len,
                            CachedRamEntry {
                                bytes: bytes.clone(),
                                captured_at_ns: done_ns,
                            },
                        );
                        FeedbackOutcome::RamRead {
                            addr,
                            bytes,
                            origin: ReadOrigin::LiveRam,
                            captured_at_ns: done_ns,
                            age_ns: 0,
                            stale: false,
                        }
                    }
                    Ok(bytes) => denied(
                        DenyCode::InvalidRequest,
                        format!("driver returned {} bytes, expected {len}", bytes.len()),
                    ),
                    Err(err) => denied(DenyCode::InvalidRequest, format!("RAM read failed: {err}")),
                };
                state.finish(record(), outcome)
            })
            .collect()
    }

    /// Run one bounded, non-mutating diagnostic read under the broker I/O fence.
    ///
    /// Refuses during stepping, breakpoints, reload, tool transactions, or recovery
    /// so read-only diagnostics (e.g. SCS fault bits or FreeRTOS TCB lists) never
    /// race probe state changes. Returns `(value, captured_at_ns)` on success or an
    /// audited [`ControlFeedback`] on rejection/error.
    pub fn run_diagnostic_read<T>(
        &self,
        request_id: RequestId,
        requester: Requester,
        action: &'static str,
        reason: &str,
        expected: Option<(haltd_contracts::SessionStamp, &str)>,
        driver_read: impl FnOnce() -> std::result::Result<T, String>,
    ) -> std::result::Result<(T, i64), Box<ControlFeedback>> {
        let reason: Arc<str> = Arc::from(reason);
        let now_ns = read_clock(&self.clock);
        let _fence = {
            let mut state = lock_or_fail_closed(&self.state);
            let rec = FinishRecord::new(
                request_id,
                requester.clone(),
                action,
                Arc::clone(&reason),
                now_ns,
            );
            if !binding_matches(&state, expected) {
                return Err(Box::new(state.finish(
                    rec,
                    denied(DenyCode::StaleGeneration, "diagnostic binding expired"),
                )));
            }
            if let Some(blocked) = phase_blocks_mutation(&state.phase, state.in_flight_io, None) {
                return Err(Box::new(state.finish(rec, blocked)));
            }
            if is_read_rate_limited(&state, &requester.id, now_ns) {
                return Err(Box::new(state.finish(
                    rec,
                    denied(DenyCode::RateLimited, "diagnostic read exceeds rate budget"),
                )));
            }
            IoFenceGuard::enter(&self.state, &mut state)
        };

        let result = driver_read();
        let done_ns = read_clock(&self.clock);
        let mut state = lock_or_fail_closed(&self.state);
        let record = || {
            FinishRecord::new(
                request_id,
                requester.clone(),
                action,
                Arc::clone(&reason),
                done_ns,
            )
        };
        if let BrokerPhase::RecoveryRequired { reason } = &state.phase {
            let outcome = FeedbackOutcome::RecoveryRequired {
                reason: reason.clone(),
                stale_read: None,
            };
            return Err(Box::new(state.finish(record(), outcome)));
        }
        if !binding_matches(&state, expected) {
            return Err(Box::new(state.finish(
                record(),
                denied(DenyCode::StaleGeneration, "diagnostic binding expired"),
            )));
        }
        state.record_ram_read_client(Arc::clone(&requester.id), done_ns);
        state.sweep_expired(done_ns);
        match result {
            Ok(value) => Ok((value, done_ns)),
            Err(err) => Err(Box::new(
                state.finish(record(), denied(DenyCode::InvalidRequest, err)),
            )),
        }
    }
}
