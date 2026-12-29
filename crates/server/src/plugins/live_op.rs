//! Live real-time operator runner bridging `Tsdb`, hardware `Rtt`, and external byte
//! channels into the exact same [`StreamingOperatorSession`] used offline.
//!
//! Guarantees:
//! - Non-blocking cursor subscriptions: slow or crashed operators only skip old chunks
//!   and increment `subscriber_skipped`; they never backpressure `ProbeActor`, HSS, RTT
//!   reading, or `RunEngine`.
//! - Optional fixed 2-stage live alignment reusing `haltd_run::LiveWatermarkAligner`
//!   and `haltd_operator::asof_backward`.
//! - Derived waveforms write ONLY to `SourceRole::Derived` (never raw `HLREC v3` segments);
//!   `Span`/`Table`/`DiagnosticCard` route into bounded `ExternalSourceRegistry` overlays
//!   with explicit `tentative`, `late_arrivals`, and `subscriber_skipped` badges.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::live_join::LiveJoin;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use haltd_operator::{
    DerivedOutput, DerivedSink, DiagnosticCard, ExecutionLimits, OperatorInputDecl,
    OperatorInputEvent, OperatorManifest, OperatorSessionContext, SpanSeverity,
    StreamingOperatorSession,
};
use haltd_run::{SamplePoint, SampleValue, SourceId, TimeQuality};
use rtt::Rtt;
use serde::Serialize;
use serde_json::Value;
use tsdb::Tsdb;

use crate::runtime::{ExternalSourceRegistry, RegisterSeriesSpec, RunService, SourceRole};

const LIVE_POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_READ_PER_TICK: usize = 2048;

/// Optional fixed 2-stage live alignment (`decoded waveform -> AsOf(reference) -> anomaly span`).
#[derive(Clone, Debug)]
pub struct LiveAlignConfig {
    pub decoded_waveform_id: String,
    pub reference_signal: String,
    pub tolerance_ns: i64,
    pub watermark_ns: i64,
    pub anomaly_threshold: f64,
}

/// Specification for attaching one read-only operator to live daemon streams.
#[derive(Clone, Debug)]
pub struct LiveAttachSpec {
    pub operator_id: String,
    pub plugin_id: String,
    pub manifest: OperatorManifest,
    pub manifest_dir: Option<PathBuf>,
    pub config: Value,
    pub session_context: OperatorSessionContext,
    /// Optional dynamic byte-stream channel binding (RTT `0..15` or external `16+`).
    pub channel_override: Option<u32>,
    pub align: Option<LiveAlignConfig>,
    pub batch_timeout: Duration,
    pub from_start: bool,
}

/// Live telemetry counters for one attached real-time operator.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveOperatorStatus {
    pub operator_id: String,
    pub plugin_id: String,
    pub channel: Option<u32>,
    pub running: bool,
    pub tentative: bool,
    pub batches_processed: u64,
    pub subscriber_skipped: u64,
    pub late_arrivals: u64,
    pub derived_series_ids: Vec<u32>,
    pub last_error: Option<String>,
}

struct SharedLiveStats {
    running: AtomicBool,
    tentative: AtomicBool,
    batches_processed: AtomicU64,
    subscriber_skipped: AtomicU64,
    late_arrivals: AtomicU64,
    derived_series_ids: Mutex<Vec<u32>>,
    last_error: Mutex<Option<String>>,
}

/// Active background handle for one live real-time operator.
pub struct LiveOperatorHandle {
    operator_id: String,
    plugin_id: String,
    channel: Option<u32>,
    stop: Arc<AtomicBool>,
    stats: Arc<SharedLiveStats>,
    thread: Option<JoinHandle<()>>,
}

