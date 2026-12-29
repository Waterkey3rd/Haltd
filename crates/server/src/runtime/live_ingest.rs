//! Non-blocking background ingestor bridging live `Tsdb` series rings and `Rtt`
//! raw byte buffers into an active [`haltd_run::RunEngine`].
//!
//! Hardware probe threads never wait on disk I/O or `RunEngine` locks: this
//! worker reads only in-memory `Tsdb` rings (`read_since`) and `Rtt` terminal
//! byte cursors (`terminal_read`), preserves exact ring drop counts as
//! monotonic `source_seq` gaps, and performs one final drain before stopping.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use haltd_run::{
    Batch, RawRttChunk, RttChannelDesc, RunEngine, RunError, SamplePoint, SampleValue, SourceDesc,
    SourceId, TimeQuality,
};
use rtt::Rtt;
use tsdb::Tsdb;

use super::external_sources::ExternalSourceRegistry;

const DRAIN_LIMIT_PER_SERIES: usize = 4096;
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(40);

struct SeriesCursor {
    source_id: SourceId,
    tsdb_cursor: u64,
    next_seq: u64,
}

struct RttCursor {
    channel: u32,
    byte_cursor: u64,
}

struct IngestCursors {
    series: BTreeMap<u32, SeriesCursor>,
    rtt: BTreeMap<u32, RttCursor>,
    next_source_id: u32,
}

