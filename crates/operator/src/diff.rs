//! Multi-run anchored diff comparison for offline CLI, WebUI, and CI.
//!
//! Enforces roadmap §3 and §6.3 invariants:
//! - Never aligns two boots by raw absolute wall-clock timestamps.
//! - Requires a verified common anchor (fault card, boundary, external stimulus threshold,
//!   or explicitly justified timestamp pair) and rejects if absent.
//! - Checks signal units, time quality / precision budget, and actual overlapping window.
//! - Attaches provenance `EvidenceRef`s and explicitly states correlation is not causation.

mod anchor;

use std::collections::BTreeMap;

use haltd_run::{OpenedRun, RunCompleteness, SourceDesc, TimeQuality};
use serde::{Deserialize, Serialize};

use crate::schema::EvidenceRef;
use anchor::{compare_signal, resolve_anchors, SignalCompareCtx};

/// Boundary kinds eligible as a common comparison anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnchorBoundaryKind {
    Reset,
    Stop,
}

/// How two independent runs are anchored onto a common relative timeline (`t_rel = t - anchor`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DiffAnchor {
    /// Anchor both runs to their first matching fault card (optionally filtered by exception number).
    FaultCard {
        #[serde(default)]
        exception: Option<u32>,
    },
    /// Anchor both runs to the first matching boundary (`Reset` or `Stop`).
    Boundary { boundary: AnchorBoundaryKind },
    /// Anchor both runs to the first threshold crossing of a shared external stimulus signal.
    ThresholdCrossing {
        signal: String,
        threshold: f64,
        #[serde(default = "default_rising")]
        rising: bool,
    },
    /// Explicit human-provided anchor timestamps with required written rationale.
    ExplicitTimestamp {
        left_t_ns: i64,
        right_t_ns: i64,
        rationale: String,
    },
}

fn default_rising() -> bool {
    true
}

/// Request parameters for comparing two offline runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRequest {
    pub anchor: DiffAnchor,
    /// Optional subset of signal names to compare (empty = all shared signal names).
    #[serde(default)]
    pub signals: Vec<String>,
    /// Maximum relative-time skew allowed when aligning right samples to left samples.
    #[serde(default = "default_tolerance_ns")]
    pub tolerance_ns: i64,
    /// Optional relative window `[start_rel_ns, end_rel_ns]` around the anchor.
    #[serde(default)]
    pub relative_window_ns: Option<(i64, i64)>,
    /// Optional maximum combined timing error budget (e.g. 2_000_000 ns for 2 ms claims).
    #[serde(default)]
    pub require_max_error_ns: Option<u64>,
}

fn default_tolerance_ns() -> i64 {
    2_000_000
}

/// Why a multi-run comparison was refused rather than producing misleading numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DiffRejectReason {
    MissingCommonAnchor {
        detail: String,
    },
    UnitMismatch {
        signal: String,
        left_unit: Option<String>,
        right_unit: Option<String>,
    },
    InsufficientTimeEvidence {
        required_max_error_ns: u64,
        left_quality: TimeQuality,
        right_quality: TimeQuality,
    },
    NoSharedSignals,
}

/// Resolved anchor location on one side of a diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAnchorSide {
    pub run_id: String,
    pub anchor_t_ns: i64,
    pub firmware_digest: Option<String>,
    pub completeness: RunCompleteness,
    pub time_quality: TimeQuality,
    pub evidence: EvidenceRef,
}

/// Quantitative comparison summary for one shared signal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalDiffSummary {
    pub signal: String,
    pub unit: Option<String>,
    pub compared_points: usize,
    pub unmatched_points: usize,
    pub max_abs_delta: f64,
    pub rms_delta: f64,
    pub mean_delta: f64,
    pub peak_left: Option<f64>,
    pub peak_right: Option<f64>,
    pub peak_delta_rel_ns: Option<i64>,
    pub peak_evidence: Vec<EvidenceRef>,
}

/// Outcome status of a diff comparison.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum DiffStatus {
    Compared,
    Rejected { reason: DiffRejectReason },
}

/// Canonical multi-run diff report shared across CLI, preview RPC (WebUI), and CI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffReport {
    pub status: DiffStatus,
    pub left_run_id: String,
    pub right_run_id: String,
    pub left_anchor: Option<ResolvedAnchorSide>,
    pub right_anchor: Option<ResolvedAnchorSide>,
    pub overlap_relative_window_ns: Option<(i64, i64)>,
    pub signals: Vec<SignalDiffSummary>,
    pub warnings: Vec<String>,
    /// Always `true`: aligned differences report correlation, never automatic causality.
    pub correlation_not_causation: bool,
    pub note: String,
}

