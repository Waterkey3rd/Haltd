//! Boardless read-only run reopen, O(1) manifest summary, digest verification,
//! and read-only missing-index reconstruction from raw `HLREC v3` segments.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::evidence::{
    ClockMap, ClockSegment, FaultCard, MissingResource, RawRttChunk, RttChannelDesc,
    RttChannelSummary,
};
use crate::format::{hash_file, read_manifest, read_segment, RunManifest, MANIFEST_VERSION_V3};
use crate::plan::ResolvedPlan;
use crate::types::{
    Batch, BoundaryEvent, IncompleteReason, LossCount, QualitySnapshot, Revision, RunCompleteness,
    RunError, RunMetadata, RunResult, RunSummary, SegmentManifestEntry, SourceDesc, SourceId,
    SourceQuality, SourceSummary, TimeQuality,
};

impl RunManifest {
    pub(crate) fn into_summary(self) -> RunSummary {
        let total_samples = self.segments.iter().map(|s| s.samples).sum();
        let storage_bytes = self.segments.iter().map(|s| s.bytes).sum();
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
            rtt_channels: self.rtt_channels,
            clock_segments: self.clock_segments,
            fault_cards: self.fault_cards,
            missing_resources: self.missing_resources,
            storage_bytes,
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
    rtt_chunks: Vec<(Revision, RawRttChunk)>,
    clock_segments: Vec<ClockSegment>,
    fault_cards: Vec<FaultCard>,
    resolved_plan: Option<ResolvedPlan>,
    revision: Revision,
    optional_features_seen: u32,
    skipped_optional_tags: Vec<u8>,
}

impl OpenedRun {
    /// Read run summary from `run_manifest.json` in O(1) without scanning segment data.
    ///
    /// When `run_manifest.json` (the run index) is missing or corrupted while raw
    /// `seg_*.hlrec3` segments exist, falls back to a read-only segment scan and
    /// marks `IncompleteReason::MissingIndex` without modifying any file.
    pub fn read_summary(dir: &Path) -> RunResult<RunSummary> {
        match read_manifest(dir) {
            Ok(mut manifest) => {
                if !manifest.sealed_marker
                    && matches!(manifest.completeness, RunCompleteness::Active)
                {
                    manifest.completeness = RunCompleteness::Incomplete {
                        reasons: vec![IncompleteReason::MissingSealMarker],
                    };
                }
                Ok(manifest.into_summary())
            }
            Err(err) if is_recoverable_missing_index(&err) => {
                let opened = open_without_manifest(dir, err)?;
                Ok(opened.summary.clone())
            }
            Err(err) => Err(err),
        }
    }

