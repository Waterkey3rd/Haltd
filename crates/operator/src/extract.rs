//! Deterministic read-only extraction of canonical [`OperatorInputEvent`] streams
//! from an [`OpenedRun`], with configurable chunking for batch-size invariance (1 / 7 / 4096).

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use haltd_run::{BoundaryKind, OpenedRun, SampleValue, SourceDesc, SourceId, TimeQuality};

use crate::schema::{OperatorInputDecl, OperatorInputEvent};

/// Options controlling how raw evidence is sliced into streaming operator events.
#[derive(Clone, Debug)]
pub struct ExtractOptions {
    /// Maximum bytes per `Bytes` event AND maximum events per delivered batch.
    pub batch_size: usize,
    /// Optional inclusive time filter `[start_ns, end_ns]`.
    pub time_range_ns: Option<(i64, i64)>,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            batch_size: 4096,
            time_range_ns: None,
        }
    }
}

/// Ordered internal record sorted canonically before emitting `OperatorInputEvent`s.
struct RankedEvent {
    t_ns: i64,
    /// Boundaries sort before data at the same timestamp when resetting state (`0`),
    /// data sorts in the middle (`1`), `End` always sorts last (`2`).
    phase: u8,
    stream_id: u32,
    seq_or_offset: u64,
    in_batch_idx: usize,
    event: OperatorInputEvent,
}

/// Extract a deterministic sequence of [`OperatorInputEvent`]s from an offline [`OpenedRun`].
///
/// - Synthesizes explicit `Gap` events whenever RTT `byte_offset` or scalar `source_seq` skips.
/// - Splits `RawRttChunk` payloads into slices of at most `opts.batch_size.max(1)` bytes
///   while preserving each byte's exact `byte_offset`, `host_capture_ns`, `clock_epoch`, and `time_quality`.
/// - Appends an explicit `End` event at stream termination.
pub fn extract_run_events(
    run: &OpenedRun,
    declared_inputs: &[OperatorInputDecl],
    opts: &ExtractOptions,
) -> Vec<OperatorInputEvent> {
    let chunk_cap = opts.batch_size.max(1);
    let source_meta: BTreeMap<SourceId, &SourceDesc> =
        run.sources().iter().map(|s| (s.id, s)).collect();
    let (wanted_rtt, wanted_tracks) = parse_input_filter(declared_inputs);

    let mut ranked = Vec::new();
    collect_boundaries(run, opts.time_range_ns, &mut ranked);
    collect_rtt_chunks(run, &wanted_rtt, chunk_cap, opts.time_range_ns, &mut ranked);
    collect_samples(
        run,
        &source_meta,
        &wanted_tracks,
        opts.time_range_ns,
        &mut ranked,
    );

    ranked.sort_by_key(|r| {
        (
            r.t_ns,
            r.phase,
            r.stream_id,
            r.seq_or_offset,
            r.in_batch_idx,
        )
    });

    let last_t = ranked.last().map(|r| r.t_ns);
    let mut events: Vec<OperatorInputEvent> = ranked.into_iter().map(|r| r.event).collect();
    if !matches!(events.last(), Some(OperatorInputEvent::End { .. })) {
        events.push(OperatorInputEvent::End {
            host_time_ns: last_t,
        });
    }
    events
}

/// Partition an event stream into batches of at most `batch_size.max(1)` events.
pub fn chunk_events(
    events: &[OperatorInputEvent],
    batch_size: usize,
) -> Vec<&[OperatorInputEvent]> {
    let cap = batch_size.max(1);
    events.chunks(cap).collect()
}

fn parse_input_filter(inputs: &[OperatorInputDecl]) -> (Option<Vec<u32>>, Option<Vec<String>>) {
    if inputs.is_empty() {
        return (None, None);
    }
    let mut rtt = Vec::new();
    let mut all_byte_streams = false;
    let mut tracks = Vec::new();
    for decl in inputs {
        match decl {
            OperatorInputDecl::RawRtt { channel } => rtt.push(*channel),
            OperatorInputDecl::ByteStream { channel: Some(ch) } => rtt.push(*ch),
            OperatorInputDecl::ByteStream { channel: None } => all_byte_streams = true,
            OperatorInputDecl::ScalarTrack { name } => tracks.push(name.clone()),
        }
    }
    let rtt_filter = if all_byte_streams { None } else { Some(rtt) };
    (rtt_filter, Some(tracks))
}

fn in_time_range(t_ns: i64, range: Option<(i64, i64)>) -> bool {
    match range {
        Some((lo, hi)) => t_ns >= lo && t_ns <= hi,
        None => true,
    }
}

