//! Raw RTT ingestion, piecewise clock reanchoring, fault cards, and storage-budget enforcement.

use crate::evidence::{
    ClockMap, ClockSegment, FaultCard, MissingResource, RawRttChunk, RttChannelDesc,
    RttChannelSummary,
};
use crate::format::read_segment;
use crate::plan::{DiskFullPolicy, ResolvedPlan};
use crate::types::{
    BoundaryKind, IncompleteReason, LossCount, Revision, RunCompleteness, RunError, RunResult,
};

use super::{PendingWrite, RunEngine, RunState};

pub(super) struct RttChannelTracker {
    pub desc: RttChannelDesc,
    pub next_expected_offset: Option<u64>,
    pub chunks: u64,
    pub bytes_received: u64,
    pub bytes_persisted: u64,
    pub bytes_dropped: u64,
    pub byte_gaps: LossCount,
}

impl RunState {
    pub(super) fn total_written_bytes(&self) -> u64 {
        let sealed: u64 = self.sealed_segments.iter().map(|s| s.bytes).sum();
        let active = self.active_segment.as_ref().map_or(0, |s| s.bytes_written);
        sealed.saturating_add(active)
    }

    /// Enforce `config.storage_budget`. Returns `Ok(true)` when writing may proceed,
    /// `Ok(false)` when `DiskFullPolicy::DegradeDrop` instructs dropping this item,
    /// or `Err(RunError::StorageFull)` under `DiskFullPolicy::StopRecording`.
    pub(super) fn admit_storage_write(&mut self, incoming_bytes: u64) -> RunResult<bool> {
        let Some(limit) = self.config.storage_budget.max_total_bytes else {
            return Ok(true);
        };
        let written = self.total_written_bytes();
        if written.saturating_add(incoming_bytes) <= limit {
            return Ok(true);
        }
        self.record_storage_full_locked(limit, written);
        match self.config.storage_budget.on_full {
            DiskFullPolicy::StopRecording => Err(RunError::StorageFull {
                limit_bytes: limit,
                written_bytes: written,
            }),
            DiskFullPolicy::DegradeDrop => Ok(false),
        }
    }

    pub(super) fn record_storage_full_locked(&mut self, limit_bytes: u64, written_bytes: u64) {
        self.storage_full = Some((limit_bytes, written_bytes));
        let reason = IncompleteReason::StorageFull {
            limit_bytes,
            written_bytes,
        };
        match &mut self.completeness {
            RunCompleteness::Incomplete { reasons } => {
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            RunCompleteness::Active | RunCompleteness::Recovered { .. } => {
                self.completeness = RunCompleteness::Incomplete {
                    reasons: vec![reason],
                };
            }
            RunCompleteness::Sealed => {}
        }
        let missing = MissingResource::TruncatedStorage {
            detail: format!("storage limit {limit_bytes} B reached at {written_bytes} B"),
        };
        if !self.missing_resources.contains(&missing) {
            self.missing_resources.push(missing);
        }
    }

    pub(super) fn rtt_summaries(&self) -> Vec<RttChannelSummary> {
        self.rtt_channels
            .values()
            .map(|t| RttChannelSummary {
                stream: t.desc.stream,
                channel: t.desc.channel,
                name: t.desc.name.clone(),
                chunks: t.chunks,
                bytes_received: t.bytes_received,
                bytes_persisted: t.bytes_persisted,
                bytes_dropped: t.bytes_dropped,
                byte_gaps: t.byte_gaps,
                time_quality: t.desc.time_quality,
            })
            .collect()
    }
}

impl RunEngine {
    /// Attach an immutable [`ResolvedPlan`] snapshot to this run and bind `resolved_plan_digest`.
    pub fn set_resolved_plan(&self, mut plan: ResolvedPlan) -> RunResult<String> {
        let mut state = self.lock();
        state.ensure_writable()?;
        if plan.plan_digest.is_empty() {
            plan.plan_digest = plan.compute_digest();
        }
        let digest = plan.plan_digest.clone();
        state.metadata.resolved_plan_digest = Some(digest.clone());
        if let Some(seg) = state.active_segment.as_mut() {
            seg.write_resolved_plan(&plan)?;
            seg.flush()?;
        }
        state.resolved_plan = Some(plan);
        state.sync_manifest(false)?;
        Ok(digest)
    }