/// Compare two sealed/opened runs using an explicit anchor and strict semantic checks.
pub fn compare_runs(left: &OpenedRun, right: &OpenedRun, req: &DiffRequest) -> DiffReport {
    let left_id = left.summary().run_id.clone();
    let right_id = right.summary().run_id.clone();

    let (left_anchor, right_anchor) = match resolve_anchors(left, right, &req.anchor) {
        Ok(pair) => pair,
        Err(reason) => return rejected_report(left_id, right_id, reason),
    };

    if let Some(req_err) = req.require_max_error_ns {
        if let Err(reason) = check_time_precision(
            req_err,
            left.summary().time_quality,
            right.summary().time_quality,
        ) {
            return rejected_report(left_id, right_id, reason);
        }
    }

    let left_map: BTreeMap<&str, &SourceDesc> = left
        .sources()
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let right_map: BTreeMap<&str, &SourceDesc> = right
        .sources()
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();

    let candidate_names: Vec<String> = if req.signals.is_empty() {
        left_map
            .keys()
            .filter(|k| right_map.contains_key(*k))
            .map(|k| (*k).to_owned())
            .collect()
    } else {
        req.signals.clone()
    };

    if candidate_names.is_empty() {
        return rejected_report(left_id, right_id, DiffRejectReason::NoSharedSignals);
    }

    for name in &candidate_names {
        let Some(ls) = left_map.get(name.as_str()) else {
            return rejected_report(left_id, right_id, DiffRejectReason::NoSharedSignals);
        };
        let Some(rs) = right_map.get(name.as_str()) else {
            return rejected_report(left_id, right_id, DiffRejectReason::NoSharedSignals);
        };
        if ls.unit != rs.unit {
            return rejected_report(
                left_id,
                right_id,
                DiffRejectReason::UnitMismatch {
                    signal: name.clone(),
                    left_unit: ls.unit.clone(),
                    right_unit: rs.unit.clone(),
                },
            );
        }
        if let Some(req_err) = req.require_max_error_ns {
            if let Err(reason) = check_time_precision(req_err, ls.time_quality, rs.time_quality) {
                return rejected_report(left_id, right_id, reason);
            }
        }
    }

    let mut warnings = Vec::new();
    if !matches!(left.summary().completeness, RunCompleteness::Sealed) {
        warnings.push(format!(
            "left run {} is not sealed ({:?}); comparison reflects partial evidence",
            left_id,
            left.summary().completeness
        ));
    }
    if !matches!(right.summary().completeness, RunCompleteness::Sealed) {
        warnings.push(format!(
            "right run {} is not sealed ({:?}); comparison reflects partial evidence",
            right_id,
            right.summary().completeness
        ));
    }

    let overlap = compute_overlap_window(
        left.summary().actual_bounds_ns,
        left_anchor.anchor_t_ns,
        right.summary().actual_bounds_ns,
        right_anchor.anchor_t_ns,
        req.relative_window_ns,
    );

    let mut signal_diffs = Vec::with_capacity(candidate_names.len());
    for name in &candidate_names {
        if let (Some(ls), Some(rs)) = (left_map.get(name.as_str()), right_map.get(name.as_str())) {
            signal_diffs.push(compare_signal(&SignalCompareCtx {
                left,
                right,
                left_src: ls,
                right_src: rs,
                left_anchor: left_anchor.anchor_t_ns,
                right_anchor: right_anchor.anchor_t_ns,
                overlap,
                tolerance_ns: req.tolerance_ns,
            }));
        }
    }

    DiffReport {
        status: DiffStatus::Compared,
        left_run_id: left_id,
        right_run_id: right_id,
        left_anchor: Some(left_anchor),
        right_anchor: Some(right_anchor),
        overlap_relative_window_ns: overlap,
        signals: signal_diffs,
        warnings,
        correlation_not_causation: true,
        note: "Anchored relative-time comparison; correlation does not establish causation."
            .to_owned(),
    }
}

fn rejected_report(left_id: String, right_id: String, reason: DiffRejectReason) -> DiffReport {
    DiffReport {
        status: DiffStatus::Rejected { reason },
        left_run_id: left_id,
        right_run_id: right_id,
        left_anchor: None,
        right_anchor: None,
        overlap_relative_window_ns: None,
        signals: Vec::new(),
        warnings: Vec::new(),
        correlation_not_causation: true,
        note: "Comparison refused: strict anchor, unit, or timing-precision preconditions not met."
            .to_owned(),
    }
}

fn check_time_precision(
    required_max_error_ns: u64,
    left_quality: TimeQuality,
    right_quality: TimeQuality,
) -> Result<(), DiffRejectReason> {
    let ok = match (left_quality, right_quality) {
        (
            TimeQuality::TargetSynced {
                estimated_error_ns: le,
            },
            TimeQuality::TargetSynced {
                estimated_error_ns: re,
            },
        ) => le.saturating_add(re) <= required_max_error_ns,
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(DiffRejectReason::InsufficientTimeEvidence {
            required_max_error_ns,
            left_quality,
            right_quality,
        })
    }
}

fn compute_overlap_window(
    left_bounds: Option<(i64, i64)>,
    left_anchor: i64,
    right_bounds: Option<(i64, i64)>,
    right_anchor: i64,
    requested: Option<(i64, i64)>,
) -> Option<(i64, i64)> {
    let (l0, l1) = left_bounds?;
    let (r0, r1) = right_bounds?;
    let mut lo = (l0 - left_anchor).max(r0 - right_anchor);
    let mut hi = (l1 - left_anchor).min(r1 - right_anchor);
    if let Some((req_lo, req_hi)) = requested {
        lo = lo.max(req_lo);
        hi = hi.min(req_hi);
    }
    (lo <= hi).then_some((lo, hi))
}