fn collect_boundaries(run: &OpenedRun, range: Option<(i64, i64)>, out: &mut Vec<RankedEvent>) {
    for ev in run.boundaries() {
        if !in_time_range(ev.host_time_ns, range) {
            continue;
        }
        let (phase, mapped) = match ev.kind {
            BoundaryKind::Gap {
                source_id,
                missed_samples,
                reason,
            } => {
                // RTT byte_offset jumps are synthesized with exact channel & chunk timestamp
                // inside `collect_rtt_chunks`, avoiding cross-channel bleed and duplicates.
                if source_id.is_none() && reason.starts_with("rtt ch") {
                    continue;
                }
                (
                    0,
                    OperatorInputEvent::Gap {
                        channel: None,
                        source_id: source_id.map(|s| s.0),
                        host_time_ns: ev.host_time_ns,
                        missed: missed_samples,
                        reason,
                    },
                )
            }
            BoundaryKind::Reset => (
                0,
                OperatorInputEvent::Reset {
                    host_time_ns: ev.host_time_ns,
                },
            ),
            BoundaryKind::ClockReanchor {
                previous_epoch,
                new_epoch,
            } => (
                0,
                OperatorInputEvent::ClockReanchor {
                    host_time_ns: ev.host_time_ns,
                    previous_epoch,
                    new_epoch,
                },
            ),
            BoundaryKind::BuildChanged { firmware_digest } => (
                0,
                OperatorInputEvent::BuildChanged {
                    host_time_ns: ev.host_time_ns,
                    firmware_digest,
                },
            ),
            BoundaryKind::End => (
                2,
                OperatorInputEvent::End {
                    host_time_ns: Some(ev.host_time_ns),
                },
            ),
            BoundaryKind::Stop | BoundaryKind::Resume => continue,
        };
        out.push(RankedEvent {
            t_ns: ev.host_time_ns,
            phase,
            stream_id: 0,
            seq_or_offset: ev.seq,
            in_batch_idx: 0,
            event: mapped,
        });
    }
}

fn collect_rtt_chunks(
    run: &OpenedRun,
    wanted_rtt: &Option<Vec<u32>>,
    chunk_cap: usize,
    range: Option<(i64, i64)>,
    out: &mut Vec<RankedEvent>,
) {
    let mut chunks = run.rtt_chunks();
    chunks.sort_by_key(|c| (c.channel, c.byte_offset, c.host_capture_ns));

    let mut expected_offset: BTreeMap<u32, u64> = BTreeMap::new();
    let summary = run.summary();
    let spans = || {
        summary.rtt_channels.iter().filter_map(|desc| {
            if range.is_some()
                || wanted_rtt
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(&desc.channel))
            {
                return None;
            }
            Some((desc.channel, desc.stream?))
        })
    };
    for (channel, span) in spans() {
        expected_offset.insert(channel, span.start);
    }
    fn gap(out: &mut Vec<RankedEvent>, channel: u32, start: u64, end: u64, t_ns: i64) {
        if end > start {
            out.push(RankedEvent {
                t_ns,
                phase: 1,
                stream_id: channel,
                seq_or_offset: start,
                in_batch_idx: 0,
                event: OperatorInputEvent::Gap {
                    channel: Some(channel),
                    source_id: None,
                    host_time_ns: t_ns,
                    missed: Some(end - start),
                    reason: format!("rtt ch{channel} byte_offset jumped from {start} to {end}"),
                },
            });
        }
    }
    for chunk in chunks {
        if let Some(allowed) = wanted_rtt {
            if !allowed.contains(&chunk.channel) {
                continue;
            }
        }
        if !in_time_range(chunk.host_capture_ns, range) {
            continue;
        }
        if let Some(&prev_end) = expected_offset.get(&chunk.channel) {
            gap(
                out,
                chunk.channel,
                prev_end,
                chunk.byte_offset,
                chunk.host_capture_ns,
            );
        }
        let end_off = chunk.byte_offset.saturating_add(chunk.bytes.len() as u64);
        expected_offset.insert(chunk.channel, end_off);

        let mut offset_in_chunk = 0usize;
        while offset_in_chunk < chunk.bytes.len() {
            let take = (chunk.bytes.len() - offset_in_chunk).min(chunk_cap);
            let slice = &chunk.bytes[offset_in_chunk..offset_in_chunk + take];
            let sub_offset = chunk.byte_offset.saturating_add(offset_in_chunk as u64);
            out.push(RankedEvent {
                t_ns: chunk.host_capture_ns,
                phase: 1,
                stream_id: chunk.channel,
                seq_or_offset: sub_offset,
                in_batch_idx: offset_in_chunk,
                event: OperatorInputEvent::Bytes {
                    channel: chunk.channel,
                    byte_offset: sub_offset,
                    host_capture_ns: chunk.host_capture_ns,
                    raw_tick: chunk.raw_tick,
                    clock_epoch: chunk.clock_epoch,
                    time_quality: chunk.time_quality,
                    read_boundary: offset_in_chunk == 0 && chunk.read_boundary,
                    data_base64: BASE64.encode(slice),
                },
            });
            offset_in_chunk += take;
        }
    }
    for (channel, span) in spans() {
        if let Some(end) = span.end {
            gap(
                out,
                channel,
                expected_offset[&channel],
                end,
                summary
                    .actual_bounds_ns
                    .map_or(summary.created_host_ns, |(_, t)| t),
            );
        }
    }
}