impl LiveOperatorHandle {
    pub fn spawn(
        spec: LiveAttachSpec,
        tsdb: Arc<Tsdb>,
        rtt: Arc<Rtt>,
        external: Arc<ExternalSourceRegistry>,
        runs: Arc<RunServiceProxy>,
    ) -> Result<Self, String> {
        let limits = ExecutionLimits {
            timeout: spec.batch_timeout,
            ..ExecutionLimits::default()
        };
        let session = StreamingOperatorSession::spawn_with_context(
            spec.manifest.clone(),
            spec.manifest_dir.as_deref(),
            &spec.config,
            &spec.session_context,
            format!("live:{}", spec.operator_id),
            limits,
        )
        .map_err(|e| e.to_string())?;

        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(SharedLiveStats {
            running: AtomicBool::new(true),
            tentative: AtomicBool::new(false),
            batches_processed: AtomicU64::new(0),
            subscriber_skipped: AtomicU64::new(0),
            late_arrivals: AtomicU64::new(0),
            derived_series_ids: Mutex::new(Vec::new()),
            last_error: Mutex::new(None),
        });

        let stop_flag = Arc::clone(&stop);
        let stats_ref = Arc::clone(&stats);
        let op_id = spec.operator_id.clone();
        let plugin_id = spec.plugin_id.clone();
        let bound_channel = spec.channel_override.or_else(|| {
            spec.manifest.inputs.iter().find_map(|d| match d {
                OperatorInputDecl::RawRtt { channel } => Some(*channel),
                OperatorInputDecl::ByteStream { channel } => *channel,
                OperatorInputDecl::ScalarTrack { .. } => None,
            })
        });
        let thread = thread::Builder::new()
            .name(format!("live-op-{}", sanitize_thread_name(&op_id)))
            .spawn(move || {
                run_live_loop(
                    spec, session, tsdb, rtt, external, runs, stop_flag, stats_ref,
                );
            })
            .map_err(|e| format!("failed to spawn live operator thread: {e}"))?;

        Ok(Self {
            operator_id: op_id,
            plugin_id,
            channel: bound_channel,
            stop,
            stats,
            thread: Some(thread),
        })
    }

