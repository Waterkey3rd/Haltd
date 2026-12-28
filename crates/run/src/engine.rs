//! Live [`RunEngine`]: bounded batch append, gap accounting, rolling segment
//! rotation/eviction that preserves pinned windows, and immutable sealing.

mod evidence_ops;
mod pin;
mod state;
mod subscriber;

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use haltd_contracts::{Clock, RunId, SessionId, SystemClock};

pub use subscriber::{RunSubscriber, SubscriberBatch};

use evidence_ops::RttChannelTracker;
use pin::PinTracker;
use subscriber::{close_subscribers, push_to_subscribers, SubscriberState};

use crate::evidence::{ClockSegment, FaultCard, MissingResource, RawRttChunk};
use crate::format::{read_segment, write_manifest_atomic, SegmentWriter, StoredBatch};
use crate::plan::{ResolvedPlan, StorageBudget};
use crate::types::{
    Batch, BoundaryEvent, BoundaryKind, LossCount, PinId, QualitySnapshot, Revision,
    RunCompleteness, RunError, RunMetadata, RunResult, RunSummary, SegmentManifestEntry,
    SourceDesc, SourceId, WindowCoverage,
};

/// Configuration for a live [`RunEngine`].
#[derive(Clone)]
pub struct RunConfig {
    pub dir: PathBuf,
    pub clock: Arc<dyn Clock>,
    /// Rotate to a new segment once the active segment reaches this sample count.
    pub max_segment_samples: usize,
    /// Rolling cap on retained sealed segments; pinned segments are never evicted.
    pub max_retained_segments: Option<usize>,
    /// Flush each appended batch to disk immediately when `true`; when `false`,
    /// batches wait in a bounded write queue until [`RunEngine::flush`].
    pub auto_flush: bool,
    /// Maximum samples allowed in the unpersisted write queue before recording drops.
    pub max_unpersisted_samples: usize,
    /// Per-subscriber bounded batch queue length; slow subscribers skip independently.
    pub subscriber_queue_capacity: usize,
    /// Optional storage byte/throughput budget and disk-full handling policy.
    pub storage_budget: StorageBudget,
}

impl RunConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            clock: Arc::new(SystemClock::default()),
            max_segment_samples: 65_536,
            max_retained_segments: None,
            auto_flush: true,
            max_unpersisted_samples: 65_536,
            subscriber_queue_capacity: 64,
            storage_budget: StorageBudget::default(),
        }
    }
}

struct SourceTracker {
    desc: SourceDesc,
    last_seq: Option<u64>,
    received_samples: u64,
    persisted_samples: u64,
    capture_gaps: LossCount,
    recorder_dropped: u64,
    late_arrivals: u64,
}

enum PendingWrite {
    Batch(StoredBatch),
    Boundary(Revision, BoundaryEvent),
    RttChunk(Revision, RawRttChunk),
}

struct RunState {
    config: RunConfig,
    metadata: RunMetadata,
    completeness: RunCompleteness,
    sealed: bool,
    storage_full: Option<(u64, u64)>,
    revision: Revision,
    earliest_available_revision: Revision,
    next_boundary_seq: u64,
    next_pin_id: u64,
    next_fault_card_id: u64,
    max_observed_t_ns: Option<i64>,
    evicted_t_max_ns: Option<i64>,
    sources: BTreeMap<SourceId, SourceTracker>,
    rtt_channels: BTreeMap<u32, RttChannelTracker>,
    active_segment: Option<SegmentWriter>,
    sealed_segments: Vec<SegmentManifestEntry>,
    active_batches: Vec<StoredBatch>,
    active_boundaries: Vec<(Revision, BoundaryEvent)>,
    active_rtt_chunks: Vec<(Revision, RawRttChunk)>,
    clock_segments: Vec<ClockSegment>,
    last_clock_epoch: Option<u64>,
    fault_cards: Vec<FaultCard>,
    resolved_plan: Option<ResolvedPlan>,
    missing_resources: Vec<MissingResource>,
    pending_writes: VecDeque<PendingWrite>,
    unpersisted_samples: usize,
    pins: Vec<PinTracker>,
    subscribers: Vec<Arc<Mutex<SubscriberState>>>,
    last_manifest_sync: Instant,
}

