//! Anchor resolution and relative-time signal comparison helpers for multi-run diffs.

use haltd_run::{BoundaryKind, OpenedRun, SamplePoint, SampleValue, SourceDesc};

use crate::asof::{asof_backward, AlignMatch, AlignQuery, ReferenceSample};
use crate::diff::{
    AnchorBoundaryKind, DiffAnchor, DiffRejectReason, ResolvedAnchorSide, SignalDiffSummary,
};
use crate::extract::infer_epoch;
use crate::schema::EvidenceRef;

pub(super) struct SignalCompareCtx<'a> {
    pub(super) left: &'a OpenedRun,
    pub(super) right: &'a OpenedRun,
    pub(super) left_src: &'a SourceDesc,
    pub(super) right_src: &'a SourceDesc,
    pub(super) left_anchor: i64,
    pub(super) right_anchor: i64,
    pub(super) overlap: Option<(i64, i64)>,
    pub(super) tolerance_ns: i64,
}

pub(super) fn resolve_anchors(
    left: &OpenedRun,
    right: &OpenedRun,
    anchor: &DiffAnchor,
) -> Result<(ResolvedAnchorSide, ResolvedAnchorSide), DiffRejectReason> {
    match anchor {
        DiffAnchor::ExplicitTimestamp {
            left_t_ns,
            right_t_ns,
            rationale,
        } => {
            if rationale.trim().is_empty() {
                return Err(DiffRejectReason::MissingCommonAnchor {
                    detail: "explicit timestamp anchor requires a non-empty rationale".to_owned(),
                });
            }
            Ok((
                make_anchor_side(left, *left_t_ns, None, None),
                make_anchor_side(right, *right_t_ns, None, None),
            ))
        }
        DiffAnchor::FaultCard { exception } => {
            let l = find_fault_anchor(left, *exception)?;
            let r = find_fault_anchor(right, *exception)?;
            Ok((l, r))
        }
        DiffAnchor::Boundary { boundary } => {
            let l = find_boundary_anchor(left, *boundary)?;
            let r = find_boundary_anchor(right, *boundary)?;
            Ok((l, r))
        }
        DiffAnchor::ThresholdCrossing {
            signal,
            threshold,
            rising,
        } => {
            let l = find_threshold_anchor(left, signal, *threshold, *rising)?;
            let r = find_threshold_anchor(right, signal, *threshold, *rising)?;
            Ok((l, r))
        }
    }
}

fn find_fault_anchor(
    run: &OpenedRun,
    exception: Option<u32>,
) -> Result<ResolvedAnchorSide, DiffRejectReason> {
    let card = run
        .fault_cards()
        .iter()
        .find(|c| exception.is_none_or(|e| c.exception == e))
        .ok_or_else(|| DiffRejectReason::MissingCommonAnchor {
            detail: format!(
                "run {} has no matching fault card (exception={exception:?})",
                run.summary().run_id
            ),
        })?;
    Ok(make_anchor_side(run, card.observed_host_ns, None, None))
}

fn find_boundary_anchor(
    run: &OpenedRun,
    kind: AnchorBoundaryKind,
) -> Result<ResolvedAnchorSide, DiffRejectReason> {
    let ev = run
        .boundaries()
        .into_iter()
        .find(|b| match kind {
            AnchorBoundaryKind::Reset => matches!(b.kind, BoundaryKind::Reset),
            AnchorBoundaryKind::Stop => matches!(b.kind, BoundaryKind::Stop),
        })
        .ok_or_else(|| DiffRejectReason::MissingCommonAnchor {
            detail: format!(
                "run {} has no matching {kind:?} boundary",
                run.summary().run_id
            ),
        })?;
    Ok(make_anchor_side(run, ev.host_time_ns, None, Some(ev.seq)))
}

fn find_threshold_anchor(
    run: &OpenedRun,
    signal: &str,
    threshold: f64,
    rising: bool,
) -> Result<ResolvedAnchorSide, DiffRejectReason> {
    let src = run
        .sources()
        .iter()
        .find(|s| s.name == signal)
        .ok_or_else(|| DiffRejectReason::MissingCommonAnchor {
            detail: format!(
                "run {} missing anchor signal {signal:?}",
                run.summary().run_id
            ),
        })?;
    let mut pts = collect_signal_points(run, src);
    pts.sort_by_key(|p| (p.host_capture_ns, p.source_seq));
    let mut prev: Option<f64> = None;
    for pt in pts {
        if let SampleValue::Value(v) = pt.value {
            let crossed = match prev {
                Some(p) if rising => p < threshold && v >= threshold,
                Some(p) => p > threshold && v <= threshold,
                None if rising => v >= threshold,
                None => v <= threshold,
            };
            if crossed {
                return Ok(make_anchor_side(
                    run,
                    pt.host_capture_ns,
                    Some(src.id.0),
                    Some(pt.source_seq),
                ));
            }
            prev = Some(v);
        }
    }
    Err(DiffRejectReason::MissingCommonAnchor {
        detail: format!(
            "run {} signal {signal:?} never crossed threshold {threshold}",
            run.summary().run_id
        ),
    })
}

