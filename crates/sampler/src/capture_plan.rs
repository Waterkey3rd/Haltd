//! Pre-hardware `CapturePlan` budget admission reusing [`crate::planner`].
//!
//! Resolves symbols statically (never reading target memory), merges hardware
//! stream blocks through `planner::plan_stream`, enforces hard vs soft rate,
//! fallback, RTT time-source, RAM-region, and storage budgets, and produces an
//! immutable `blake3`-digested [`ResolvedPlan`] before any hardware command runs.

use std::collections::BTreeMap;

use haltd_run::{
    CapturePlan, PlanAdmission, PlanRejection, PlannedReadBlock, ResolvedPlan, ResolvedRttChannel,
    ResolvedSignal, SignalOrigin, TimeQuality,
};
use probe_api::{ProbeKind, SampleCaps, SampleSourceKind};
use symbols::SymbolDb;

use crate::planner::{hss_budget, plan_stream, Signal};
use crate::{MAX_POLL_HZ, MIN_RATE_HZ};

/// Encoded sample footprint in `HLREC v3` (`TAG_BATCH` sample entry = 34 bytes).
const HLREC3_BYTES_PER_SAMPLE: u64 = 34;

/// One snapshot of the connected probe and symbols, captured without target I/O.
pub struct CaptureTarget {
    pub kind: ProbeKind,
    pub native_rtt: bool,
    pub speed_khz: u32,
    pub elf: std::path::PathBuf,
    pub symbols: std::sync::Arc<SymbolDb>,
    pub visualizers: Option<haltd_catalog::PureVisualizers>,
    pub caps: SampleCaps,
}

impl crate::Sampler {
    pub fn capture_target(&self) -> Option<CaptureTarget> {
        let state = self.state.lock().expect("sampler lock");
        let bound = state.bound.as_ref()?;
        let binding = &bound.binding;
        let visualizers = bound.rules.lock().ok().and_then(|g| g.clone());
        let stream = state
            .sample_caps
            .filter(|_| state.probe_caps.supports_hw_sampler);
        Some(CaptureTarget {
            kind: binding.probe.kind,
            native_rtt: state.probe_caps.supports_native_rtt,
            speed_khz: binding.speed_khz,
            elf: binding.elf.clone(),
            symbols: binding.db.clone(),
            visualizers,
            caps: stream.unwrap_or_else(|| poll_only_caps(state.max_poll_hz())),
        })
    }
}

/// Zero stream blocks means host polling only; max_freq_hz is then the poll ceiling.
pub fn poll_only_caps(max_hz: u32) -> SampleCaps {
    SampleCaps {
        max_blocks: 0,
        max_freq_hz: max_hz.clamp(1, MAX_POLL_HZ),
        ..SampleCaps::default()
    }
}

/// Static target/probe capabilities provided to [`admit_capture_plan`].
pub struct PlanEnvironment<'a> {
    pub probe_kind: String,
    pub caps: SampleCaps,
    pub speed_khz: u32,
    pub symbols: Option<&'a SymbolDb>,
    pub visualizers: Option<&'a dyn symbols::VirtualMembers>,
    pub firmware_digest: Option<String>,
    /// Approved `(start, len)` plain-RAM ranges; empty skips region checks.
    pub ram_bounds: &'a [(u32, u32)],
    pub rtt_supported: bool,
    pub rtt_time_quality: TimeQuality,
    /// True when final device layout (e.g. RTT CB / actual period) must be confirmed post-start.
    pub deferred_layout_verification: bool,
}

