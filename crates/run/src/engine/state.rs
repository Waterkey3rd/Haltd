//! Internal persistence, rotation, rolling eviction, and quality snapshots for [`super::RunEngine`].

use std::collections::BTreeSet;
use std::fs;
use std::time::{Duration, Instant};

use crate::format::{write_manifest_atomic, RunManifest, SegmentWriter, MANIFEST_VERSION_V3};
use crate::types::{
    BoundaryEvent, BoundaryKind, QualitySnapshot, Revision, RunError, RunResult, SourceDesc,
    SourceId, SourceQuality, SourceSummary,
};

use super::pin::overlaps;
use super::{PendingWrite, RunState, SourceTracker};

/// Amortize atomic `run_manifest.json` `fdatasync`+`rename` writes during high-rate
/// streaming so 10-channel x 1 kHz live ingestion does not stall on per-batch fsyncs.
/// Segment payload bytes still flush to the OS immediately for crash recovery, and
/// structural transitions (rotation, boundaries, pins, explicit `flush`, `seal`) sync immediately.
const MANIFEST_SYNC_INTERVAL: Duration = Duration::from_secs(1);

impl RunState {
    pub(super) fn ensure_not_sealed(&self) -> RunResult<()> {
        if self.sealed {
            return Err(RunError::AlreadySealed);
        }
        Ok(())
    }

    pub(super) fn ensure_writable(&self) -> RunResult<()> {
        self.ensure_not_sealed()?;
        if let Some((limit_bytes, written_bytes)) = self.storage_full {
            if matches!(
                self.config.storage_budget.on_full,
                crate::plan::DiskFullPolicy::StopRecording
            ) {
                return Err(RunError::StorageFull {
                    limit_bytes,
                    written_bytes,
                });
            }
        }
        Ok(())
    }

    pub(super) fn append_boundary_locked(&mut self, kind: BoundaryKind) -> RunResult<Revision> {
        let seq = self.next_boundary_seq;
        self.next_boundary_seq += 1;
        let event = BoundaryEvent {
            seq,
            host_time_ns: self.config.clock.now_ns(),
            kind,
        };
        self.revision = Revision(self.revision.0 + 1);
        let rev = self.revision;
        self.active_boundaries.push((rev, event.clone()));
        self.pending_writes
            .push_back(PendingWrite::Boundary(rev, event));
        if self.config.auto_flush {
            self.flush_locked(true)?;
        }
        Ok(rev)
    }

    pub(super) fn record_gap_locked(
        &mut self,
        source_id: Option<SourceId>,
        missed_samples: Option<u64>,
        reason: &str,
    ) -> RunResult<Revision> {
        let apply = |tracker: &mut SourceTracker| match missed_samples {
            Some(n) => tracker.capture_gaps.add_exact(n),
            None => tracker.capture_gaps.mark_unknown(),
        };
        if let Some(sid) = source_id {
            let tracker = self
                .sources
                .get_mut(&sid)
                .ok_or(RunError::UnknownSource(sid))?;
            apply(tracker);
        } else {
            for tracker in self.sources.values_mut() {
                apply(tracker);
            }
        }
        self.append_boundary_locked(BoundaryKind::Gap {
            source_id,
            missed_samples,
            reason: reason.to_owned(),
        })
    }

    pub(super) fn flush_locked(&mut self, force_manifest_sync: bool) -> RunResult<()> {
        let mut sync_manifest_now = force_manifest_sync;
        while let Some(item) = self.pending_writes.pop_front() {
            match item {
                PendingWrite::Batch(stored) => {
                    let count = stored.batch.samples.len();
                    let sid = stored.batch.source_id;
                    if let Some(seg) = self.active_segment.as_mut() {
                        seg.write_batch(stored.revision, &stored.batch)?;
                    }
                    if let Some(tracker) = self.sources.get_mut(&sid) {
                        tracker.persisted_samples =
                            tracker.persisted_samples.saturating_add(count as u64);
                    }
                    self.unpersisted_samples = self.unpersisted_samples.saturating_sub(count);
                    if self.active_segment.as_ref().is_some_and(|seg| {
                        self.config.max_segment_samples > 0
                            && seg.samples >= self.config.max_segment_samples as u64
                    }) {
                        self.rotate_active_segment_locked()?;
                        sync_manifest_now = true;
                    }
                }
                PendingWrite::Boundary(rev, ev) => {
                    if let Some(seg) = self.active_segment.as_mut() {
                        seg.write_boundary(rev, &ev)?;
                    }
                    sync_manifest_now = true;
                }
                PendingWrite::RttChunk(rev, chunk) => {
                    let channel = chunk.channel;
                    let len = chunk.bytes.len() as u64;
                    if let Some(seg) = self.active_segment.as_mut() {
                        seg.write_raw_rtt(rev, &chunk)?;
                    }
                    if let Some(tracker) = self.rtt_channels.get_mut(&channel) {
                        tracker.bytes_persisted = tracker.bytes_persisted.saturating_add(len);
                    }
                }
            }
        }
        if let Some(seg) = self.active_segment.as_mut() {
            seg.flush()?;
        }
        if sync_manifest_now || self.last_manifest_sync.elapsed() >= MANIFEST_SYNC_INTERVAL {
            self.sync_manifest(false)?;
        }
        Ok(())
    }