fn collect_samples(
    run: &OpenedRun,
    source_meta: &BTreeMap<SourceId, &SourceDesc>,
    wanted_tracks: &Option<Vec<String>>,
    range: Option<(i64, i64)>,
    out: &mut Vec<RankedEvent>,
) {
    let clock_segments = run.clock_segments();
    let mut expected_seq: BTreeMap<SourceId, u64> = BTreeMap::new();

    for batch in run.batches() {
        let meta = source_meta.get(&batch.source_id).copied();
        let name = meta
            .map(|m| m.name.clone())
            .unwrap_or_else(|| format!("source_{}", batch.source_id.0));
        if let Some(allowed) = wanted_tracks {
            if !allowed.iter().any(|n| n == &name) {
                continue;
            }
        }
        let unit = meta.and_then(|m| m.unit.clone());
        let time_quality = meta.map_or(TimeQuality::Unknown, |m| m.time_quality);

        for (in_idx, pt) in batch.samples.iter().enumerate() {
            if !in_time_range(pt.host_capture_ns, range) {
                continue;
            }
            if let Some(&prev_next) = expected_seq.get(&batch.source_id) {
                if pt.source_seq > prev_next {
                    out.push(RankedEvent {
                        t_ns: pt.host_capture_ns,
                        phase: 0,
                        stream_id: batch.source_id.0,
                        seq_or_offset: prev_next,
                        in_batch_idx: 0,
                        event: OperatorInputEvent::Gap {
                            channel: None,
                            source_id: Some(batch.source_id.0),
                            host_time_ns: pt.host_capture_ns,
                            missed: Some(pt.source_seq - prev_next),
                            reason: format!(
                                "source {} seq jumped from {prev_next} to {}",
                                name, pt.source_seq
                            ),
                        },
                    });
                }
            }
            expected_seq.insert(batch.source_id, pt.source_seq.saturating_add(1));

            let clock_epoch = infer_epoch(clock_segments, pt.host_capture_ns);
            out.push(RankedEvent {
                t_ns: pt.host_capture_ns,
                phase: 1,
                stream_id: batch.source_id.0,
                seq_or_offset: pt.source_seq,
                in_batch_idx: in_idx,
                event: OperatorInputEvent::from_sample(
                    batch.source_id,
                    &name,
                    unit.as_deref(),
                    time_quality,
                    pt,
                    clock_epoch,
                ),
            });
        }
    }
}

/// Infer the active clock epoch for a scalar sample timestamp from recorded clock segments.
pub(crate) fn infer_epoch(segments: &[haltd_run::ClockSegment], host_ns: i64) -> u64 {
    segments
        .iter()
        .filter(|s| s.anchor_host_ns <= host_ns)
        .max_by_key(|s| (s.anchor_host_ns, s.epoch))
        .map_or(0, |s| s.epoch)
}

impl OperatorInputEvent {
    /// Shared live/replay conversion. Absence and invalidity have distinct wire semantics.
    pub fn from_sample(
        id: SourceId,
        name: &str,
        unit: Option<&str>,
        time_quality: TimeQuality,
        pt: &haltd_run::SamplePoint,
        clock_epoch: u64,
    ) -> Self {
        let (value, invalid) = match pt.value {
            SampleValue::Value(v) => (Some(v), false),
            SampleValue::Missing => (None, false),
            SampleValue::Invalid => (None, true),
        };
        Self::Sample {
            source_id: id.0,
            source_name: name.to_owned(),
            unit: unit.map(str::to_owned),
            source_seq: pt.source_seq,
            host_capture_ns: pt.host_capture_ns,
            raw_tick: pt.raw_tick,
            clock_epoch,
            time_quality,
            value,
            invalid,
        }
    }
}