    /// Register one raw RTT byte channel before appending raw byte chunks.
    pub fn register_rtt_channel(&self, desc: RttChannelDesc) -> RunResult<()> {
        self.register_byte_stream(desc, None)
    }

    /// An anchored stream can detect eviction even before its first recorded chunk.
    pub fn register_byte_stream(&self, desc: RttChannelDesc, start: Option<u64>) -> RunResult<()> {
        let mut state = self.lock();
        state.ensure_writable()?;
        let start = desc.stream.map(|s| s.start).or(start);
        if let Some(prev) = state.rtt_channels.get(&desc.channel) {
            // A live source may claim an unused channel predeclared at Run start.
            if desc.stream.is_none() || prev.desc.stream.is_some() || prev.chunks != 0 {
                return Err(RunError::DuplicateRttChannel(desc.channel));
            }
        }
        if let Some(seg) = state.active_segment.as_mut() {
            seg.write_rtt_desc(&desc)?;
            seg.flush()?;
        }
        state.rtt_channels.insert(
            desc.channel,
            RttChannelTracker {
                desc,
                next_expected_offset: start,
                chunks: 0,
                bytes_received: 0,
                bytes_persisted: 0,
                bytes_dropped: 0,
                byte_gaps: LossCount::default(),
            },
        );
        state.sync_manifest(false)
    }

    /// The last dropped block has no successor to reveal its gap. Persist the
    /// closed descriptor so recovery can reconstruct even a completely lost stream.
    pub fn close_byte_stream(&self, channel: u32, end: u64) -> RunResult<()> {
        let mut state = self.lock();
        state.ensure_writable()?;
        let tracker = state
            .rtt_channels
            .get_mut(&channel)
            .ok_or(RunError::UnknownRttChannel(channel))?;
        let span = tracker
            .desc
            .stream
            .as_mut()
            .ok_or(RunError::UnknownRttChannel(channel))?;
        let start = tracker.next_expected_offset.unwrap_or(span.start);
        if end < start || span.end.is_some() {
            return Err(RunError::NonMonotonicRttOffset {
                channel,
                expected_min: start,
                got: end,
            });
        }
        span.end = Some(end);
        tracker.next_expected_offset = Some(end);
        tracker.byte_gaps.add_exact(end - start);
        let desc = tracker.desc.clone();
        if end > start {
            state.append_boundary_locked(BoundaryKind::Gap {
                source_id: None,
                missed_samples: Some(end - start),
                reason: format!("rtt ch{channel} missing [{start},{end}) at stop"),
            })?;
        }
        if let Some(seg) = state.active_segment.as_mut() {
            seg.write_rtt_desc(&desc)?;
        }
        Ok(())
    }

    /// Append one raw RTT byte chunk preserving exact bytes, read boundary, and monotonic byte offset.
    pub fn append_rtt_chunk(&self, chunk: RawRttChunk) -> RunResult<Revision> {
        let mut state = self.lock();
        state.ensure_writable()?;
        let channel = chunk.channel;
        let current = state
            .rtt_channels
            .get(&channel)
            .ok_or(RunError::UnknownRttChannel(channel))?;
        if current.desc.stream.is_some_and(|s| s.end.is_some()) {
            return Err(RunError::AlreadySealed);
        }
        let expected_next = current.next_expected_offset;
        let mut detected_gap = 0u64;
        if let Some(expected) = expected_next {
            if chunk.byte_offset < expected {
                return Err(RunError::NonMonotonicRttOffset {
                    channel,
                    expected_min: expected,
                    got: chunk.byte_offset,
                });
            }
            detected_gap = chunk.byte_offset - expected;
        }
        let len = chunk.bytes.len() as u64;
        if let Some(tracker) = state.rtt_channels.get_mut(&channel) {
            tracker.next_expected_offset = Some(chunk.byte_offset.saturating_add(len));
            tracker.chunks = tracker.chunks.saturating_add(1);
            tracker.bytes_received = tracker.bytes_received.saturating_add(len);
            if detected_gap > 0 {
                tracker.byte_gaps.add_exact(detected_gap);
            }
        }
        state.max_observed_t_ns = Some(
            state
                .max_observed_t_ns
                .map_or(chunk.host_capture_ns, |p| p.max(chunk.host_capture_ns)),
        );
        if detected_gap > 0 {
            state.append_boundary_locked(BoundaryKind::Gap {
                source_id: None,
                missed_samples: Some(detected_gap),
                reason: format!(
                    "rtt ch{channel} byte_offset jump [{},{})",
                    chunk.byte_offset - detected_gap,
                    chunk.byte_offset
                ),
            })?;
        }

        // Conservative frame size estimate for storage budget admission.
        let est_bytes = len.saturating_mul(4).saturating_add(256);
        if !state.admit_storage_write(est_bytes)? {
            if let Some(tracker) = state.rtt_channels.get_mut(&channel) {
                tracker.bytes_dropped = tracker.bytes_dropped.saturating_add(len);
            }
            let _ = state.sync_manifest(false);
            return Ok(state.revision);
        }

        state.revision = Revision(state.revision.0 + 1);
        let rev = state.revision;
        state.active_rtt_chunks.push((rev, chunk.clone()));
        state
            .pending_writes
            .push_back(PendingWrite::RttChunk(rev, chunk));
        if state.config.auto_flush {
            state.flush_locked(false)?;
        }
        Ok(rev)
    }