fn make_anchor_side(
    run: &OpenedRun,
    anchor_t_ns: i64,
    source_id: Option<u32>,
    source_seq: Option<u64>,
) -> ResolvedAnchorSide {
    let summary = run.summary();
    ResolvedAnchorSide {
        run_id: summary.run_id.clone(),
        anchor_t_ns,
        firmware_digest: summary.firmware_digest.clone(),
        completeness: summary.completeness.clone(),
        time_quality: summary.time_quality,
        evidence: EvidenceRef {
            run_id: Some(summary.run_id.clone()),
            channel: None,
            source_id,
            byte_offset_start: None,
            byte_offset_end: None,
            source_seq,
            host_capture_ns: Some(anchor_t_ns),
            time_quality: summary.time_quality,
        },
    }
}

fn collect_signal_points(run: &OpenedRun, src: &SourceDesc) -> Vec<SamplePoint> {
    let mut pts = Vec::new();
    for batch in run.batches() {
        if batch.source_id == src.id {
            pts.extend_from_slice(&batch.samples);
        }
    }
    pts.sort_by_key(|p| (p.host_capture_ns, p.source_seq));
    pts
}

pub(super) fn compare_signal(ctx: &SignalCompareCtx<'_>) -> SignalDiffSummary {
    let left_pts = collect_signal_points(ctx.left, ctx.left_src);
    let right_pts = collect_signal_points(ctx.right, ctx.right_src);
    let left_segs = ctx.left.clock_segments();
    let right_segs = ctx.right.clock_segments();

    // Rebase both sides onto relative anchor time for AsOf comparison.
    let mut queries = Vec::new();
    let mut left_filtered = Vec::new();
    for pt in left_pts {
        let rel = pt.host_capture_ns.saturating_sub(ctx.left_anchor);
        if ctx.overlap.is_some_and(|(lo, hi)| rel < lo || rel > hi) {
            continue;
        }
        queries.push(AlignQuery {
            t_ns: rel,
            clock_epoch: infer_epoch(left_segs, pt.host_capture_ns),
            time_quality: ctx.left_src.time_quality,
        });
        left_filtered.push((rel, pt));
    }

    let right_refs: Vec<ReferenceSample> = right_pts
        .into_iter()
        .map(|mut pt| {
            let epoch = infer_epoch(right_segs, pt.host_capture_ns);
            pt.host_capture_ns = pt.host_capture_ns.saturating_sub(ctx.right_anchor);
            ReferenceSample {
                point: pt,
                clock_epoch: epoch,
            }
        })
        .collect();

    let mut right_boundaries = ctx.right.boundaries();
    for b in &mut right_boundaries {
        b.host_time_ns = b.host_time_ns.saturating_sub(ctx.right_anchor);
    }

    let matches = asof_backward(
        &queries,
        &right_refs,
        &right_boundaries,
        Some(ctx.right_src.id),
        ctx.tolerance_ns,
    );

    let mut compared_points = 0usize;
    let mut unmatched_points = 0usize;
    let mut sum_delta = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut max_abs_delta = 0.0f64;
    let mut peak_left: Option<f64> = None;
    let mut peak_right: Option<f64> = None;
    let mut peak_rel: Option<i64> = None;
    let mut peak_ev: Vec<EvidenceRef> = Vec::new();

    for ((rel, lpt), m) in left_filtered.iter().zip(matches.iter()) {
        let SampleValue::Value(lv) = lpt.value else {
            unmatched_points += 1;
            continue;
        };
        let AlignMatch::Matched {
            value: rv,
            ref_t_ns: r_rel,
            ref_seq: r_seq,
            ..
        } = *m
        else {
            unmatched_points += 1;
            continue;
        };
        let delta = rv - lv;
        let abs_delta = delta.abs();
        compared_points += 1;
        sum_delta += delta;
        sum_sq += delta * delta;
        if peak_left.is_none_or(|p| lv.abs() > p.abs()) {
            peak_left = Some(lv);
        }
        if peak_right.is_none_or(|p| rv.abs() > p.abs()) {
            peak_right = Some(rv);
        }
        if abs_delta >= max_abs_delta {
            max_abs_delta = abs_delta;
            peak_rel = Some(*rel);
            peak_ev = vec![
                EvidenceRef {
                    run_id: Some(ctx.left.summary().run_id.clone()),
                    channel: None,
                    source_id: Some(ctx.left_src.id.0),
                    byte_offset_start: None,
                    byte_offset_end: None,
                    source_seq: Some(lpt.source_seq),
                    host_capture_ns: Some(lpt.host_capture_ns),
                    time_quality: ctx.left_src.time_quality,
                },
                EvidenceRef {
                    run_id: Some(ctx.right.summary().run_id.clone()),
                    channel: None,
                    source_id: Some(ctx.right_src.id.0),
                    byte_offset_start: None,
                    byte_offset_end: None,
                    source_seq: Some(r_seq),
                    host_capture_ns: Some(r_rel.saturating_add(ctx.right_anchor)),
                    time_quality: ctx.right_src.time_quality,
                },
            ];
        }
    }

    let mean_delta = if compared_points > 0 {
        sum_delta / compared_points as f64
    } else {
        0.0
    };
    let rms_delta = if compared_points > 0 {
        (sum_sq / compared_points as f64).sqrt()
    } else {
        0.0
    };

    SignalDiffSummary {
        signal: ctx.left_src.name.clone(),
        unit: ctx.left_src.unit.clone(),
        compared_points,
        unmatched_points,
        max_abs_delta,
        rms_delta,
        mean_delta,
        peak_left,
        peak_right,
        peak_delta_rel_ns: peak_rel,
        peak_evidence: peak_ev,
    }
}