/// Evaluate a [`CapturePlan`] before touching hardware.
///
/// Hard requirements reject the whole plan with structured reasons; soft
/// requirements downgrade transparently with explicit `downgrade_reason`s.
pub fn admit_capture_plan(plan: &CapturePlan, env: &PlanEnvironment<'_>) -> PlanAdmission {
    if plan.signals.is_empty() && plan.rtt_channels.is_empty() {
        return PlanAdmission::Rejected {
            reasons: vec![PlanRejection::EmptyPlan],
        };
    }

    let mut rejections = Vec::new();
    let mut resolved_addrs: Vec<(usize, u32, u32)> = Vec::with_capacity(plan.signals.len());
    for (idx, intent) in plan.signals.iter().enumerate() {
        match resolve_static_signal(intent, env) {
            Ok((addr, size)) => resolved_addrs.push((idx, addr, size)),
            Err(rej) => rejections.push(rej),
        }
    }

    let stream_rate_hz = choose_stream_rate(plan, env, &mut rejections);
    // The live sampler schedules one shared Poll reader, not one timer per signal.
    let poll_ceiling = if env.caps.max_blocks == 0 {
        env.caps.max_freq_hz.clamp(1, MAX_POLL_HZ)
    } else {
        MAX_POLL_HZ
    };
    let poll_rate = if stream_rate_hz == 0 {
        let requested = plan.signals.iter().map(|s| s.rate_hz).max().unwrap_or(0);
        requested.clamp(MIN_RATE_HZ.min(poll_ceiling), poll_ceiling)
    } else {
        stream_rate_hz.min(poll_ceiling)
    };
    let planner_signals: Vec<Signal> = resolved_addrs
        .iter()
        .map(|&(idx, addr, size)| {
            let intent = &plan.signals[idx];
            Signal {
                id: intent.id,
                addr,
                size,
                priority: intent.priority,
                order: idx as u64,
            }
        })
        .collect();

    let stream_plan = if planner_signals.is_empty() || stream_rate_hz == 0 {
        crate::planner::StreamPlan::default()
    } else {
        plan_stream(&planner_signals, &env.caps, env.speed_khz, stream_rate_hz)
    };
    let stream_budget_bytes = match env.caps.kind {
        SampleSourceKind::JLinkHss if stream_rate_hz > 0 => {
            Some(hss_budget(env.speed_khz, stream_rate_hz))
        }
        _ => None,
    };
    let stream_record_cost_bytes: u32 = stream_plan
        .blocks
        .iter()
        .map(|b| b.num_bytes.saturating_add(env.caps.block_overhead_bytes))
        .sum();
    let placement_by_id: BTreeMap<u32, (usize, u32)> =
        map_signal_block_offsets(&stream_plan.blocks, &stream_plan.placements);

    let mut resolved_signals = Vec::with_capacity(resolved_addrs.len());
    for &(idx, addr, size) in &resolved_addrs {
        let intent = &plan.signals[idx];
        if let Some(&(block_index, byte_offset)) = placement_by_id.get(&intent.id) {
            let actual_rate_hz = stream_rate_hz;
            let downgrade_reason = (actual_rate_hz < intent.rate_hz).then(|| {
                format!(
                    "rate capped from {} Hz to {} Hz by probe stream limits",
                    intent.rate_hz, actual_rate_hz
                )
            });
            let time_quality = match env.caps.kind {
                SampleSourceKind::JLinkHss => TimeQuality::TargetSynced {
                    estimated_error_ns: 1_000_000,
                },
                SampleSourceKind::ProbeTimed => TimeQuality::TargetSynced {
                    estimated_error_ns: 250_000,
                },
            };
            resolved_signals.push(ResolvedSignal {
                id: intent.id,
                name: intent.name.clone(),
                expr: intent.expr.clone(),
                unit: intent.unit.clone(),
                addr,
                size,
                requested_rate_hz: intent.rate_hz,
                actual_rate_hz,
                origin: SignalOrigin::HardwareStream {
                    block_index,
                    byte_offset,
                },
                time_quality,
                downgrade_reason,
            });
        } else if !intent.constraint.allow_poll_fallback {
            rejections.push(PlanRejection::HardStreamBudgetExceeded {
                signal: intent.name.clone(),
                reason: format!(
                    "demoted from hardware stream (blocks={}, cost={} B, budget={:?} B) and poll fallback disallowed",
                    stream_plan.blocks.len(),
                    stream_record_cost_bytes,
                    stream_budget_bytes
                ),
            });
        } else {
            if poll_rate < intent.rate_hz && !intent.constraint.allow_rate_downgrade {
                rejections.push(PlanRejection::HardRateUnsupported {
                    signal: intent.name.clone(),
                    requested_hz: intent.rate_hz,
                    max_hz: poll_ceiling,
                });
                continue;
            }
            resolved_signals.push(ResolvedSignal {
                id: intent.id,
                name: intent.name.clone(),
                expr: intent.expr.clone(),
                unit: intent.unit.clone(),
                addr,
                size,
                requested_rate_hz: intent.rate_hz,
                actual_rate_hz: poll_rate,
                origin: SignalOrigin::Polled { rate_hz: poll_rate },
                time_quality: TimeQuality::HostCaptureOnly,
                downgrade_reason: Some(format!(
                    "demoted from hardware stream to host polling at {poll_rate} Hz"
                )),
            });
        }
    }

    let resolved_rtt = admit_rtt_channels(plan, env, &mut rejections);
    let estimated_bytes_per_sec = estimate_storage_rate(&resolved_signals, &resolved_rtt);
    let estimated_window_bytes = plan.trigger_window.as_ref().map_or(0, |w| {
        let total_ms = w.pre_window_ms.saturating_add(w.post_window_ms);
        estimated_bytes_per_sec
            .saturating_mul(total_ms)
            .div_ceil(1000)
    });

    let rate_over = plan
        .storage_budget
        .max_bytes_per_sec
        .is_some_and(|cap| estimated_bytes_per_sec > cap);
    let window_over = plan
        .storage_budget
        .max_total_bytes
        .is_some_and(|cap| estimated_window_bytes > cap);
    if rate_over || window_over {
        rejections.push(PlanRejection::StorageBudgetExceeded {
            estimated_bytes_per_sec,
            estimated_window_bytes,
            budget: plan.storage_budget,
        });
    }

    if !rejections.is_empty() {
        return PlanAdmission::Rejected {
            reasons: rejections,
        };
    }

    let mut resolved = ResolvedPlan {
        plan_digest: String::new(),
        firmware_digest: env.firmware_digest.clone(),
        probe_kind: env.probe_kind.clone(),
        speed_khz: env.speed_khz,
        stream_rate_hz,
        stream_blocks: stream_plan
            .blocks
            .into_iter()
            .map(|b| PlannedReadBlock {
                addr: b.addr,
                num_bytes: b.num_bytes,
            })
            .collect(),
        stream_record_cost_bytes,
        stream_budget_bytes,
        signals: resolved_signals,
        rtt_channels: resolved_rtt,
        trigger_window: plan.trigger_window.clone(),
        storage_budget: plan.storage_budget,
        estimated_bytes_per_sec,
        estimated_window_bytes,
        deferred_layout_verification: env.deferred_layout_verification,
    };
    resolved.plan_digest = resolved.compute_digest();
    PlanAdmission::Admitted {
        plan: Box::new(resolved),
    }
}

