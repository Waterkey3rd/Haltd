//! Bounded backward AsOf and bounded linear alignment with discontinuity fencing.
//!
//! Shared pure functions usable by both Query and Transform execution paths.
//! Alignment NEVER bridges across continuity-breaking boundaries (`Gap`, `Reset`,
//! `ClockReanchor`, `BuildChanged`) and NEVER crosses clock epochs.

use haltd_run::{BoundaryEvent, BoundaryKind, SamplePoint, SampleValue, SourceId, TimeQuality};
use serde::{Deserialize, Serialize};

/// Why a query timestamp could not be aligned to the reference track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AlignMissingReason {
    NoPriorSample,
    NoFollowingSample,
    ExceededTolerance,
    ExceededMaxGap,
    CrossedBoundary,
    CrossedClockEpoch,
    InvalidOrMissingSample,
}

/// One aligned lookup outcome for a query point.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AlignMatch {
    Matched {
        value: f64,
        ref_t_ns: i64,
        skew_ns: i64,
        ref_seq: u64,
    },
    Interpolated {
        value: f64,
        left_t_ns: i64,
        right_t_ns: i64,
        gap_ns: i64,
    },
    Missing {
        reason: AlignMissingReason,
    },
}

/// One query timestamp carrying its clock epoch and precision metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlignQuery {
    pub t_ns: i64,
    pub clock_epoch: u64,
    pub time_quality: TimeQuality,
}

/// Reference sample carrying clock epoch so cross-epoch alignment is explicitly fenced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReferenceSample {
    pub point: SamplePoint,
    pub clock_epoch: u64,
}

/// Collect sorted timestamps of continuity-breaking boundaries affecting `source_id`.
pub fn discontinuity_times(boundaries: &[BoundaryEvent], source_id: Option<SourceId>) -> Vec<i64> {
    let mut times: Vec<i64> = boundaries
        .iter()
        .filter(|b| b.kind.breaks_continuity() && boundary_affects_source(&b.kind, source_id))
        .map(|b| b.host_time_ns)
        .collect();
    times.sort_unstable();
    times.dedup();
    times
}

fn boundary_affects_source(kind: &BoundaryKind, source_id: Option<SourceId>) -> bool {
    match kind {
        BoundaryKind::Gap {
            source_id: Some(sid),
            ..
        } => source_id.is_none_or(|target| target == *sid),
        _ => true,
    }
}

fn has_boundary_between(breaks: &[i64], t_lo: i64, t_hi: i64) -> bool {
    // A boundary strictly after `t_lo` and at or before `t_hi` breaks continuity across [t_lo, t_hi].
    let idx = breaks.partition_point(|&t| t <= t_lo);
    breaks.get(idx).is_some_and(|&t| t <= t_hi)
}

/// Bounded backward AsOf join: for each query, find the latest reference sample
/// with `ref.t <= query.t` and `query.t - ref.t <= tolerance_ns`, in the same
/// clock epoch and without any continuity-breaking boundary in `(ref.t, query.t]`.
pub fn asof_backward(
    queries: &[AlignQuery],
    reference: &[ReferenceSample],
    boundaries: &[BoundaryEvent],
    ref_source_id: Option<SourceId>,
    tolerance_ns: i64,
) -> Vec<AlignMatch> {
    let tolerance_ns = tolerance_ns.max(0);
    let mut sorted_ref: Vec<ReferenceSample> = reference.to_vec();
    sorted_ref.sort_by_key(|r| (r.point.host_capture_ns, r.point.source_seq));
    let breaks = discontinuity_times(boundaries, ref_source_id);

    queries
        .iter()
        .map(|q| match_asof_single(*q, &sorted_ref, &breaks, tolerance_ns))
        .collect()
}

fn match_asof_single(
    query: AlignQuery,
    sorted_ref: &[ReferenceSample],
    breaks: &[i64],
    tolerance_ns: i64,
) -> AlignMatch {
    let pos = sorted_ref.partition_point(|r| r.point.host_capture_ns <= query.t_ns);
    if pos == 0 {
        return AlignMatch::Missing {
            reason: AlignMissingReason::NoPriorSample,
        };
    }
    let cand = sorted_ref[pos - 1];
    if cand.clock_epoch != query.clock_epoch {
        return AlignMatch::Missing {
            reason: AlignMissingReason::CrossedClockEpoch,
        };
    }
    if has_boundary_between(breaks, cand.point.host_capture_ns, query.t_ns) {
        return AlignMatch::Missing {
            reason: AlignMissingReason::CrossedBoundary,
        };
    }
    let skew = query.t_ns.saturating_sub(cand.point.host_capture_ns);
    if skew > tolerance_ns {
        return AlignMatch::Missing {
            reason: AlignMissingReason::ExceededTolerance,
        };
    }
    match cand.point.value {
        SampleValue::Value(v) if v.is_finite() => AlignMatch::Matched {
            value: v,
            ref_t_ns: cand.point.host_capture_ns,
            skew_ns: skew,
            ref_seq: cand.point.source_seq,
        },
        _ => AlignMatch::Missing {
            reason: AlignMissingReason::InvalidOrMissingSample,
        },
    }
}