/// Handle owning the background live-ingest thread for one active explicit Run.
pub(super) struct LiveRunIngestor {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LiveRunIngestor {
    pub(super) fn spawn(
        engine: Arc<RunEngine>,
        tsdb: Arc<Tsdb>,
        rtt: Option<Arc<Rtt>>,
        external: Option<Arc<ExternalSourceRegistry>>,
        poll_interval: Option<Duration>,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let interval = poll_interval.unwrap_or(DEFAULT_POLL_INTERVAL);

        // Anchor already-streaming series/RTT channels synchronously BEFORE
        // spawning the ingest thread so starting a Run never ingests stale
        // pre-Run ring history AND never misses samples written immediately
        // after `attach_live_ingest` returns.
        let mut cursors = IngestCursors {
            series: BTreeMap::new(),
            rtt: BTreeMap::new(),
            next_source_id: existing_max_source_id(&engine),
        };
        for series in tsdb.list() {
            let meta = series.meta();
            // Skip external/derived series: `Source` fans out directly with lossless
            // metadata, and `Derived` tracks must never pollute raw HLREC v3 segments.
            if external
                .as_deref()
                .is_some_and(|reg| reg.owns_series(meta.id))
            {
                continue;
            }
            let source_id =
                ensure_source(&engine, meta.id, &meta.name, &mut cursors.next_source_id);
            cursors.series.insert(
                meta.id,
                SeriesCursor {
                    source_id,
                    tsdb_cursor: series.total(),
                    next_seq: 1,
                },
            );
        }
        if let Some(rtt_engine) = rtt.as_deref() {
            for ch in rtt_engine.channels() {
                if ch.direction == "up" {
                    let _ = engine.register_rtt_channel(RttChannelDesc {
                        channel: ch.index,
                        name: ch.name.clone(),
                        time_quality: TimeQuality::HostCaptureOnly,
                    });
                    cursors.rtt.insert(
                        ch.index,
                        RttCursor {
                            channel: ch.index,
                            byte_cursor: rtt_engine.raw_tail(ch.index),
                        },
                    );
                }
            }
        }

        let handle = thread::Builder::new()
            .name("preview-run-ingest".to_owned())
            .spawn(move || {
                run_ingest_loop(engine, tsdb, rtt, external, stop_flag, interval, cursors)
            })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    /// Signal the ingestor to perform one final drain and wait for clean exit.
    pub(super) fn stop_and_drain(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LiveRunIngestor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_ingest_loop(
    engine: Arc<RunEngine>,
    tsdb: Arc<Tsdb>,
    rtt: Option<Arc<Rtt>>,
    external: Option<Arc<ExternalSourceRegistry>>,
    stop: Arc<AtomicBool>,
    interval: Duration,
    mut cursors: IngestCursors,
) {
    loop {
        let drained = drain_once(
            &engine,
            &tsdb,
            rtt.as_deref(),
            external.as_deref(),
            &mut cursors.series,
            &mut cursors.rtt,
            &mut cursors.next_source_id,
            None,
        );
        if stop.load(Ordering::SeqCst) {
            // Snapshot fixed stop watermarks so final drain always terminates in
            // bounded passes even while live Timeline sampling continues at 1+ kHz.
            let series_caps: BTreeMap<u32, u64> = tsdb
                .list()
                .into_iter()
                .filter(|s| {
                    !external
                        .as_deref()
                        .is_some_and(|reg| reg.owns_series(s.id()))
                })
                .map(|s| (s.id(), s.total()))
                .collect();
            let rtt_caps: BTreeMap<u32, u64> = rtt
                .as_deref()
                .map(|r| {
                    r.channels()
                        .into_iter()
                        .filter(|c| c.direction == "up")
                        .map(|c| (c.index, r.raw_tail(c.index)))
                        .collect()
                })
                .unwrap_or_default();
            let caps = StopWatermarks {
                series: series_caps,
                rtt: rtt_caps,
            };
            while drain_once(
                &engine,
                &tsdb,
                rtt.as_deref(),
                external.as_deref(),
                &mut cursors.series,
                &mut cursors.rtt,
                &mut cursors.next_source_id,
                Some(&caps),
            ) {}
            break;
        }
        if !drained {
            thread::sleep(interval);
        }
    }
}

struct StopWatermarks {
    series: BTreeMap<u32, u64>,
    rtt: BTreeMap<u32, u64>,
}

fn existing_max_source_id(engine: &RunEngine) -> u32 {
    engine
        .summary()
        .sources
        .iter()
        .map(|s| s.id.0)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

#[allow(clippy::too_many_arguments)]
fn drain_once(
    engine: &RunEngine,
    tsdb: &Tsdb,
    rtt: Option<&Rtt>,
    external: Option<&ExternalSourceRegistry>,
    series_cursors: &mut BTreeMap<u32, SeriesCursor>,
    rtt_cursors: &mut BTreeMap<u32, RttCursor>,
    next_source_id: &mut u32,
    stop_caps: Option<&StopWatermarks>,
) -> bool {
    let mut moved = false;

    for series in tsdb.list() {
        let meta = series.meta();
        if external.is_some_and(|reg| reg.owns_series(meta.id)) {
            continue;
        }
        let cap = stop_caps.and_then(|c| c.series.get(&meta.id).copied());
        if stop_caps.is_some() && cap.is_none() {
            continue;
        }
        let entry = series_cursors.entry(meta.id).or_insert_with(|| {
            let source_id = ensure_source(engine, meta.id, &meta.name, next_source_id);
            SeriesCursor {
                source_id,
                tsdb_cursor: 0,
                next_seq: 1,
            }
        });
        let limit = match cap {
            Some(end) if entry.tsdb_cursor >= end => continue,
            Some(end) => ((end - entry.tsdb_cursor) as usize).min(DRAIN_LIMIT_PER_SERIES),
            None => DRAIN_LIMIT_PER_SERIES,
        };
        let chunk = series.read_since(entry.tsdb_cursor, limit);
        if chunk.t.is_empty() && chunk.dropped == 0 {
            continue;
        }
        entry.tsdb_cursor = chunk.next;
        // Advance `source_seq` across any ring overwrites so `RunEngine` accounts exact gaps.
        entry.next_seq = entry.next_seq.saturating_add(chunk.dropped);
        if chunk.t.is_empty() {
            continue;
        }
        moved = true;
        let mut samples = Vec::with_capacity(chunk.t.len());
        for (t_ns, v) in chunk.t.into_iter().zip(chunk.v) {
            let seq = entry.next_seq;
            entry.next_seq = entry.next_seq.saturating_add(1);
            samples.push(SamplePoint {
                source_seq: seq,
                host_capture_ns: t_ns,
                raw_tick: None,
                value: SampleValue::finite(v),
            });
        }
        if let Err(err) = engine.append_batch(Batch {
            source_id: entry.source_id,
            schema_rev: 1,
            samples,
        }) {
            if matches!(err, RunError::AlreadySealed | RunError::StorageFull { .. }) {
                return false;
            }
            tracing::warn!("live run ingest batch error: {err}");
        }
    }

    if let Some(rtt_engine) = rtt {
        for ch in rtt_engine.channels() {
            if ch.direction != "up" {
                continue;
            }
            let cap = stop_caps.and_then(|c| c.rtt.get(&ch.index).copied());
            if stop_caps.is_some() && cap.is_none() {
                continue;
            }
            let cursor = rtt_cursors.entry(ch.index).or_insert_with(|| {
                let _ = engine.register_rtt_channel(RttChannelDesc {
                    channel: ch.index,
                    name: ch.name.clone(),
                    time_quality: TimeQuality::HostCaptureOnly,
                });
                RttCursor {
                    channel: ch.index,
                    byte_cursor: 0,
                }
            });
            if cap.is_some_and(|end| cursor.byte_cursor >= end) {
                continue;
            }
            let Ok((chunks, _)) = rtt_engine.raw_read_since(cursor.channel, cursor.byte_cursor, 64)
            else {
                continue;
            };
            for mut chunk in chunks {
                let mut next_cursor = chunk.byte_offset.saturating_add(chunk.bytes.len() as u64);
                if let Some(end) = cap {
                    if chunk.byte_offset >= end {
                        cursor.byte_cursor = end;
                        break;
                    }
                    if next_cursor > end {
                        let keep = (end - chunk.byte_offset) as usize;
                        chunk.bytes.truncate(keep);
                        next_cursor = end;
                    }
                }
                if chunk.bytes.is_empty() {
                    continue;
                }
                moved = true;
                cursor.byte_cursor = next_cursor;
                let _ = engine.append_rtt_chunk(RawRttChunk {
                    channel: cursor.channel,
                    byte_offset: chunk.byte_offset,
                    host_capture_ns: chunk.host_capture_ns,
                    raw_tick: None,
                    clock_epoch: 0,
                    time_quality: TimeQuality::HostCaptureOnly,
                    read_boundary: true,
                    bytes: chunk.bytes,
                });
            }
        }
    }

    moved
}

fn ensure_source(
    engine: &RunEngine,
    tsdb_id: u32,
    name: &str,
    next_source_id: &mut u32,
) -> SourceId {
    if let Some(existing) = engine.summary().sources.iter().find(|s| s.name == name) {
        return existing.id;
    }
    let id = if engine.summary().sources.iter().any(|s| s.id.0 == tsdb_id) {
        let allocated = *next_source_id;
        *next_source_id = next_source_id.saturating_add(1);
        SourceId(allocated)
    } else {
        if tsdb_id >= *next_source_id {
            *next_source_id = tsdb_id.saturating_add(1);
        }
        SourceId(tsdb_id)
    };
    let _ = engine.register_source(SourceDesc {
        id,
        name: name.to_owned(),
        unit: None,
        schema_rev: 1,
        time_quality: TimeQuality::HostCaptureOnly,
    });
    id
}