fn resolve_static_signal(
    intent: &haltd_run::SignalIntent,
    env: &PlanEnvironment<'_>,
) -> Result<(u32, u32), PlanRejection> {
    let (addr, size) = match (intent.explicit_addr, intent.explicit_size) {
        (Some(addr), Some(size)) if size > 0 => (addr, size),
        _ => {
            let Some(db) = env.symbols else {
                return Err(PlanRejection::MissingElf {
                    signal: intent.name.clone(),
                });
            };
            let leaves = db
                .inspect_leaves_virtual(&intent.expr, env.visualizers)
                .map_err(|_| PlanRejection::MissingSymbol {
                    signal: intent.name.clone(),
                    expr: intent.expr.clone(),
                })?;
            let Some(leaf) = leaves.first() else {
                return Err(PlanRejection::MissingSymbol {
                    signal: intent.name.clone(),
                    expr: intent.expr.clone(),
                });
            };
            (leaf.raw_address, leaf.size.max(1))
        }
    };
    if !env.ram_bounds.is_empty() && !in_ram_bounds(env.ram_bounds, addr, size) {
        return Err(PlanRejection::ForbiddenRegion {
            signal: intent.name.clone(),
            addr,
            size,
        });
    }
    Ok((addr, size))
}

fn in_ram_bounds(bounds: &[(u32, u32)], addr: u32, size: u32) -> bool {
    let start = u64::from(addr);
    let end = start.saturating_add(u64::from(size));
    bounds.iter().any(|&(r_start, r_len)| {
        let lo = u64::from(r_start);
        let hi = lo.saturating_add(u64::from(r_len));
        start >= lo && end <= hi
    })
}