/// Thread-safe live run owner. Never touches probe drivers or sessions.
pub struct RunEngine {
    inner: Mutex<RunState>,
}

impl RunEngine {
    pub fn create(config: RunConfig, session_id: Option<SessionId>) -> RunResult<Arc<Self>> {
        let run_id = RunId::generate().map_err(RunError::CreateId)?;
        let metadata = RunMetadata::new(run_id, session_id, config.clock.now_ns());
        Self::create_with_metadata(config, metadata)
    }

    pub fn create_with_metadata(config: RunConfig, metadata: RunMetadata) -> RunResult<Arc<Self>> {
        fs::create_dir_all(&config.dir)?;
        let active = SegmentWriter::create(&config.dir, 1, &metadata, &[])?;
        let state = RunState {
            config,
            metadata,
            completeness: RunCompleteness::Active,
            sealed: false,
            storage_full: None,
            revision: Revision(0),
            earliest_available_revision: Revision(0),
            next_boundary_seq: 1,
            next_pin_id: 1,
            next_fault_card_id: 1,
            max_observed_t_ns: None,
            evicted_t_max_ns: None,
            sources: BTreeMap::new(),
            rtt_channels: BTreeMap::new(),
            active_segment: Some(active),
            sealed_segments: Vec::new(),
            active_batches: Vec::new(),
            active_boundaries: Vec::new(),
            active_rtt_chunks: Vec::new(),
            clock_segments: Vec::new(),
            last_clock_epoch: None,
            fault_cards: Vec::new(),
            resolved_plan: None,
            missing_resources: Vec::new(),
            pending_writes: VecDeque::new(),
            unpersisted_samples: 0,
            pins: Vec::new(),
            subscribers: Vec::new(),
            last_manifest_sync: Instant::now(),
        };
        write_manifest_atomic(&state.config.dir, &state.build_manifest(false))?;
        Ok(Arc::new(Self {
            inner: Mutex::new(state),
        }))
    }

    pub fn dir(&self) -> PathBuf {
        self.lock().config.dir.clone()
    }

    pub fn run_id(&self) -> String {
        self.lock().metadata.run_id.clone()
    }

    pub fn revision(&self) -> Revision {
        self.lock().revision
    }

    pub fn register_source(&self, desc: SourceDesc) -> RunResult<()> {
        let mut state = self.lock();
        state.ensure_writable()?;
        if state.sources.contains_key(&desc.id) {
            return Err(RunError::DuplicateSource(desc.id));
        }
        if let Some(seg) = state.active_segment.as_mut() {
            seg.write_source_desc(&desc)?;
            seg.flush()?;
        }
        state.sources.insert(
            desc.id,
            SourceTracker {
                desc,
                last_seq: None,
                received_samples: 0,
                persisted_samples: 0,
                capture_gaps: LossCount::default(),
                recorder_dropped: 0,
                late_arrivals: 0,
            },
        );
        state.sync_manifest(false)
    }