    /// Record a piecewise clock anchor/reanchor segment without mutating past raw ticks.
    pub fn record_clock_segment(&self, segment: ClockSegment) -> RunResult<Revision> {
        if !segment.ns_per_tick.is_finite() || segment.ns_per_tick <= 0.0 {
            return Err(RunError::InvalidClockSegment(format!(
                "ns_per_tick must be finite and > 0, got {}",
                segment.ns_per_tick
            )));
        }
        let mut state = self.lock();
        state.ensure_writable()?;
        if let Some(prev) = state.last_clock_epoch {
            if segment.epoch <= prev {
                return Err(RunError::InvalidClockSegment(format!(
                    "clock epoch must strictly advance: previous {prev}, got {}",
                    segment.epoch
                )));
            }
            state.append_boundary_locked(BoundaryKind::ClockReanchor {
                previous_epoch: prev,
                new_epoch: segment.epoch,
            })?;
        }
        state.last_clock_epoch = Some(segment.epoch);
        if let Some(seg) = state.active_segment.as_mut() {
            seg.write_clock_segment(&segment)?;
            seg.flush()?;
        }
        state.clock_segments.push(segment);
        state.sync_manifest(false)?;
        Ok(state.revision)
    }

    /// Record a structured fault card (observed timestamp first, enriched by `stop_id`).
    pub fn record_fault_card(&self, mut card: FaultCard) -> RunResult<u64> {
        let mut state = self.lock();
        state.ensure_writable()?;
        if card.card_id == 0 {
            card.card_id = state.next_fault_card_id;
            state.next_fault_card_id += 1;
        } else if card.card_id >= state.next_fault_card_id {
            state.next_fault_card_id = card.card_id + 1;
        }
        for missing in &card.missing_resources {
            if !state.missing_resources.contains(missing) {
                state.missing_resources.push(missing.clone());
            }
        }
        let id = card.card_id;
        if let Some(seg) = state.active_segment.as_mut() {
            seg.write_fault_card(&card)?;
            seg.flush()?;
        }
        state.fault_cards.push(card);
        state.sync_manifest(false)?;
        Ok(id)
    }

    /// Record an explicit run-level missing resource (e.g. `MissingElf`, `MissingRtos`).
    pub fn note_missing_resource(&self, resource: MissingResource) -> RunResult<()> {
        let mut state = self.lock();
        state.ensure_writable()?;
        if !state.missing_resources.contains(&resource) {
            state.missing_resources.push(resource);
            state.sync_manifest(false)?;
        }
        Ok(())
    }

    pub fn resolved_plan(&self) -> Option<ResolvedPlan> {
        self.lock().resolved_plan.clone()
    }

    pub fn clock_map(&self) -> ClockMap {
        ClockMap::from_segments(&self.lock().clock_segments)
    }

    pub fn fault_cards(&self) -> Vec<FaultCard> {
        self.lock().fault_cards.clone()
    }

    pub fn raw_rtt_chunks(&self) -> RunResult<Vec<RawRttChunk>> {
        let state = self.lock();
        let mut out = Vec::new();
        for seg in &state.sealed_segments {
            let decoded = read_segment(&state.config.dir.join(&seg.file))?;
            out.extend(decoded.rtt_chunks.into_iter().map(|(_, c)| c));
        }
        out.extend(state.active_rtt_chunks.iter().map(|(_, c)| c.clone()));
        Ok(out)
    }
}
