//! Pinned pre/post evidence window tracking and immutable window export.

use std::fs;
use std::path::Path;

use crate::format::{read_segment, write_manifest_atomic, RunManifest, MANIFEST_VERSION_V3};
use crate::types::{
    IncompleteReason, PinId, RunCompleteness, RunMetadata, RunResult, SegmentManifestEntry,
    SourceSummary, WindowCoverage,
};

use super::RunState;

pub(super) struct PinTracker {
    pub coverage: WindowCoverage,
    pub finalized: bool,
}

pub(super) fn overlaps(seg_min: Option<i64>, seg_max: Option<i64>, t0: i64, t1: i64) -> bool {
    match (seg_min, seg_max) {
        (Some(lo), Some(hi)) => hi >= t0 && lo <= t1,
        _ => false,
    }
}

impl RunState {
    pub(super) fn register_pin(&mut self, t0: i64, t1: i64) -> RunResult<PinId> {
        let pin_id = PinId(self.next_pin_id);
        self.next_pin_id += 1;
        let missing_pre = self
            .evicted_t_max_ns
            .is_some_and(|evicted_hi| evicted_hi >= t0);
        let segs = self.overlapping_segments(t0, t1);
        self.pins.push(PinTracker {
            coverage: WindowCoverage {
                pin_id,
                planned_start_ns: t0,
                planned_end_ns: t1,
                actual_start_ns: None,
                actual_end_ns: None,
                complete: false,
                missing_pre_window: missing_pre,
                missing_post_window: true,
                segment_seqs: segs,
                sealed_dir: None,
            },
            finalized: false,
        });
        self.advance_pins_locked()?;
        self.sync_manifest(false)?;
        Ok(pin_id)
    }

    pub(super) fn overlapping_segments(&self, t0: i64, t1: i64) -> Vec<u64> {
        let mut seqs = Vec::new();
        for seg in &self.sealed_segments {
            if overlaps(seg.t_min_ns, seg.t_max_ns, t0, t1) {
                seqs.push(seg.seq);
            }
        }
        if let Some(active) = &self.active_segment {
            if overlaps(active.t_min_ns, active.t_max_ns, t0, t1) {
                seqs.push(active.seq);
            }
        }
        seqs
    }

    pub(super) fn advance_pins_locked(&mut self) -> RunResult<()> {
        let observed_max = self.max_observed_t_ns;
        let ready: Vec<usize> = self
            .pins
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                !p.finalized && observed_max.is_some_and(|hi| hi >= p.coverage.planned_end_ns)
            })
            .map(|(idx, _)| idx)
            .collect();
        for idx in 0..self.pins.len() {
            if !self.pins[idx].finalized {
                let (t0, t1) = (
                    self.pins[idx].coverage.planned_start_ns,
                    self.pins[idx].coverage.planned_end_ns,
                );
                for seq in self.overlapping_segments(t0, t1) {
                    if !self.pins[idx].coverage.segment_seqs.contains(&seq) {
                        self.pins[idx].coverage.segment_seqs.push(seq);
                    }
                }
            }
        }
        for idx in ready {
            self.finalize_pin_index(idx, false)?;
        }
        Ok(())
    }

    pub(super) fn finalize_all_pins_locked(&mut self, run_sealing: bool) -> RunResult<()> {
        for idx in 0..self.pins.len() {
            if !self.pins[idx].finalized {
                self.finalize_pin_index(idx, run_sealing)?;
            }
        }
        Ok(())
    }

    fn finalize_pin_index(&mut self, idx: usize, run_sealing: bool) -> RunResult<()> {
        if !run_sealing {
            self.flush_locked(true)?;
            if self
                .active_segment
                .as_ref()
                .is_some_and(|seg| seg.samples > 0)
            {
                self.rotate_active_segment_locked()?;
            }
        }

        let (pin_id, t0, t1, missing_pre) = {
            let cov = &self.pins[idx].coverage;
            (
                cov.pin_id,
                cov.planned_start_ns,
                cov.planned_end_ns,
                cov.missing_pre_window,
            )
        };
        let mut seg_entries = Vec::new();
        let mut actual_min: Option<i64> = None;
        let mut actual_max: Option<i64> = None;
        for seg in &self.sealed_segments {
            if !overlaps(seg.t_min_ns, seg.t_max_ns, t0, t1) {
                continue;
            }
            let decoded = read_segment(&self.config.dir.join(&seg.file))?;
            let mut matched = false;
            for item in &decoded.batches {
                for s in &item.batch.samples {
                    if s.host_capture_ns >= t0 && s.host_capture_ns <= t1 {
                        matched = true;
                        actual_min = Some(
                            actual_min.map_or(s.host_capture_ns, |p| p.min(s.host_capture_ns)),
                        );
                        actual_max = Some(
                            actual_max.map_or(s.host_capture_ns, |p| p.max(s.host_capture_ns)),
                        );
                    }
                }
            }
            if matched {
                seg_entries.push(seg.clone());
            }
        }

        let missing_post = self.max_observed_t_ns.is_none_or(|hi| hi < t1);
        let complete = !missing_pre && !missing_post && actual_min.is_some();
        let pin_dir = self
            .config
            .dir
            .join("pins")
            .join(format!("pin_{:04}", pin_id.0));
        let finalized_coverage = WindowCoverage {
            pin_id,
            planned_start_ns: t0,
            planned_end_ns: t1,
            actual_start_ns: actual_min,
            actual_end_ns: actual_max,
            complete,
            missing_pre_window: missing_pre,
            missing_post_window: missing_post,
            segment_seqs: seg_entries.iter().map(|s| s.seq).collect(),
            sealed_dir: Some(pin_dir.clone()),
        };
        write_pinned_window_dir(
            &self.config.dir,
            &pin_dir,
            &self.metadata,
            &self.source_summaries(),
            &finalized_coverage,
            &seg_entries,
        )?;

        let tracker = &mut self.pins[idx];
        tracker.coverage = finalized_coverage;
        tracker.finalized = true;
        Ok(())
    }
}

fn write_pinned_window_dir(
    run_dir: &Path,
    pin_dir: &Path,
    metadata: &RunMetadata,
    sources: &[SourceSummary],
    coverage: &WindowCoverage,
    segments: &[SegmentManifestEntry],
) -> RunResult<()> {
    fs::create_dir_all(pin_dir)?;
    for seg in segments {
        fs::copy(run_dir.join(&seg.file), pin_dir.join(&seg.file))?;
    }
    let completeness = if coverage.complete {
        RunCompleteness::Sealed
    } else {
        let mut reasons = Vec::new();
        if coverage.missing_pre_window {
            reasons.push(IncompleteReason::PreWindowTruncated);
        }
        if coverage.missing_post_window {
            reasons.push(IncompleteReason::PostWindowTruncated);
        }
        RunCompleteness::Incomplete { reasons }
    };
    let manifest = RunManifest {
        format_version: MANIFEST_VERSION_V3,
        sealed_marker: true,
        metadata: metadata.clone(),
        completeness,
        planned_window_ns: Some((coverage.planned_start_ns, coverage.planned_end_ns)),
        sources: sources.to_vec(),
        segments: segments.to_vec(),
        pinned_windows: vec![coverage.clone()],
        rtt_channels: Vec::new(),
        clock_segments: Vec::new(),
        fault_cards: Vec::new(),
        missing_resources: Vec::new(),
    };
    write_manifest_atomic(pin_dir, &manifest)
}