    pub(super) fn rotate_active_segment_locked(&mut self) -> RunResult<()> {
        if let Some(active) = self.active_segment.take() {
            let next_seq = active.seq + 1;
            let sealed = active.seal()?;
            let cutoff = sealed.max_revision;
            self.sealed_segments.push(sealed);
            self.active_batches.retain(|b| b.revision > cutoff);
            if self.active_batches.capacity() > 4096 && self.active_batches.is_empty() {
                self.active_batches.shrink_to(1024);
            }
            self.active_boundaries.retain(|(rev, _)| *rev > cutoff);
            self.active_rtt_chunks.retain(|(rev, _)| *rev > cutoff);
            let descs: Vec<SourceDesc> = self.sources.values().map(|s| s.desc.clone()).collect();
            let mut next_seg =
                SegmentWriter::create(&self.config.dir, next_seq, &self.metadata, &descs)?;
            for tracker in self.rtt_channels.values() {
                next_seg.write_rtt_desc(&tracker.desc)?;
            }
            next_seg.flush()?;
            self.active_segment = Some(next_seg);
        }
        self.evict_unpinned_locked();
        Ok(())
    }

    fn evict_unpinned_locked(&mut self) {
        let Some(limit) = self.config.max_retained_segments else {
            return;
        };
        let pinned: BTreeSet<u64> = self
            .pins
            .iter()
            .flat_map(|p| p.coverage.segment_seqs.iter().copied())
            .collect();
        while self.sealed_segments.len() > limit {
            let Some(pos) = self.sealed_segments.iter().position(|seg| {
                !pinned.contains(&seg.seq)
                    && !self.pins.iter().any(|p| {
                        !p.finalized
                            && overlaps(
                                seg.t_min_ns,
                                seg.t_max_ns,
                                p.coverage.planned_start_ns,
                                p.coverage.planned_end_ns,
                            )
                    })
            }) else {
                break;
            };
            let removed = self.sealed_segments.remove(pos);
            let _ = fs::remove_file(self.config.dir.join(&removed.file));
            let next_avail = Revision(removed.max_revision.0.saturating_add(1));
            if next_avail > self.earliest_available_revision {
                self.earliest_available_revision = next_avail;
            }
            if let Some(hi) = removed.t_max_ns {
                self.evicted_t_max_ns = Some(self.evicted_t_max_ns.map_or(hi, |p| p.max(hi)));
            }
        }
    }

    pub(super) fn quality_snapshot(&self, subscriber_skipped: u64) -> QualitySnapshot {
        let sources = self
            .sources
            .values()
            .map(|s| SourceQuality {
                source_id: s.desc.id,
                name: s.desc.name.clone(),
                unit: s.desc.unit.clone(),
                received_samples: s.received_samples,
                persisted_samples: s.persisted_samples,
                unpersisted_samples: s
                    .received_samples
                    .saturating_sub(s.persisted_samples)
                    .saturating_sub(s.recorder_dropped),
                capture_gaps: s.capture_gaps,
                recorder_dropped: s.recorder_dropped,
                subscriber_skipped,
                late_arrivals: s.late_arrivals,
                time_quality: s.desc.time_quality,
            })
            .collect();
        QualitySnapshot {
            run_id: self.metadata.run_id.clone(),
            revision: self.revision,
            completeness: self.completeness.clone(),
            sources,
        }
    }

    pub(super) fn source_summaries(&self) -> Vec<SourceSummary> {
        self.sources
            .values()
            .map(|s| SourceSummary {
                id: s.desc.id,
                name: s.desc.name.clone(),
                unit: s.desc.unit.clone(),
                schema_rev: s.desc.schema_rev,
                samples: s.persisted_samples,
                capture_gaps: s.capture_gaps,
                recorder_dropped: s.recorder_dropped,
                time_quality: s.desc.time_quality,
            })
            .collect()
    }

    pub(super) fn build_manifest(&self, sealed_marker: bool) -> RunManifest {
        let mut segments = self.sealed_segments.clone();
        if let Some(active) = &self.active_segment {
            segments.push(active.snapshot_entry());
        }
        RunManifest {
            format_version: MANIFEST_VERSION_V3,
            sealed_marker,
            metadata: self.metadata.clone(),
            completeness: self.completeness.clone(),
            planned_window_ns: None,
            sources: self.source_summaries(),
            segments,
            pinned_windows: self.pins.iter().map(|p| p.coverage.clone()).collect(),
            rtt_channels: self.rtt_summaries(),
            clock_segments: self.clock_segments.clone(),
            fault_cards: self.fault_cards.clone(),
            missing_resources: self.missing_resources.clone(),
        }
    }

    pub(super) fn sync_manifest(&mut self, sealed_marker: bool) -> RunResult<()> {
        write_manifest_atomic(&self.config.dir, &self.build_manifest(sealed_marker))?;
        self.last_manifest_sync = Instant::now();
        Ok(())
    }
}