/// Bounded linear interpolation: requires both left (`t_l <= q.t`) and right
/// (`t_r >= q.t`) finite samples in the same clock epoch, with `t_r - t_l <= max_gap_ns`
/// and no continuity-breaking boundary inside `(t_l, t_r]`. Never extrapolates.
pub fn align_linear_bounded(
    queries: &[AlignQuery],
    reference: &[ReferenceSample],
    boundaries: &[BoundaryEvent],
    ref_source_id: Option<SourceId>,
    max_gap_ns: i64,
) -> Vec<AlignMatch> {
    let max_gap_ns = max_gap_ns.max(0);
    let mut sorted_ref: Vec<ReferenceSample> = reference.to_vec();
    sorted_ref.sort_by_key(|r| (r.point.host_capture_ns, r.point.source_seq));
    let breaks = discontinuity_times(boundaries, ref_source_id);

    queries
        .iter()
        .map(|q| match_linear_single(*q, &sorted_ref, &breaks, max_gap_ns))
        .collect()
}

fn match_linear_single(
    query: AlignQuery,
    sorted_ref: &[ReferenceSample],
    breaks: &[i64],
    max_gap_ns: i64,
) -> AlignMatch {
    let right_idx = sorted_ref.partition_point(|r| r.point.host_capture_ns < query.t_ns);
    // Exact timestamp hit: return directly without requiring an additional right sample.
    if let Some(&exact) = sorted_ref.get(right_idx) {
        if exact.point.host_capture_ns == query.t_ns {
            if exact.clock_epoch != query.clock_epoch {
                return AlignMatch::Missing {
                    reason: AlignMissingReason::CrossedClockEpoch,
                };
            }
            return match exact.point.value {
                SampleValue::Value(v) if v.is_finite() => AlignMatch::Matched {
                    value: v,
                    ref_t_ns: exact.point.host_capture_ns,
                    skew_ns: 0,
                    ref_seq: exact.point.source_seq,
                },
                _ => AlignMatch::Missing {
                    reason: AlignMissingReason::InvalidOrMissingSample,
                },
            };
        }
    }
    if right_idx == 0 {
        return AlignMatch::Missing {
            reason: AlignMissingReason::NoPriorSample,
        };
    }
    let Some(&right) = sorted_ref.get(right_idx) else {
        return AlignMatch::Missing {
            reason: AlignMissingReason::NoFollowingSample,
        };
    };
    let left = sorted_ref[right_idx - 1];
    if left.clock_epoch != query.clock_epoch || right.clock_epoch != query.clock_epoch {
        return AlignMatch::Missing {
            reason: AlignMissingReason::CrossedClockEpoch,
        };
    }
    if has_boundary_between(
        breaks,
        left.point.host_capture_ns,
        right.point.host_capture_ns,
    ) {
        return AlignMatch::Missing {
            reason: AlignMissingReason::CrossedBoundary,
        };
    }
    let gap = right
        .point
        .host_capture_ns
        .saturating_sub(left.point.host_capture_ns);
    if gap <= 0 || gap > max_gap_ns {
        return AlignMatch::Missing {
            reason: AlignMissingReason::ExceededMaxGap,
        };
    }
    let (SampleValue::Value(vl), SampleValue::Value(vr)) = (left.point.value, right.point.value)
    else {
        return AlignMatch::Missing {
            reason: AlignMissingReason::InvalidOrMissingSample,
        };
    };
    if !vl.is_finite() || !vr.is_finite() {
        return AlignMatch::Missing {
            reason: AlignMissingReason::InvalidOrMissingSample,
        };
    }
    let frac = (query.t_ns.saturating_sub(left.point.host_capture_ns)) as f64 / gap as f64;
    AlignMatch::Interpolated {
        value: vl + (vr - vl) * frac,
        left_t_ns: left.point.host_capture_ns,
        right_t_ns: right.point.host_capture_ns,
        gap_ns: gap,
    }
}
