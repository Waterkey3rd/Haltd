//! Deterministic live watermark projection and offline recompute alignment.
//!
//! Resolves the BASE-01 99/100/121 ms counterexample: once a live timestamp has
//! been emitted, a late arrival never rewinds output time and never backfills
//! past rows with future ZOH values; its rejection is recorded explicitly,
//! while full recomputation over the sealed raw batches reproduces exact
//! chronological ordering independent of batch chunking.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::types::{Batch, BoundaryEvent, SamplePoint, SampleValue, SourceId};

/// Explicit disposition for a sample arriving past the live emitted timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LateDisposition {
    RejectedAndRecorded,
}

/// Auditable record of an out-of-window late sample during live projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LateArrival {
    pub source_id: SourceId,
    pub source_seq: u64,
    pub event_t_ns: i64,
    pub published_t_ns: i64,
    pub disposition: LateDisposition,
}

/// Cell value in an aligned multi-source row; never collapses missing to zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlignedCell {
    Sample(f64),
    Held(f64),
    Missing,
    Invalid,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlignedRow {
    pub t_ns: i64,
    pub columns: Vec<AlignedCell>,
}

/// Streaming event-time watermark aligner for live projection.
pub struct LiveWatermarkAligner {
    sources: Vec<SourceId>,
    index_by_source: BTreeMap<SourceId, usize>,
    pending: Vec<VecDeque<SamplePoint>>,
    boundaries: VecDeque<BoundaryEvent>,
    held: Vec<Option<f64>>,
    watermark_ns: i64,
    zero_order_hold: bool,
    max_seen_t: Option<i64>,
    last_emitted_t: Option<i64>,
    late_events: Vec<LateArrival>,
}

impl LiveWatermarkAligner {
    pub fn new(sources: Vec<SourceId>, watermark_ns: i64, zero_order_hold: bool) -> Self {
        let index_by_source = sources.iter().enumerate().map(|(i, &id)| (id, i)).collect();
        let count = sources.len();
        Self {
            sources,
            index_by_source,
            pending: vec![VecDeque::new(); count],
            boundaries: VecDeque::new(),
            held: vec![None; count],
            watermark_ns: watermark_ns.max(0),
            zero_order_hold,
            max_seen_t: None,
            last_emitted_t: None,
            late_events: Vec::new(),
        }
    }

    pub fn sources(&self) -> &[SourceId] {
        &self.sources
    }

    pub fn late_events(&self) -> &[LateArrival] {
        &self.late_events
    }

    /// Transfer diagnostics to a streaming consumer without retaining them forever.
    pub fn take_late_events(&mut self) -> Vec<LateArrival> {
        std::mem::take(&mut self.late_events)
    }

    pub fn pending_len(&self) -> usize {
        self.pending.iter().map(VecDeque::len).sum()
    }

    pub fn late_count(&self, source_id: SourceId) -> u64 {
        self.late_events
            .iter()
            .filter(|ev| ev.source_id == source_id)
            .count() as u64
    }

    /// Push a raw batch. Samples strictly earlier than the already-emitted live
    /// timestamp are recorded as [`LateArrival`] rather than rewinding output.
    pub fn push_batch(&mut self, batch: &Batch) {
        let Some(&col) = self.index_by_source.get(&batch.source_id) else {
            return;
        };
        for &point in &batch.samples {
            if let Some(published) = self.last_emitted_t {
                if point.host_capture_ns < published {
                    self.late_events.push(LateArrival {
                        source_id: batch.source_id,
                        source_seq: point.source_seq,
                        event_t_ns: point.host_capture_ns,
                        published_t_ns: published,
                        disposition: LateDisposition::RejectedAndRecorded,
                    });
                    continue;
                }
            }
            self.max_seen_t = Some(self.max_seen_t.map_or(point.host_capture_ns, |prev| {
                prev.max(point.host_capture_ns)
            }));
            insert_sorted(&mut self.pending[col], point);
        }
    }

    pub fn push_boundary(&mut self, event: BoundaryEvent) {
        if !event.kind.breaks_continuity() {
            return;
        }
        if self
            .boundaries
            .back()
            .is_none_or(|last| (last.host_time_ns, last.seq) <= (event.host_time_ns, event.seq))
        {
            self.boundaries.push_back(event);
            return;
        }
        let pos = self
            .boundaries
            .iter()
            .position(|b| (b.host_time_ns, b.seq) > (event.host_time_ns, event.seq))
            .unwrap_or(self.boundaries.len());
        self.boundaries.insert(pos, event);
    }

    /// Current event-time watermark cutoff (`max_seen_t - watermark_ns`), if any sample has arrived.
    pub fn watermark_cutoff(&self) -> Option<i64> {
        self.max_seen_t.map(|t| t.saturating_sub(self.watermark_ns))
    }

    /// Emit all rows up to `max_seen_t - watermark_ns`, or drain everything when `flush_all`.
    pub fn drain(&mut self, flush_all: bool) -> Vec<AlignedRow> {
        let cutoff = if flush_all {
            i64::MAX
        } else {
            let Some(c) = self.watermark_cutoff() else {
                return Vec::new();
            };
            c
        };
        self.drain_up_to(cutoff)
    }