fn choose_stream_rate(
    plan: &CapturePlan,
    env: &PlanEnvironment<'_>,
    rejections: &mut Vec<PlanRejection>,
) -> u32 {
    if plan.signals.is_empty() || env.caps.max_blocks == 0 {
        return 0;
    }
    let max_hz = env.caps.max_freq_hz.max(1);
    let min_hz = env.caps.min_freq_hz.max(MIN_RATE_HZ).min(max_hz);
    let mut target = 0u32;
    for intent in &plan.signals {
        let req = intent.rate_hz.max(1);
        if req > max_hz && !intent.constraint.allow_rate_downgrade {
            rejections.push(PlanRejection::HardRateUnsupported {
                signal: intent.name.clone(),
                requested_hz: req,
                max_hz,
            });
        }
        target = target.max(req.clamp(min_hz, max_hz));
    }
    target
}

fn map_signal_block_offsets(
    blocks: &[probe_api::SampleBlock],
    placements: &[(u32, u32)],
) -> BTreeMap<u32, (usize, u32)> {
    let mut out = BTreeMap::new();
    for &(sig_id, flat_offset) in placements {
        let mut cursor = 0u32;
        for (block_idx, block) in blocks.iter().enumerate() {
            let next = cursor.saturating_add(block.num_bytes);
            if flat_offset >= cursor && flat_offset < next {
                out.insert(sig_id, (block_idx, flat_offset - cursor));
                break;
            }
            cursor = next;
        }
    }
    out
}

fn admit_rtt_channels(
    plan: &CapturePlan,
    env: &PlanEnvironment<'_>,
    rejections: &mut Vec<PlanRejection>,
) -> Vec<ResolvedRttChannel> {
    let mut out = Vec::with_capacity(plan.rtt_channels.len());
    for ch in &plan.rtt_channels {
        if !env.rtt_supported {
            rejections.push(PlanRejection::RttUnsupported {
                channel: ch.channel,
            });
            continue;
        }
        if let Some(max_err) = ch.require_target_sync_error_ns {
            let ok = matches!(
                env.rtt_time_quality,
                TimeQuality::TargetSynced { estimated_error_ns } if estimated_error_ns <= max_err
            );
            if !ok {
                rejections.push(PlanRejection::InsufficientTimeQuality {
                    channel: ch.channel,
                    required_error_ns: max_err,
                    actual: env.rtt_time_quality,
                });
                continue;
            }
        }
        let note = match env.rtt_time_quality {
            TimeQuality::HostCaptureOnly => Some("host capture arrival intervals only".to_owned()),
            TimeQuality::Unknown => Some("time source unknown".to_owned()),
            TimeQuality::TargetSynced { estimated_error_ns } => {
                Some(format!("target synced (+/- {estimated_error_ns} ns)"))
            }
        };
        out.push(ResolvedRttChannel {
            channel: ch.channel,
            name: ch.name.clone(),
            expected_bytes_per_sec: ch.expected_bytes_per_sec,
            time_quality: env.rtt_time_quality,
            note,
        });
    }
    out
}