    /// Reopen an `HLREC v3` run directory read-only, verifying `blake3` digests of sealed
    /// segments, recovering read-only when `run_manifest.json` is missing, and classifying
    /// unsealed/truncated runs as incomplete without modifying files.
    pub fn open(dir: &Path) -> RunResult<Arc<Self>> {
        let manifest = match read_manifest(dir) {
            Ok(m) => m,
            Err(err) if is_recoverable_missing_index(&err) => {
                return open_without_manifest(dir, err);
            }
            Err(err) => return Err(err),
        };
        open_with_manifest(dir, manifest)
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

    pub fn iter_batches(&self) -> impl Iterator<Item = &Batch> {
        self.batches.iter().map(|(_, batch)| batch)
    }

    pub fn batches(&self) -> Vec<Batch> {
        self.iter_batches().cloned().collect()
    }

    pub fn boundaries(&self) -> Vec<BoundaryEvent> {
        self.boundaries.iter().map(|(_, e)| e.clone()).collect()
    }

    pub fn rtt_chunks(&self) -> Vec<RawRttChunk> {
        self.rtt_chunks.iter().map(|(_, c)| c.clone()).collect()
    }

    pub fn clock_segments(&self) -> &[ClockSegment] {
        &self.clock_segments
    }

    pub fn clock_map(&self) -> ClockMap {
        ClockMap::from_segments(&self.clock_segments)
    }

    pub fn fault_cards(&self) -> &[FaultCard] {
        &self.fault_cards
    }

    pub fn resolved_plan(&self) -> Option<&ResolvedPlan> {
        self.resolved_plan.as_ref()
    }

    /// Bitwise OR of optional header feature bits observed across reopened segments.
    pub fn optional_features_seen(&self) -> u32 {
        self.optional_features_seen
    }

    /// Sorted list of unknown optional frame tags skipped by length while reopening.
    pub fn skipped_optional_tags(&self) -> &[u8] {
        &self.skipped_optional_tags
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

fn is_recoverable_missing_index(err: &RunError) -> bool {
    match err {
        RunError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => true,
        RunError::CorruptManifest(_) => true,
        _ => false,
    }
}

fn open_with_manifest(dir: &Path, manifest: RunManifest) -> RunResult<Arc<OpenedRun>> {
    let mut reasons = match &manifest.completeness {
        RunCompleteness::Incomplete { reasons } => reasons.clone(),
        _ => Vec::new(),
    };
    if !manifest.sealed_marker && !reasons.contains(&IncompleteReason::MissingSealMarker) {
        reasons.push(IncompleteReason::MissingSealMarker);
    }
    let mut dropped_tail_total = 0u64;
    let mut acc = ReopenAcc::default();

    for seg in &manifest.segments {
        let rel = Path::new(&seg.file);
        if rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(RunError::CorruptManifest(format!(
                "unsafe segment path {:?}",
                seg.file
            )));
        }
        let seg_path = dir.join(rel);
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
        acc.merge(decoded);
    }

    let mut summary = manifest.into_summary();
    if summary.clock_segments.is_empty() && !acc.clock_segments.is_empty() {
        summary.clock_segments = acc.clock_segments.clone();
    }
    if summary.fault_cards.is_empty() && !acc.fault_cards.is_empty() {
        summary.fault_cards = acc.fault_cards.clone();
    }
    if !reasons.is_empty() {
        let (actual_samples, bounds) =
            compute_actual_bounds(&acc.batches, &acc.rtt_chunks, &acc.fault_cards);
        summary.total_samples = actual_samples;
        summary.actual_bounds_ns = bounds;
        summary.completeness = if dropped_tail_total > 0 && reasons.len() == 1 {
            RunCompleteness::Recovered {
                dropped_tail_bytes: dropped_tail_total,
            }
        } else {
            RunCompleteness::Incomplete { reasons }
        };
    }

    Ok(Arc::new(OpenedRun {
        summary,
        sources: acc.sources,
        batches: acc.batches,
        boundaries: acc.boundaries,
        rtt_chunks: acc.rtt_chunks,
        clock_segments: acc.clock_segments,
        fault_cards: acc.fault_cards,
        resolved_plan: acc.resolved_plan,
        revision: acc.max_rev,
        optional_features_seen: acc.optional_features_seen,
        skipped_optional_tags: acc.skipped_optional_tags,
    }))
}

fn discover_segment_files(dir: &Path) -> io::Result<Vec<(u64, String, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(stem) = name
            .strip_prefix("seg_")
            .and_then(|s| s.strip_suffix(".hlrec3"))
        {
            if let Ok(seq) = stem.parse::<u64>() {
                found.push((seq, name.to_owned(), path));
            }
        }
    }
    found.sort_by_key(|(seq, _, _)| *seq);
    Ok(found)
}

fn open_without_manifest(dir: &Path, original_err: RunError) -> RunResult<Arc<OpenedRun>> {
    let files = match discover_segment_files(dir) {
        Ok(list) if !list.is_empty() => list,
        _ => return Err(original_err),
    };

    let mut reasons = vec![IncompleteReason::MissingIndex];
    let mut missing_resources = vec![MissingResource::MissingIndex];
    let mut metadata: Option<RunMetadata> = None;
    let mut rtt_descs: BTreeMap<u32, RttChannelDesc> = BTreeMap::new();
    let mut acc = ReopenAcc::default();
    let mut seg_entries = Vec::new();

    for (seq, file_name, path) in files {
        let bytes = fs::metadata(&path)?.len();
        let decoded = read_segment(&path)?;
        if metadata.is_none() {
            metadata = decoded.metadata.clone();
        }
        for desc in &decoded.rtt_channels {
            rtt_descs.insert(desc.channel, desc.clone());
        }
        if decoded.dropped_tail_bytes > 0 {
            reasons.push(IncompleteReason::TruncatedTail {
                dropped_tail_bytes: decoded.dropped_tail_bytes,
            });
        }
        let sealed = decoded.seal.is_some();
        if !sealed && !reasons.contains(&IncompleteReason::MissingSealMarker) {
            reasons.push(IncompleteReason::MissingSealMarker);
        }
        let seg_samples: u64 = decoded
            .batches
            .iter()
            .map(|b| b.batch.samples.len() as u64)
            .sum();
        let seg_min_rev = decoded
            .batches
            .iter()
            .map(|b| b.revision)
            .min()
            .unwrap_or(Revision(0));
        let seg_max_rev = decoded
            .batches
            .iter()
            .map(|b| b.revision)
            .max()
            .unwrap_or(Revision(0));
        let seg_batches: Vec<(Revision, Batch)> = decoded
            .batches
            .iter()
            .map(|b| (b.revision, b.batch.clone()))
            .collect();
        let (_, seg_bounds) =
            compute_actual_bounds(&seg_batches, &decoded.rtt_chunks, &decoded.fault_cards);
        seg_entries.push(SegmentManifestEntry {
            seq,
            file: file_name,
            bytes,
            blake3_hex: decoded.file_blake3.clone(),
            samples: seg_samples,
            t_min_ns: seg_bounds.map(|(lo, _)| lo),
            t_max_ns: seg_bounds.map(|(_, hi)| hi),
            min_revision: seg_min_rev,
            max_revision: seg_max_rev,
            sealed,
        });
        acc.merge(decoded);
    }

    let mut meta = metadata.ok_or(original_err)?;
    if meta.resolved_plan_digest.is_none() {
        meta.resolved_plan_digest = acc.resolved_plan.as_ref().map(|p| p.plan_digest.clone());
    }
    if meta.firmware_digest.is_none() {
        missing_resources.push(MissingResource::MissingElf);
    }
    let source_summaries = reconstruct_source_summaries(&acc.sources, &acc.batches);
    let rtt_summaries = reconstruct_rtt_summaries(&rtt_descs, &acc.rtt_chunks);
    let (total_samples, bounds) =
        compute_actual_bounds(&acc.batches, &acc.rtt_chunks, &acc.fault_cards);
    let storage_bytes = seg_entries.iter().map(|s| s.bytes).sum();

    let summary = RunSummary {
        run_id: meta.run_id,
        format_version: MANIFEST_VERSION_V3,
        completeness: RunCompleteness::Incomplete { reasons },
        firmware_digest: meta.firmware_digest,
        resolved_plan_digest: meta.resolved_plan_digest,
        time_quality: meta.time_quality,
        created_host_ns: meta.created_host_ns,
        planned_window_ns: None,
        actual_bounds_ns: bounds,
        total_samples,
        sources: source_summaries,
        segments: seg_entries,
        pinned_windows: Vec::new(),
        rtt_channels: rtt_summaries,
        clock_segments: acc.clock_segments.clone(),
        fault_cards: acc.fault_cards.clone(),
        missing_resources,
        storage_bytes,
    };

    Ok(Arc::new(OpenedRun {
        summary,
        sources: acc.sources,
        batches: acc.batches,
        boundaries: acc.boundaries,
        rtt_chunks: acc.rtt_chunks,
        clock_segments: acc.clock_segments,
        fault_cards: acc.fault_cards,
        resolved_plan: acc.resolved_plan,
        revision: acc.max_rev,
        optional_features_seen: acc.optional_features_seen,
        skipped_optional_tags: acc.skipped_optional_tags,
    }))
}

#[derive(Default)]
struct ReopenAcc {
    sources: Vec<SourceDesc>,
    batches: Vec<(Revision, Batch)>,
    boundaries: Vec<(Revision, BoundaryEvent)>,
    rtt_chunks: Vec<(Revision, RawRttChunk)>,
    clock_segments: Vec<ClockSegment>,
    fault_cards: Vec<FaultCard>,
    resolved_plan: Option<ResolvedPlan>,
    max_rev: Revision,
    optional_features_seen: u32,
    skipped_optional_tags: Vec<u8>,
}

impl ReopenAcc {
    fn merge(&mut self, decoded: crate::format::DecodedSegment) {
        self.optional_features_seen |= decoded.optional_features;
        for tag in decoded.skipped_optional_tags {
            if !self.skipped_optional_tags.contains(&tag) {
                self.skipped_optional_tags.push(tag);
            }
        }
        self.skipped_optional_tags.sort_unstable();
        for desc in decoded.sources {
            if !self.sources.iter().any(|existing| existing.id == desc.id) {
                self.sources.push(desc);
            }
        }
        for item in decoded.batches {
            if item.revision > self.max_rev {
                self.max_rev = item.revision;
            }
            self.batches.push((item.revision, item.batch));
        }
        for (rev, ev) in decoded.boundaries {
            if rev > self.max_rev {
                self.max_rev = rev;
            }
            self.boundaries.push((rev, ev));
        }
        for (rev, chunk) in decoded.rtt_chunks {
            if rev > self.max_rev {
                self.max_rev = rev;
            }
            self.rtt_chunks.push((rev, chunk));
        }
        for seg in decoded.clock_segments {
            if !self
                .clock_segments
                .iter()
                .any(|existing| existing.epoch == seg.epoch)
            {
                self.clock_segments.push(seg);
            }
        }
        for card in decoded.fault_cards {
            if !self
                .fault_cards
                .iter()
                .any(|existing| existing.card_id == card.card_id)
            {
                self.fault_cards.push(card);
            }
        }
        if self.resolved_plan.is_none() && decoded.resolved_plan.is_some() {
            self.resolved_plan = decoded.resolved_plan;
        }
    }
}

fn compute_actual_bounds(
    batches: &[(Revision, Batch)],
    rtt_chunks: &[(Revision, RawRttChunk)],
    fault_cards: &[FaultCard],
) -> (u64, Option<(i64, i64)>) {
    let mut total_samples = 0u64;
    let mut t_min: Option<i64> = None;
    let mut t_max: Option<i64> = None;
    let mut observe = |t: i64| {
        t_min = Some(t_min.map_or(t, |p| p.min(t)));
        t_max = Some(t_max.map_or(t, |p| p.max(t)));
    };
    for (_, batch) in batches {
        total_samples = total_samples.saturating_add(batch.samples.len() as u64);
        for s in &batch.samples {
            observe(s.host_capture_ns);
        }
    }
    for (_, chunk) in rtt_chunks {
        observe(chunk.host_capture_ns);
    }
    for card in fault_cards {
        observe(card.observed_host_ns);
    }
    (total_samples, t_min.zip(t_max))
}

fn reconstruct_source_summaries(
    sources: &[SourceDesc],
    batches: &[(Revision, Batch)],
) -> Vec<SourceSummary> {
    let mut counts: BTreeMap<SourceId, u64> = BTreeMap::new();
    for (_, batch) in batches {
        *counts.entry(batch.source_id).or_insert(0) += batch.samples.len() as u64;
    }
    sources
        .iter()
        .map(|s| SourceSummary {
            id: s.id,
            name: s.name.clone(),
            unit: s.unit.clone(),
            schema_rev: s.schema_rev,
            samples: counts.get(&s.id).copied().unwrap_or(0),
            capture_gaps: LossCount::default(),
            recorder_dropped: 0,
            time_quality: s.time_quality,
        })
        .collect()
}

fn reconstruct_rtt_summaries(
    descs: &BTreeMap<u32, RttChannelDesc>,
    chunks: &[(Revision, RawRttChunk)],
) -> Vec<RttChannelSummary> {
    let mut map: BTreeMap<u32, (u64, u64, Option<u64>, LossCount, TimeQuality)> = BTreeMap::new();
    for (&id, desc) in descs {
        if let Some(span) = desc.stream {
            map.insert(
                id,
                (
                    0,
                    0,
                    Some(span.start),
                    LossCount::default(),
                    desc.time_quality,
                ),
            );
        }
    }
    for (_, c) in chunks {
        let entry =
            map.entry(c.channel)
                .or_insert((0, 0, None, LossCount::default(), c.time_quality));
        entry.0 += 1;
        entry.1 += c.bytes.len() as u64;
        if let Some(expected) = entry.2 {
            if c.byte_offset > expected {
                entry.3.add_exact(c.byte_offset - expected);
            }
        }
        entry.2 = Some(c.byte_offset.saturating_add(c.bytes.len() as u64));
    }
    let mut out = Vec::new();
    for (&ch, (count, bytes, next, gaps, tq)) in &map {
        let stream = descs.get(&ch).and_then(|d| d.stream);
        let mut gaps = *gaps;
        if let Some(span) = stream {
            if let Some(end) = span.end {
                gaps.add_exact(end.saturating_sub(next.unwrap_or(span.start)));
            } else {
                gaps.mark_unknown();
            }
        }
        let name = descs
            .get(&ch)
            .map_or_else(|| format!("rtt_ch{ch}"), |d| d.name.clone());
        out.push(RttChannelSummary {
            channel: ch,
            name,
            chunks: *count,
            bytes_received: *bytes,
            bytes_persisted: *bytes,
            bytes_dropped: 0,
            stream,
            byte_gaps: gaps,
            time_quality: *tq,
        });
    }
    out
}