    /// Emit all buffered rows with timestamp `<= cutoff` in chronological order.
    pub fn drain_up_to(&mut self, cutoff: i64) -> Vec<AlignedRow> {
        let mut rows = Vec::new();
        while let Some(time) = self
            .pending
            .iter()
            .filter_map(|q| q.front().map(|p| p.host_capture_ns))
            .min()
        {
            if time > cutoff {
                break;
            }
            self.apply_boundaries_up_to(time);
            let mut columns = Vec::with_capacity(self.sources.len());
            for (idx, q) in self.pending.iter_mut().enumerate() {
                let mut latest_at_time = None;
                while q.front().is_some_and(|p| p.host_capture_ns == time) {
                    if let Some(sample) = q.pop_front() {
                        latest_at_time = Some(sample.value);
                    }
                }
                let cell = match latest_at_time {
                    Some(SampleValue::Value(v)) => {
                        self.held[idx] = Some(v);
                        AlignedCell::Sample(v)
                    }
                    Some(SampleValue::Missing) => {
                        self.held[idx] = None;
                        AlignedCell::Missing
                    }
                    Some(SampleValue::Invalid) => {
                        self.held[idx] = None;
                        AlignedCell::Invalid
                    }
                    None => match self.held[idx].filter(|_| self.zero_order_hold) {
                        Some(v) => AlignedCell::Held(v),
                        None => AlignedCell::Missing,
                    },
                };
                columns.push(cell);
            }
            self.last_emitted_t = Some(time);
            rows.push(AlignedRow {
                t_ns: time,
                columns,
            });
        }
        rows
    }

    fn apply_boundaries_up_to(&mut self, time: i64) {
        while self
            .boundaries
            .front()
            .is_some_and(|b| b.host_time_ns <= time)
        {
            if let Some(boundary) = self.boundaries.pop_front() {
                apply_boundary_to_held(&boundary, &self.index_by_source, &mut self.held);
            }
        }
    }
}

/// Deterministic offline recomputation over the full raw evidence set.
///
/// Sorts by `(host_capture_ns, source_id, source_seq, in_batch_index)` so output
/// is identical regardless of how inputs were chunked into batches (1 / 7 / 4096).
pub fn recompute_aligned(
    batches: &[Batch],
    boundaries: &[BoundaryEvent],
    sources: &[SourceId],
    zero_order_hold: bool,
) -> Vec<AlignedRow> {
    let index_by_source: BTreeMap<SourceId, usize> =
        sources.iter().enumerate().map(|(i, &id)| (id, i)).collect();

    let mut records: Vec<(i64, SourceId, u64, usize, usize, SampleValue)> = Vec::new();
    for batch in batches {
        let Some(&col) = index_by_source.get(&batch.source_id) else {
            continue;
        };
        for (in_batch_idx, point) in batch.samples.iter().enumerate() {
            records.push((
                point.host_capture_ns,
                batch.source_id,
                point.source_seq,
                in_batch_idx,
                col,
                point.value,
            ));
        }
    }
    records.sort_by_key(|&(t, sid, seq, idx, _, _)| (t, sid, seq, idx));

    let mut breaks: Vec<&BoundaryEvent> = boundaries
        .iter()
        .filter(|b| b.kind.breaks_continuity())
        .collect();
    breaks.sort_by_key(|b| (b.host_time_ns, b.seq));
    let mut break_pos = 0usize;

    let mut held = vec![None; sources.len()];
    let mut rows = Vec::new();
    let mut i = 0usize;
    while i < records.len() {
        let time = records[i].0;
        while break_pos < breaks.len() && breaks[break_pos].host_time_ns <= time {
            apply_boundary_to_held(breaks[break_pos], &index_by_source, &mut held);
            break_pos += 1;
        }
        let mut present: Vec<Option<SampleValue>> = vec![None; sources.len()];
        while i < records.len() && records[i].0 == time {
            let col = records[i].4;
            present[col] = Some(records[i].5);
            i += 1;
        }
        let mut columns = Vec::with_capacity(sources.len());
        for (col, item) in present.into_iter().enumerate() {
            let cell = match item {
                Some(SampleValue::Value(v)) => {
                    held[col] = Some(v);
                    AlignedCell::Sample(v)
                }
                Some(SampleValue::Missing) => {
                    held[col] = None;
                    AlignedCell::Missing
                }
                Some(SampleValue::Invalid) => {
                    held[col] = None;
                    AlignedCell::Invalid
                }
                None => match held[col].filter(|_| zero_order_hold) {
                    Some(v) => AlignedCell::Held(v),
                    None => AlignedCell::Missing,
                },
            };
            columns.push(cell);
        }
        rows.push(AlignedRow {
            t_ns: time,
            columns,
        });
    }
    rows
}

fn apply_boundary_to_held(
    boundary: &BoundaryEvent,
    index_by_source: &BTreeMap<SourceId, usize>,
    held: &mut [Option<f64>],
) {
    match &boundary.kind {
        crate::types::BoundaryKind::Gap {
            source_id: Some(sid),
            ..
        } => {
            if let Some(&col) = index_by_source.get(sid) {
                held[col] = None;
            }
        }
        _ => held.fill(None),
    }
}

fn insert_sorted(queue: &mut VecDeque<SamplePoint>, point: SamplePoint) {
    if queue.back().is_none_or(|last| {
        (last.host_capture_ns, last.source_seq) <= (point.host_capture_ns, point.source_seq)
    }) {
        queue.push_back(point);
        return;
    }
    let pos = queue
        .iter()
        .position(|p| (p.host_capture_ns, p.source_seq) > (point.host_capture_ns, point.source_seq))
        .unwrap_or(queue.len());
    queue.insert(pos, point);
}