    pub fn status(&self) -> LiveOperatorStatus {
        let skipped = self.stats.subscriber_skipped.load(Ordering::Relaxed);
        let late = self.stats.late_arrivals.load(Ordering::Relaxed);
        LiveOperatorStatus {
            operator_id: self.operator_id.clone(),
            plugin_id: self.plugin_id.clone(),
            channel: self.channel,
            running: self.stats.running.load(Ordering::Relaxed),
            tentative: self.stats.tentative.load(Ordering::Relaxed) || late > 0 || skipped > 0,
            batches_processed: self.stats.batches_processed.load(Ordering::Relaxed),
            subscriber_skipped: skipped,
            late_arrivals: late,
            derived_series_ids: self
                .stats
                .derived_series_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            last_error: self
                .stats
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LiveOperatorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Lightweight indirection avoiding cyclic `Arc<V2Runtime>` ownership while passing `RunService`.
#[derive(Default)]
pub struct RunServiceProxy {
    inner: RunService,
}

impl RunServiceProxy {
    /// Derived tracks NEVER persist into raw Runs, so live operators pass an inactive RunService.
    pub fn derived_only() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

#[allow(clippy::too_many_arguments)]
fn run_live_loop(
    spec: LiveAttachSpec,
    mut session: StreamingOperatorSession,
    tsdb: Arc<Tsdb>,
    rtt: Arc<Rtt>,
    external: Arc<ExternalSourceRegistry>,
    runs: Arc<RunServiceProxy>,
    stop: Arc<AtomicBool>,
    stats: Arc<SharedLiveStats>,
) {
    let mut scalar_cursors: BTreeMap<String, (Option<u32>, u64, u64)> = BTreeMap::new();
    let mut byte_cursors: BTreeMap<u32, (u64, Option<u64>)> = BTreeMap::new();
    let mut derived_map: BTreeMap<String, u32> = BTreeMap::new();

    let insert_byte_cursor = |ch: u32, map: &mut BTreeMap<u32, (u64, Option<u64>)>| {
        let (tail, generation) = if ch < 16 {
            (if spec.from_start { 0 } else { rtt.raw_tail(ch) }, None)
        } else {
            (
                if spec.from_start {
                    0
                } else {
                    external.byte_channel_tail(ch).unwrap_or(0)
                },
                external.byte_channel_generation(ch),
            )
        };
        map.insert(ch, (tail, generation));
    };

    if let Some(ch) = spec.channel_override {
        insert_byte_cursor(ch, &mut byte_cursors);
    }
    for decl in &spec.manifest.inputs {
        match decl {
            OperatorInputDecl::ScalarTrack { name } => {
                let init_cursor = find_series_by_name(&tsdb, name)
                    .map(|s| (Some(s.id()), if spec.from_start { 0 } else { s.total() }, 0))
                    .unwrap_or((None, 0, 0));
                scalar_cursors.insert(name.clone(), init_cursor);
            }
            OperatorInputDecl::RawRtt { channel } if spec.channel_override.is_none() => {
                insert_byte_cursor(*channel, &mut byte_cursors);
            }
            OperatorInputDecl::ByteStream { channel: Some(ch) }
                if spec.channel_override.is_none() =>
            {
                insert_byte_cursor(*ch, &mut byte_cursors);
            }
            OperatorInputDecl::ByteStream { channel: None } | OperatorInputDecl::RawRtt { .. } => {}
            OperatorInputDecl::ByteStream { channel: Some(_) } => {}
        }
    }

    // Optional live reference signal cursor + watermark aligner for fixed 2-stage live join.
    let mut ref_cursor: Option<(String, Option<u32>, u64, u64)> = spec.align.as_ref().map(|a| {
        let (sid, cur) = find_series_by_name(&tsdb, &a.reference_signal)
            .map(|s| (Some(s.id()), if spec.from_start { 0 } else { s.total() }))
            .unwrap_or((None, 0));
        (a.reference_signal.clone(), sid, cur, 1)
    });
    let mut join = spec.align.as_ref().map(LiveJoin::new);

    while !stop.load(Ordering::SeqCst) {
        let mut events: Vec<OperatorInputEvent> = Vec::new();
        let mut tick_skipped = 0u64;

        // 1. Poll declared scalar inputs.
        for (name, (sid_opt, cursor, next_seq)) in &mut scalar_cursors {
            let previous = *sid_opt;
            let Some(series) = resolve_input(&tsdb, name, sid_opt, cursor, next_seq) else {
                continue;
            };
            let sid = series.id();
            if previous.is_some() && previous != Some(sid) {
                events.push(OperatorInputEvent::Gap {
                    channel: None,
                    source_id: Some(sid),
                    host_time_ns: tsdb.now_ns(),
                    missed: None,
                    reason: format!("scalar input {name} restarted and rebound"),
                });
            }
            let (points, dropped, unit, quality) = read_input(&external, &series, cursor);
            tick_skipped = tick_skipped.saturating_add(dropped);
            if dropped > 0 {
                events.push(OperatorInputEvent::Gap {
                    channel: None,
                    source_id: Some(sid),
                    host_time_ns: points
                        .first()
                        .map_or_else(|| tsdb.now_ns(), |p| p.host_capture_ns),
                    missed: Some(dropped),
                    reason: "live subscriber skipped overwritten ring samples".to_owned(),
                });
                *next_seq = 0;
            }
            for point in points {
                if *next_seq > 0 && point.source_seq > *next_seq {
                    events.push(OperatorInputEvent::Gap {
                        channel: None,
                        source_id: Some(sid),
                        host_time_ns: point.host_capture_ns,
                        missed: Some(point.source_seq - *next_seq),
                        reason: format!(
                            "source {name} seq jumped from {next_seq} to {}",
                            point.source_seq
                        ),
                    });
                }
                *next_seq = point.source_seq.saturating_add(1);
                events.push(OperatorInputEvent::from_sample(
                    SourceId(sid),
                    name,
                    unit.as_deref(),
                    quality,
                    &point,
                    0,
                ));
            }
        }

        // 2. Poll declared raw byte channels (RTT < 16 via raw tap or external >= 16).
        for (&channel, (cursor, generation)) in &mut byte_cursors {
            if channel < 16 {
                if let Ok((chunks, next)) = rtt.raw_read_since(channel, *cursor, 64) {
                    if !chunks.is_empty() {
                        if chunks[0].byte_offset > *cursor {
                            let missed = chunks[0].byte_offset - *cursor;
                            tick_skipped = tick_skipped.saturating_add(missed);
                            events.push(OperatorInputEvent::Gap {
                                channel: Some(channel),
                                source_id: None,
                                host_time_ns: chunks[0].host_capture_ns,
                                missed: Some(missed),
                                reason: "live RTT raw tap ring wrapped".to_owned(),
                            });
                        }
                        *cursor = next;
                        for c in chunks {
                            events.push(OperatorInputEvent::Bytes {
                                channel: c.channel,
                                byte_offset: c.byte_offset,
                                host_capture_ns: c.host_capture_ns,
                                raw_tick: None,
                                clock_epoch: 0,
                                time_quality: TimeQuality::HostCaptureOnly,
                                read_boundary: true,
                                data_base64: BASE64.encode(&c.bytes),
                            });
                        }
                    }
                }
            } else {
                if rebind_byte_channel(&external, channel, cursor, generation) {
                    events.push(OperatorInputEvent::Gap {
                        channel: Some(channel),
                        source_id: None,
                        host_time_ns: tsdb.now_ns(),
                        missed: None,
                        reason: format!("external byte channel {channel} restarted and rebound"),
                    });
                }
                if let Ok((chunks, next)) = external.read_bytes_since(channel, *cursor, 64) {
                    if !chunks.is_empty() {
                        if chunks[0].byte_offset > *cursor {
                            let missed = chunks[0].byte_offset - *cursor;
                            tick_skipped = tick_skipped.saturating_add(missed);
                            events.push(OperatorInputEvent::Gap {
                                channel: Some(channel),
                                source_id: None,
                                host_time_ns: chunks[0].host_capture_ns,
                                missed: Some(missed),
                                reason: "live external byte channel wrapped".to_owned(),
                            });
                        }
                        *cursor = next;
                        for c in chunks {
                            events.push(OperatorInputEvent::Bytes {
                                channel: c.channel,
                                byte_offset: c.byte_offset,
                                host_capture_ns: c.host_capture_ns,
                                raw_tick: None,
                                clock_epoch: c.clock_epoch,
                                time_quality: c.time_quality,
                                read_boundary: c.read_boundary,
                                data_base64: BASE64.encode(&c.bytes),
                            });
                        }
                    }
                }
            }
        }

        // 3. Poll optional reference signal for fixed 2-stage live alignment.
        let mut has_reference = false;
        if let (Some((ref_name, sid_opt, cursor, next_seq)), Some(join), Some(cfg)) =
            (&mut ref_cursor, &mut join, &spec.align)
        {
            let previous = *sid_opt;
            let current = resolve_input(&tsdb, ref_name, sid_opt, cursor, next_seq);
            if previous.is_some() && previous != *sid_opt {
                *join = LiveJoin::new(cfg);
                join.note_gap(
                    tsdb.now_ns(),
                    None,
                    format!("reference signal {ref_name} restarted and rebound"),
                );
                stats.tentative.store(true, Ordering::Relaxed);
            }
            if let Some(series) = current {
                let (pts, dropped, unit, quality) = read_input(&external, &series, cursor);
                join.set_reference_meta(unit, quality);
                if dropped > 0 {
                    join.note_gap(
                        pts.first()
                            .map_or_else(|| tsdb.now_ns(), |p| p.host_capture_ns),
                        Some(dropped),
                        "live reference skipped overwritten ring samples".to_owned(),
                    );
                }
                tick_skipped = tick_skipped.saturating_add(dropped);
                has_reference = !pts.is_empty();
                join.reference(pts);
            }
        }

        if tick_skipped > 0 {
            stats
                .subscriber_skipped
                .fetch_add(tick_skipped, Ordering::Relaxed);
        }

        let idle = events.is_empty();
        if idle && !has_reference && !join.as_ref().is_some_and(LiveJoin::idle_due) {
            thread::sleep(LIVE_POLL_INTERVAL);
            continue;
        }
        if events
            .iter()
            .any(|ev| matches!(ev, OperatorInputEvent::Gap { .. }))
        {
            stats.tentative.store(true, Ordering::Relaxed);
        }
        let result = if idle {
            Ok(DerivedSink::default().into_output(
                &spec.manifest,
                String::new(),
                String::new(),
                String::new(),
            ))
        } else {
            session.process_batch(&events)
        };
        match result {
            Ok(mut out) => {
                if !idle {
                    stats.batches_processed.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(join) = &mut join {
                    let (late, pressure) = join.process(&mut out, false);
                    stats.late_arrivals.fetch_add(late, Ordering::Relaxed);
                    if pressure {
                        stats.tentative.store(true, Ordering::Relaxed);
                    }
                }
                publish_derived_output(
                    &spec.operator_id,
                    &out,
                    &tsdb,
                    &external,
                    &runs.inner,
                    &mut derived_map,
                    &stats,
                );
            }
            Err(err) => {
                stats.tentative.store(true, Ordering::Relaxed);
                *stats.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(err.to_string());
                // Emit a diagnostic warning card so UI sees why the live operator stopped.
                let err_out = DerivedOutput {
                    schema_version: 1,
                    operator_id: spec.operator_id.clone(),
                    operator_version: spec.manifest.version.clone(),
                    run_id: format!("live:{}", spec.operator_id),
                    input_digest: "live".to_owned(),
                    cache_key: String::new(),
                    waveforms: Vec::new(),
                    tables: Vec::new(),
                    spans: Vec::new(),
                    diagnostics: vec![DiagnosticCard {
                        id: format!("{}.runtime_error", spec.operator_id),
                        title: format!("Live operator {} isolated", spec.operator_id),
                        severity: SpanSeverity::Error,
                        t_ns: Some(tsdb.now_ns()),
                        summary: err.to_string(),
                        metrics: BTreeMap::new(),
                        evidence: Vec::new(),
                        note: "Fault isolated from ProbeActor, sampling, and active HLREC v3 recording."
                            .to_owned(),
                    }],
                    warnings: vec![err.to_string()],
                };
                external.ingest_live_derived(
                    &spec.operator_id,
                    &err_out,
                    true,
                    stats.late_arrivals.load(Ordering::Relaxed),
                    stats.subscriber_skipped.load(Ordering::Relaxed),
                );
                break;
            }
        }
    }

    if let Ok(mut final_out) = session.finish() {
        if let Some(join) = &mut join {
            let (late, _) = join.process(&mut final_out, true);
            stats.late_arrivals.fetch_add(late, Ordering::Relaxed);
        }
        publish_derived_output(
            &spec.operator_id,
            &final_out,
            &tsdb,
            &external,
            &runs.inner,
            &mut derived_map,
            &stats,
        );
    }
    stats.running.store(false, Ordering::Relaxed);
}

fn publish_derived_output(
    operator_id: &str,
    out: &DerivedOutput,
    tsdb: &Tsdb,
    external: &ExternalSourceRegistry,
    derived_runs: &RunService,
    derived_map: &mut BTreeMap<String, u32>,
    stats: &SharedLiveStats,
) {
    for wf in &out.waveforms {
        if wf.points.is_empty() {
            continue;
        }
        let sid = match derived_map.get(&wf.id).copied() {
            Some(id) => id,
            None => {
                let Ok(info) = external.register_series(
                    tsdb,
                    RegisterSeriesSpec {
                        name: wf.id.clone(),
                        role: SourceRole::Derived,
                        source_group: Some(operator_id.to_owned()),
                        group: Some(format!("derived:{operator_id}")),
                        color: None,
                        unit: wf.unit.clone(),
                        time_quality: wf.time_quality,
                        owner_id: Some(operator_id.to_owned()),
                    },
                ) else {
                    continue;
                };
                derived_map.insert(wf.id.clone(), info.series_id);
                let mut ids = stats
                    .derived_series_ids
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !ids.contains(&info.series_id) {
                    ids.push(info.series_id);
                }
                info.series_id
            }
        };
        let pts: Vec<(i64, SampleValue)> = wf
            .points
            .iter()
            .map(|p| {
                let val = if p.invalid {
                    SampleValue::Invalid
                } else {
                    match p.value {
                        Some(v) => SampleValue::finite(v),
                        None => SampleValue::Missing,
                    }
                };
                (p.t_ns, val)
            })
            .collect();
        let _ = external.push_samples(tsdb, derived_runs, sid, &pts, None);
    }

    let late = stats.late_arrivals.load(Ordering::Relaxed);
    let skipped = stats.subscriber_skipped.load(Ordering::Relaxed);
    if out
        .waveforms
        .iter()
        .any(|wf| wf.points.iter().any(|pt| pt.tentative))
    {
        stats.tentative.store(true, Ordering::Relaxed);
    }
    let tentative = stats.tentative.load(Ordering::Relaxed) || late > 0 || skipped > 0;
    if tentative
        || !out.waveforms.is_empty()
        || !out.spans.is_empty()
        || !out.tables.is_empty()
        || !out.diagnostics.is_empty()
        || !out.warnings.is_empty()
    {
        external.ingest_live_derived(operator_id, out, tentative, late, skipped);
    }
}

fn read_input(
    external: &ExternalSourceRegistry,
    series: &tsdb::Series,
    cursor: &mut u64,
) -> (Vec<SamplePoint>, u64, Option<String>, TimeQuality) {
    if series.origin() != tsdb::SeriesOrigin::Native {
        if let Some((info, points, skipped)) =
            external.read_scalar_tail(series.id(), cursor, MAX_READ_PER_TICK)
        {
            return (points, skipped, info.unit, info.time_quality);
        }
        return (vec![], 0, None, TimeQuality::Unknown);
    }
    let chunk = series.read_since(*cursor, MAX_READ_PER_TICK);
    let first = cursor.saturating_add(chunk.dropped).saturating_add(1);
    *cursor = chunk.next;
    let points = chunk
        .t
        .into_iter()
        .zip(chunk.v)
        .enumerate()
        .map(|(i, (host_capture_ns, v))| SamplePoint {
            source_seq: first.saturating_add(i as u64),
            host_capture_ns,
            raw_tick: None,
            value: SampleValue::finite(v),
        })
        .collect();
    (points, chunk.dropped, None, TimeQuality::HostCaptureOnly)
}

// Existing rings are anchored when the operator starts. A later registration
// has no pre-attach history, so read it from its own first sequence.
fn resolve_input(
    tsdb: &Tsdb,
    name: &str,
    id: &mut Option<u32>,
    cursor: &mut u64,
    next_seq: &mut u64,
) -> Option<Arc<tsdb::Series>> {
    if let Some(series) = id.and_then(|sid| tsdb.get(sid)) {
        return Some(series);
    }
    *id = None;
    let series = find_series_by_name(tsdb, name)?;
    *id = Some(series.id());
    *cursor = 0;
    *next_seq = 0;
    Some(series)
}

fn find_series_by_name(tsdb: &Tsdb, name: &str) -> Option<Arc<tsdb::Series>> {
    tsdb.list().into_iter().find(|s| s.meta().name == name)
}

fn rebind_byte_channel(
    external: &ExternalSourceRegistry,
    channel: u32,
    cursor: &mut u64,
    generation: &mut Option<u64>,
) -> bool {
    let Some(current) = external.byte_channel_generation(channel) else {
        return false;
    };
    let restarted = generation.is_some_and(|prev| prev != current);
    if restarted {
        *cursor = 0;
    }
    *generation = Some(current);
    restarted
}

fn sanitize_thread_name(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(24)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_tail_preserves_nonmonotonic_times_quality_and_missing_vs_invalid() {
        let db = Tsdb::default();
        let ext = ExternalSourceRegistry::new();
        let runs = RunService::new();
        let quality = TimeQuality::TargetSynced {
            estimated_error_ns: 17,
        };
        let info = ext
            .register_series(
                &db,
                RegisterSeriesSpec {
                    name: "iq".into(),
                    role: SourceRole::Source,
                    source_group: None,
                    group: None,
                    color: None,
                    unit: Some("A".into()),
                    time_quality: quality,
                    owner_id: None,
                },
            )
            .unwrap();
        let id = info.series_id;
        let ring = db.get(id).unwrap();
        ext.push_samples(
            &db,
            &runs,
            id,
            &[(20, SampleValue::Missing), (10, SampleValue::Invalid)],
            Some(9),
        )
        .unwrap();
        let mut cursor = 0;
        let (points, dropped, unit, tq) = read_input(&ext, &ring, &mut cursor);
        assert_eq!((cursor, dropped, tq), (2, 0, quality));
        assert_eq!(unit.as_deref(), Some("A"));
        let event = |i: usize| {
            OperatorInputEvent::from_sample(SourceId(id), "iq", unit.as_deref(), tq, &points[i], 0)
        };
        assert!(matches!(
            event(0),
            OperatorInputEvent::Sample {
                source_seq: 9,
                host_capture_ns: 20,
                value: None,
                invalid: false,
                ..
            }
        ));
        assert!(matches!(
            event(1),
            OperatorInputEvent::Sample {
                source_seq: 10,
                host_capture_ns: 10,
                value: None,
                invalid: true,
                ..
            }
        ));
        ext.push_samples(
            &db,
            &runs,
            id,
            &vec![(40, SampleValue::Value(1.)); 8192],
            None,
        )
        .unwrap();
        let (_, dropped, _, _) = read_input(&ext, &ring, &mut 0);
        assert_eq!(dropped, 2);
        assert_eq!(read_input(&ext, &ring, &mut cursor).1, 0);
    }

    #[test]
    fn replacement_input_starts_at_its_own_first_sample() {
        let db = Tsdb::default();
        let old = db.create_series("sim".into(), None, None);
        let (mut id, mut cursor, mut seq) = (Some(old.id()), 99, 100);
        db.remove_series(old.id());
        let new = db.create_series("sim".into(), None, None);
        new.push(1, 2.);
        let input = resolve_input(&db, "sim", &mut id, &mut cursor, &mut seq).unwrap();
        assert_eq!((id, cursor, seq), (Some(new.id()), 0, 0));
        assert_eq!(input.read_since(cursor, 1).v, vec![2.]);
    }

    #[test]
    fn byte_channel_restart_resets_cursor_and_reports_rebind_gap() {
        let ext = ExternalSourceRegistry::new();
        let runs = RunService::new();
        let spec = crate::runtime::RegisterByteChannelSpec {
            channel: Some(25),
            name: "can.rebind".into(),
            role: SourceRole::Source,
            source_group: None,
            time_quality: TimeQuality::HostCaptureOnly,
            owner_id: Some("p.can".into()),
        };
        ext.register_byte_channel(spec.clone()).unwrap();
        ext.push_bytes(
            &runs,
            25,
            vec![1, 2, 3, 4],
            Some(10),
            0,
            None,
            0,
            true,
            None,
        )
        .unwrap();
        let mut cursor = 4;
        let mut generation = ext.byte_channel_generation(25);
        assert!(!rebind_byte_channel(&ext, 25, &mut cursor, &mut generation));

        // Channel disappears and restarts -> cursor resets to 0 and restart is flagged.
        assert!(ext.unregister_byte_channel(25));
        assert!(!rebind_byte_channel(&ext, 25, &mut cursor, &mut generation));
        ext.register_byte_channel(spec).unwrap();
        ext.push_bytes(&runs, 25, vec![9], Some(20), 0, None, 0, true, None)
            .unwrap();
        assert!(rebind_byte_channel(&ext, 25, &mut cursor, &mut generation));
        assert_eq!(cursor, 0);
        let (chunks, next) = ext.read_bytes_since(25, cursor, 4).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].bytes, vec![9]);
        assert_eq!(next, 1);
    }

    #[test]
    fn stop_terminates_promptly_when_child_ignores_stdin_or_floods_stdout() {
        use std::time::Instant;
        for code in [
            "import time; time.sleep(10)",
            r#"import sys
input()
while True:
    print('{"type":"warning","message":"live-flood-0123456789"}', flush=True)"#,
        ] {
            let db = Arc::new(Tsdb::default());
            let rtt = Rtt::new(Arc::clone(&db));
            let ext = Arc::new(ExternalSourceRegistry::new());
            let sig = db.create_series("sim.iq".into(), None, None);
            sig.push(10_000, 1.0);
            let manifest = OperatorManifest {
                schema_version: haltd_operator::OPERATOR_SCHEMA_VERSION,
                id: "test.hostile.live".into(),
                version: "1".into(),
                description: String::new(),
                runtime: haltd_operator::OperatorRuntime::CommandSubprocess {
                    command: vec!["python3".into(), "-c".into(), code.into()],
                },
                read_only: true,
                inputs: vec![OperatorInputDecl::ScalarTrack {
                    name: "sim.iq".into(),
                }],
                outputs: vec![],
                knowledge_version: "v1".into(),
            };
            let handle = LiveOperatorHandle::spawn(
                LiveAttachSpec {
                    operator_id: "test.hostile.live".into(),
                    plugin_id: "test.hostile.live".into(),
                    manifest,
                    manifest_dir: None,
                    config: serde_json::Value::Null,
                    session_context: haltd_operator::OperatorSessionContext::default(),
                    channel_override: None,
                    align: None,
                    batch_timeout: Duration::from_millis(250),
                    from_start: true,
                },
                db,
                rtt,
                ext,
                RunServiceProxy::derived_only(),
            )
            .unwrap();
            thread::sleep(Duration::from_millis(60));
            let started = Instant::now();
            handle.stop();
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "stop hung for {:?}",
                started.elapsed()
            );
        }
    }
}