fn estimate_storage_rate(signals: &[ResolvedSignal], rtt_channels: &[ResolvedRttChannel]) -> u64 {
    let signal_bps: u64 = signals
        .iter()
        .map(|s| u64::from(s.actual_rate_hz).saturating_mul(HLREC3_BYTES_PER_SAMPLE))
        .sum();
    let rtt_bps: u64 = rtt_channels
        .iter()
        .map(|c| u64::from(c.expected_bytes_per_sec))
        .sum();
    signal_bps.saturating_add(rtt_bps)
}

#[cfg(test)]
mod tests {
    use haltd_run::{
        verify_actual_layout, ActualHardwareLayout, DiskFullPolicy, LayoutVerification,
        RttChannelIntent, SignalConstraint, SignalIntent, StorageBudget, TriggerWindowIntent,
    };

    use super::*;

    fn jlink_caps() -> SampleCaps {
        SampleCaps {
            kind: SampleSourceKind::JLinkHss,
            max_blocks: 10,
            max_freq_hz: 1000,
            min_freq_hz: 20,
            word_aligned: true,
            merge_gap_bytes: 32,
            block_overhead_bytes: 8,
            ..SampleCaps::default()
        }
    }

    fn signal_intent(id: u32, name: &str, addr: u32, rate_hz: u32, hard: bool) -> SignalIntent {
        SignalIntent {
            id,
            name: name.to_owned(),
            expr: name.to_owned(),
            unit: Some("A".to_owned()),
            explicit_addr: Some(addr),
            explicit_size: Some(4),
            rate_hz,
            priority: if hard { 10 } else { 0 },
            constraint: SignalConstraint {
                allow_rate_downgrade: !hard,
                allow_poll_fallback: !hard,
                no_implicit_halt: true,
            },
        }
    }

    #[test]
    fn hard_signal_rejects_over_rate_and_budget_while_soft_signal_downgrades() {
        let ram = [(0x2000_0000, 20 * 1024)];
        let env = PlanEnvironment {
            probe_kind: "jlink".to_owned(),
            caps: jlink_caps(),
            speed_khz: 4000,
            symbols: None,
            visualizers: None,
            firmware_digest: Some("fw-blake3-abc".to_owned()),
            ram_bounds: &ram,
            rtt_supported: true,
            rtt_time_quality: TimeQuality::HostCaptureOnly,
            deferred_layout_verification: true,
        };

        // Hard 2 kHz request exceeds 1 kHz J-Link HSS limit -> rejected before touching hardware.
        let hard_over = CapturePlan {
            signals: vec![signal_intent(1, "iq", 0x2000_0100, 2000, true)],
            rtt_channels: Vec::new(),
            trigger_window: None,
            storage_budget: StorageBudget::default(),
        };
        assert!(matches!(
            admit_capture_plan(&hard_over, &env),
            PlanAdmission::Rejected { ref reasons }
                if reasons.iter().any(|r| matches!(r, PlanRejection::HardRateUnsupported { .. }))
        ));

        // 10 contiguous floats @ 1 kHz + soft distant signals exceeding 150 B J-Link HSS budget
        // keep hard signals in HSS and downgrade overflow soft signal to Polled with explanation.
        let mut signals = Vec::new();
        for i in 0..10u32 {
            signals.push(signal_intent(
                i + 1,
                &format!("g_hss_{i}"),
                0x2000_0100 + i * 4,
                1000,
                true,
            ));
        }
        // Add 15 distant soft signals (each 4+8 = 12 B -> > 150 B total) so overflow downgrades to poll.
        for i in 0..15u32 {
            signals.push(signal_intent(
                100 + i,
                &format!("soft_{i}"),
                0x2000_1000 + i * 0x100,
                500,
                false,
            ));
        }
        let mixed = CapturePlan {
            signals,
            rtt_channels: vec![RttChannelIntent {
                channel: 0,
                name: "Terminal".to_owned(),
                expected_bytes_per_sec: 1024,
                require_target_sync_error_ns: None,
            }],
            trigger_window: Some(TriggerWindowIntent {
                label: "overcurrent".to_owned(),
                pre_window_ms: 10_000,
                post_window_ms: 3_000,
            }),
            storage_budget: StorageBudget::default(),
        };
        let PlanAdmission::Admitted { plan } = admit_capture_plan(&mixed, &env) else {
            panic!("expected mixed hard+soft plan to admit");
        };
        assert!(!plan.plan_digest.is_empty());
        assert_eq!(plan.plan_digest, plan.compute_digest());
        assert!(plan.stream_record_cost_bytes <= hss_budget(4000, 1000));
        assert!(plan
            .signals
            .iter()
            .filter(|s| s.id <= 10)
            .all(|s| matches!(s.origin, SignalOrigin::HardwareStream { .. })));
        assert!(plan.signals.iter().any(
            |s| matches!(s.origin, SignalOrigin::Polled { .. }) && s.downgrade_reason.is_some()
        ));

        // Post-start verification catches missing RTT CB or changed blocks.
        let confirmed = verify_actual_layout(
            &plan,
            &ActualHardwareLayout {
                actual_stream_rate_hz: 1000,
                actual_blocks: plan.stream_blocks.clone(),
                rtt_control_block: Some(0x2000_0064),
            },
        );
        assert_eq!(confirmed, LayoutVerification::Confirmed);
        let missing_rtt = verify_actual_layout(
            &plan,
            &ActualHardwareLayout {
                actual_stream_rate_hz: 1000,
                actual_blocks: plan.stream_blocks.clone(),
                rtt_control_block: None,
            },
        );
        assert!(matches!(missing_rtt, LayoutVerification::Mismatch { .. }));
    }

