//! Boardless read-only run reopen, O(1) manifest summary, and digest verification.

use std::path::Path;
use std::sync::Arc;

use crate::format::{hash_file, read_manifest, read_segment, RunManifest};
use crate::types::{
    Batch, BoundaryEvent, IncompleteReason, QualitySnapshot, Revision, RunCompleteness, RunError,
    RunResult, RunSummary, SourceDesc, SourceQuality,
};

impl RunManifest {
    pub(crate) fn into_summary(self) -> RunSummary {
        let total_samples = self.segments.iter().map(|s| s.samples).sum();
        let lo = self.segments.iter().filter_map(|s| s.t_min_ns).min();
        let hi = self.segments.iter().filter_map(|s| s.t_max_ns).max();
        RunSummary {
            run_id: self.metadata.run_id,
            format_version: self.format_version,
            completeness: self.completeness,
            firmware_digest: self.metadata.firmware_digest,
            resolved_plan_digest: self.metadata.resolved_plan_digest,
            time_quality: self.metadata.time_quality,
            created_host_ns: self.metadata.created_host_ns,
            planned_window_ns: self.planned_window_ns,
            actual_bounds_ns: lo.zip(hi),
            total_samples,
            sources: self.sources,
            segments: self.segments,
            pinned_windows: self.pinned_windows,
        }
    }
}

/// Offline read-only run opened without hardware or probe crates.
#[derive(Clone, Debug)]
pub struct OpenedRun {
    summary: RunSummary,
    sources: Vec<SourceDesc>,
    batches: Vec<(Revision, Batch)>,
    boundaries: Vec<(Revision, BoundaryEvent)>,
    revision: Revision,
}

impl OpenedRun {
    /// Read run summary strictly from `run_manifest.json` in O(1) without scanning segment data.
    pub fn read_summary(dir: &Path) -> RunResult<RunSummary> {
        let mut manifest = read_manifest(dir)?;
        if !manifest.sealed_marker && matches!(manifest.completeness, RunCompleteness::Active) {
            manifest.completeness = RunCompleteness::Incomplete {
                reasons: vec![IncompleteReason::MissingSealMarker],
            };
        }
        Ok(manifest.into_summary())
    }

    /// Reopen an `HLREC v3` run directory read-only, verifying `blake3` digests of sealed
    /// segments and classifying unsealed/truncated runs as incomplete without modifying files.
    pub fn open(dir: &Path) -> RunResult<Arc<Self>> {
        let manifest = read_manifest(dir)?;
        let mut reasons = Vec::new();
        if !manifest.sealed_marker {
            reasons.push(IncompleteReason::MissingSealMarker);
        }
        let mut dropped_tail_total = 0u64;
        let mut sources = Vec::new();
        let mut batches = Vec::new();
        let mut boundaries = Vec::new();
        let mut max_rev = Revision(0);

        for seg in &manifest.segments {
            let seg_path = dir.join(&seg.file);
            if !seg_path.is_file() {
                reasons.push(IncompleteReason::MissingSegment { seq: seg.seq });
                continue;
            }
            if seg.sealed {
                let actual = hash_file(&seg_path)?;
                if actual != seg.blake3_hex {
                    return Err(RunError::DigestMismatch {
                        segment: seg.seq,
                        expected: seg.blake3_hex.clone(),
                        actual,
                    });
                }
            }
            let decoded = read_segment(&seg_path)?;
            if decoded.dropped_tail_bytes > 0 {
                dropped_tail_total = dropped_tail_total.saturating_add(decoded.dropped_tail_bytes);
                reasons.push(IncompleteReason::TruncatedTail {
                    dropped_tail_bytes: decoded.dropped_tail_bytes,
                });
            }
            if seg.sealed && decoded.seal.is_none() {
                reasons.push(IncompleteReason::MissingSealMarker);
            }
            for desc in decoded.sources {
                if !sources
                    .iter()
                    .any(|existing: &SourceDesc| existing.id == desc.id)
                {
                    sources.push(desc);
                }
            }
            for item in decoded.batches {
                if item.revision > max_rev {
                    max_rev = item.revision;
                }
                batches.push((item.revision, item.batch));
            }
            for (rev, ev) in decoded.boundaries {
                if rev > max_rev {
                    max_rev = rev;
                }
                boundaries.push((rev, ev));
            }
        }

        let mut summary = manifest.into_summary();
        if !reasons.is_empty() {
            let mut actual_samples = 0u64;
            let mut t_min: Option<i64> = None;
            let mut t_max: Option<i64> = None;
            for (_, batch) in &batches {
                actual_samples = actual_samples.saturating_add(batch.samples.len() as u64);
                for s in &batch.samples {
                    t_min = Some(t_min.map_or(s.host_capture_ns, |p| p.min(s.host_capture_ns)));
                    t_max = Some(t_max.map_or(s.host_capture_ns, |p| p.max(s.host_capture_ns)));
                }
            }
            summary.total_samples = actual_samples;
            summary.actual_bounds_ns = t_min.zip(t_max);
            summary.completeness = if dropped_tail_total > 0 && reasons.len() == 1 {
                RunCompleteness::Recovered {
                    dropped_tail_bytes: dropped_tail_total,
                }
            } else {
                RunCompleteness::Incomplete { reasons }
            };
        }

        Ok(Arc::new(Self {
            summary,
            sources,
            batches,
            boundaries,
            revision: max_rev,
        }))
    }

    pub fn summary(&self) -> &RunSummary {
        &self.summary
    }

    pub fn sources(&self) -> &[SourceDesc] {
        &self.sources
    }

    pub fn revision(&self) -> Revision {
        self.revision
    }

    pub fn batches(&self) -> Vec<Batch> {
        self.batches.iter().map(|(_, b)| b.clone()).collect()
    }

    pub fn boundaries(&self) -> Vec<BoundaryEvent> {
        self.boundaries.iter().map(|(_, e)| e.clone()).collect()
    }

    pub fn quality(&self) -> QualitySnapshot {
        let sources = self
            .summary
            .sources
            .iter()
            .map(|s| SourceQuality {
                source_id: s.id,
                name: s.name.clone(),
                unit: s.unit.clone(),
                received_samples: s.samples,
                persisted_samples: s.samples,
                unpersisted_samples: 0,
                capture_gaps: s.capture_gaps,
                recorder_dropped: s.recorder_dropped,
                subscriber_skipped: 0,
                late_arrivals: 0,
                time_quality: s.time_quality,
            })
            .collect();
        QualitySnapshot {
            run_id: self.summary.run_id.clone(),
            revision: self.revision,
            completeness: self.summary.completeness.clone(),
            sources,
        }
    }

    pub(crate) fn query_up_to(
        &self,
        requested: Option<Revision>,
    ) -> RunResult<(Revision, QualitySnapshot, Vec<Batch>, Vec<BoundaryEvent>)> {
        let target = match requested {
            Some(rev) if rev > self.revision => {
                return Err(RunError::FutureRevision {
                    requested: rev,
                    current: self.revision,
                });
            }
            Some(rev) => rev,
            None => self.revision,
        };
        let batches = self
            .batches
            .iter()
            .filter(|(rev, _)| *rev <= target)
            .map(|(_, b)| b.clone())
            .collect();
        let boundaries = self
            .boundaries
            .iter()
            .filter(|(rev, _)| *rev <= target)
            .map(|(_, e)| e.clone())
            .collect();
        let mut quality = self.quality();
        quality.revision = target;
        Ok((target, quality, batches, boundaries))
    }
}