    /// Append a synthetic or captured batch, checking `source_seq` monotonicity
    /// and preserving raw timestamps without nudging out-of-order samples.
    pub fn append_batch(&self, batch: Batch) -> RunResult<Revision> {
        let mut state = self.lock();
        state.ensure_writable()?;
        let source_id = batch.source_id;
        let last_seq = state
            .sources
            .get(&source_id)
            .ok_or(RunError::UnknownSource(source_id))?
            .last_seq;
        let (new_last_seq, detected_gaps) = validate_sequence(source_id, last_seq, &batch.samples)?;
        for missed in detected_gaps {
            state.record_gap_locked(Some(source_id), Some(missed), "source_seq jump")?;
        }

        let count = batch.samples.len();
        if let Some(tracker) = state.sources.get_mut(&source_id) {
            tracker.last_seq = new_last_seq;
            tracker.received_samples = tracker.received_samples.saturating_add(count as u64);
        }
        for s in &batch.samples {
            state.max_observed_t_ns = Some(
                state
                    .max_observed_t_ns
                    .map_or(s.host_capture_ns, |p| p.max(s.host_capture_ns)),
            );
        }

        // Estimate binary HLREC v3 batch frame size (6 B hdr + 20 B batch hdr + 34 B/sample).
        let est_batch_bytes = 26u64.saturating_add((count as u64).saturating_mul(34));
        if !state.admit_storage_write(est_batch_bytes)? {
            if let Some(tracker) = state.sources.get_mut(&source_id) {
                tracker.recorder_dropped = tracker.recorder_dropped.saturating_add(count as u64);
            }
            let _ = state.sync_manifest(false);
            return Ok(state.revision);
        }

        if !state.config.auto_flush
            && state.unpersisted_samples.saturating_add(count)
                > state.config.max_unpersisted_samples
        {
            if let Some(tracker) = state.sources.get_mut(&source_id) {
                tracker.recorder_dropped = tracker.recorder_dropped.saturating_add(count as u64);
            }
            // Account recorder drops strictly under recorder_dropped, not capture_gaps.
            state.append_boundary_locked(BoundaryKind::Gap {
                source_id: Some(source_id),
                missed_samples: Some(count as u64),
                reason: "write buffer full".to_owned(),
            })?;
            return Ok(state.revision);
        }

        state.revision = Revision(state.revision.0 + 1);
        let rev = state.revision;
        let stored = StoredBatch {
            revision: rev,
            batch: batch.clone(),
        };
        state.active_batches.push(stored.clone());
        push_to_subscribers(&mut state.subscribers, rev, &batch);
        state.pending_writes.push_back(PendingWrite::Batch(stored));
        state.unpersisted_samples = state.unpersisted_samples.saturating_add(count);

        if state.config.auto_flush {
            state.flush_locked(false)?;
        }
        state.advance_pins_locked()?;
        Ok(rev)
    }

    pub fn append_boundary(&self, kind: BoundaryKind) -> RunResult<Revision> {
        let mut state = self.lock();
        state.ensure_writable()?;
        state.append_boundary_locked(kind)
    }

    /// Record an explicit gap; pass `None` when the exact dropped sample count is unknown.
    pub fn record_gap(
        &self,
        source_id: Option<SourceId>,
        missed_samples: Option<u64>,
        reason: impl Into<String>,
    ) -> RunResult<Revision> {
        let mut state = self.lock();
        state.ensure_writable()?;
        state.record_gap_locked(source_id, missed_samples, &reason.into())
    }

    pub fn note_late_arrival(&self, source_id: SourceId) -> RunResult<()> {
        let mut state = self.lock();
        let tracker = state
            .sources
            .get_mut(&source_id)
            .ok_or(RunError::UnknownSource(source_id))?;
        tracker.late_arrivals = tracker.late_arrivals.saturating_add(1);
        Ok(())
    }

    pub fn flush(&self) -> RunResult<()> {
        let mut state = self.lock();
        state.ensure_writable()?;
        state.flush_locked(true)
    }

    /// Pin `[planned_start_ns, planned_end_ns]`, immediately protecting overlapping
    /// pre-window segments from rolling eviction and completing once data reaches
    /// `planned_end_ns` or the run seals.
    pub fn pin_window(&self, planned_start_ns: i64, planned_end_ns: i64) -> RunResult<PinId> {
        if planned_start_ns > planned_end_ns {
            return Err(RunError::InvalidWindow {
                start_ns: planned_start_ns,
                end_ns: planned_end_ns,
            });
        }
        let mut state = self.lock();
        state.ensure_writable()?;
        state.register_pin(planned_start_ns, planned_end_ns)
    }

    pub fn pin_coverage(&self, pin_id: PinId) -> RunResult<WindowCoverage> {
        self.lock()
            .pins
            .iter()
            .find(|p| p.coverage.pin_id == pin_id)
            .map(|p| p.coverage.clone())
            .ok_or(RunError::UnknownPin(pin_id))
    }