    #[test]
    fn rejects_missing_elf_mmio_unexplained_rtt_time_and_storage_budget() {
        let ram = [(0x2000_0000, 20 * 1024)];
        let env = PlanEnvironment {
            probe_kind: "jlink".to_owned(),
            caps: jlink_caps(),
            speed_khz: 4000,
            symbols: None,
            visualizers: None,
            firmware_digest: None,
            ram_bounds: &ram,
            rtt_supported: true,
            rtt_time_quality: TimeQuality::HostCaptureOnly,
            deferred_layout_verification: false,
        };
        let bad = CapturePlan {
            signals: vec![
                SignalIntent {
                    id: 1,
                    name: "unresolved".to_owned(),
                    expr: "g_pid.kp".to_owned(),
                    unit: None,
                    explicit_addr: None,
                    explicit_size: None,
                    rate_hz: 1000,
                    priority: 0,
                    constraint: SignalConstraint::default(),
                },
                signal_intent(2, "mmio_reg", 0x4001_0800, 100, true),
            ],
            rtt_channels: vec![RttChannelIntent {
                channel: 2,
                name: "can_bus".to_owned(),
                expected_bytes_per_sec: 4096,
                require_target_sync_error_ns: Some(2_000_000),
            }],
            trigger_window: Some(TriggerWindowIntent {
                label: "bus_jitter".to_owned(),
                pre_window_ms: 10_000,
                post_window_ms: 3_000,
            }),
            storage_budget: StorageBudget {
                max_total_bytes: Some(128),
                max_bytes_per_sec: Some(64),
                on_full: DiskFullPolicy::StopRecording,
            },
        };
        let PlanAdmission::Rejected { reasons } = admit_capture_plan(&bad, &env) else {
            panic!("expected rejection");
        };
        assert!(reasons
            .iter()
            .any(|r| matches!(r, PlanRejection::MissingElf { .. })));
        assert!(reasons
            .iter()
            .any(|r| matches!(r, PlanRejection::ForbiddenRegion { .. })));
        assert!(reasons
            .iter()
            .any(|r| matches!(r, PlanRejection::InsufficientTimeQuality { channel: 2, .. })));
    }
}
