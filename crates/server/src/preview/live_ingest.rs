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

const DRAIN_LIMIT_PER_SERIES: usize = 4096;
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(20);

struct SeriesCursor {
    source_id: SourceId,
    tsdb_cursor: u64,
    next_seq: u64,
}

struct RttCursor {
    channel: u32,
    byte_cursor: u64,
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
        poll_interval: Option<Duration>,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let interval = poll_interval.unwrap_or(DEFAULT_POLL_INTERVAL);
        let handle = thread::Builder::new()
            .name("preview-run-ingest".to_owned())
            .spawn(move || run_ingest_loop(engine, tsdb, rtt, stop_flag, interval))?;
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
    stop: Arc<AtomicBool>,
    interval: Duration,
) {
    let mut series_cursors: BTreeMap<u32, SeriesCursor> = BTreeMap::new();
    let mut rtt_cursors: BTreeMap<u32, RttCursor> = BTreeMap::new();
    let mut next_source_id: u32 = existing_max_source_id(&engine);

    loop {
        let drained = drain_once(
            &engine,
            &tsdb,
            rtt.as_deref(),
            &mut series_cursors,
            &mut rtt_cursors,
            &mut next_source_id,
        );
        if stop.load(Ordering::SeqCst) {
            // Drain any remaining unread ring items before exiting cleanly.
            while drain_once(
                &engine,
                &tsdb,
                rtt.as_deref(),
                &mut series_cursors,
                &mut rtt_cursors,
                &mut next_source_id,
            ) {}
            break;
        }
        if !drained {
            thread::sleep(interval);
        }
    }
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

fn drain_once(
    engine: &RunEngine,
    tsdb: &Tsdb,
    rtt: Option<&Rtt>,
    series_cursors: &mut BTreeMap<u32, SeriesCursor>,
    rtt_cursors: &mut BTreeMap<u32, RttCursor>,
    next_source_id: &mut u32,
) -> bool {
    let mut moved = false;

    for series in tsdb.list() {
        let meta = series.meta();
        let entry = series_cursors.entry(meta.id).or_insert_with(|| {
            let source_id = ensure_source(engine, meta.id, &meta.name, next_source_id);
            SeriesCursor {
                source_id,
                tsdb_cursor: 0,
                next_seq: 1,
            }
        });
        let chunk = series.read_since(entry.tsdb_cursor, DRAIN_LIMIT_PER_SERIES);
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
            let Ok(Some((data, next_cursor))) =
                rtt_engine.terminal_read(cursor.channel, cursor.byte_cursor)
            else {
                continue;
            };
            if data.is_empty() {
                continue;
            }
            moved = true;
            let byte_offset = next_cursor.saturating_sub(data.len() as u64);
            cursor.byte_cursor = next_cursor;
            let _ = engine.append_rtt_chunk(RawRttChunk {
                channel: cursor.channel,
                byte_offset,
                host_capture_ns: tsdb.now_ns(),
                raw_tick: None,
                clock_epoch: 0,
                time_quality: TimeQuality::HostCaptureOnly,
                read_boundary: true,
                bytes: data,
            });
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