    pub fn subscribe(&self) -> RunSubscriber {
        let mut state = self.lock();
        let closed = state.sealed;
        let (sub, shared) = RunSubscriber::new(state.config.subscriber_queue_capacity, closed);
        state.subscribers.push(shared);
        sub
    }

    pub fn quality(&self, subscriber_skipped: u64) -> QualitySnapshot {
        self.lock().quality_snapshot(subscriber_skipped)
    }

    pub fn summary(&self) -> RunSummary {
        self.lock().build_manifest(false).into_summary()
    }

    /// Flush remaining buffered writes, seal the active segment with `blake3`,
    /// finalize open pinned windows, and write the immutable sealed manifest.
    pub fn seal(&self) -> RunResult<RunSummary> {
        let mut state = self.lock();
        state.ensure_not_sealed()?;
        if state.storage_full.is_none() {
            state.flush_locked(false)?;
        }
        if let Some(active) = state.active_segment.take() {
            let sealed = active.seal()?;
            state.sealed_segments.push(sealed);
        }
        state.active_batches.clear();
        state.active_boundaries.clear();
        state.active_rtt_chunks.clear();
        state.finalize_all_pins_locked(true)?;
        state.sealed = true;
        // Preserve `Incomplete` when storage exhaustion or truncation occurred.
        if matches!(state.completeness, RunCompleteness::Active) {
            state.completeness = RunCompleteness::Sealed;
        }
        close_subscribers(&state.subscribers);
        let manifest = state.build_manifest(true);
        write_manifest_atomic(&state.config.dir, &manifest)?;
        Ok(manifest.into_summary())
    }

    pub(crate) fn query_up_to(
        &self,
        requested: Option<Revision>,
        subscriber_skipped: u64,
    ) -> RunResult<(Revision, QualitySnapshot, Vec<Batch>, Vec<BoundaryEvent>)> {
        let state = self.lock();
        let target = match requested {
            Some(rev) if rev > state.revision => {
                return Err(RunError::FutureRevision {
                    requested: rev,
                    current: state.revision,
                });
            }
            Some(rev) if rev < state.earliest_available_revision => {
                return Err(RunError::RevisionEvicted {
                    requested: rev,
                    earliest_available: state.earliest_available_revision,
                });
            }
            Some(rev) => rev,
            None => state.revision,
        };

        let mut batches = Vec::new();
        let mut boundaries = Vec::new();
        for seg in &state.sealed_segments {
            if seg.min_revision > Revision(0) && seg.min_revision > target {
                continue;
            }
            let decoded = read_segment(&state.config.dir.join(&seg.file))?;
            batches.extend(
                decoded
                    .batches
                    .into_iter()
                    .filter(|b| b.revision <= target)
                    .map(|b| b.batch),
            );
            boundaries.extend(
                decoded
                    .boundaries
                    .into_iter()
                    .filter(|(r, _)| *r <= target)
                    .map(|(_, e)| e),
            );
        }
        batches.extend(
            state
                .active_batches
                .iter()
                .filter(|b| b.revision <= target)
                .map(|b| b.batch.clone()),
        );
        boundaries.extend(
            state
                .active_boundaries
                .iter()
                .filter(|(r, _)| *r <= target)
                .map(|(_, e)| e.clone()),
        );
        let mut quality = state.quality_snapshot(subscriber_skipped);
        quality.revision = target;
        Ok((target, quality, batches, boundaries))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn validate_sequence(
    source_id: SourceId,
    mut last_seq: Option<u64>,
    samples: &[crate::types::SamplePoint],
) -> RunResult<(Option<u64>, Vec<u64>)> {
    let mut gaps = Vec::new();
    for s in samples {
        if let Some(prev) = last_seq {
            if s.source_seq <= prev {
                return Err(RunError::NonMonotonicSourceSeq {
                    source_id,
                    expected_min: prev.saturating_add(1),
                    got: s.source_seq,
                });
            }
            if s.source_seq > prev + 1 {
                gaps.push(s.source_seq - prev - 1);
            }
        }
        last_seq = Some(s.source_seq);
    }
    Ok((last_seq, gaps))
}
