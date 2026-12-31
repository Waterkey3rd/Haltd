//! Only this thread appends live evidence. Native rings retain their batch
//! watermarks; RTT and external producers publish into independent FIFOs.
use super::recording::Recording;
use haltd_run::{
    Batch, RunEngine, RunResult, SamplePoint, SampleValue, SourceDesc, SourceId, TimeQuality,
};
use rtt::Rtt;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tsdb::Tsdb;

type Watermarks = Vec<(Arc<tsdb::Series>, u64)>;
#[derive(Default)]
struct SeriesCursor {
    id: Option<SourceId>,
    start: u64,
    pos: u64,
}
pub(super) struct LiveRunIngestor {
    pub(super) recording: Arc<Recording>,
    tsdb: Arc<Tsdb>,
    rtt: Option<Arc<Rtt>>,
    stop: Arc<Mutex<Option<Watermarks>>>,
    handle: Option<JoinHandle<RunResult<()>>>,
}

impl LiveRunIngestor {
    pub(super) fn spawn(
        engine: Arc<RunEngine>,
        tsdb: Arc<Tsdb>,
        rtt: Option<Arc<Rtt>>,
        poll_interval: Option<Duration>,
    ) -> std::io::Result<Self> {
        let recording = Arc::new(Recording::default());
        let stop = Arc::new(Mutex::new(None::<Watermarks>));
        let mut series: BTreeMap<_, _> = tsdb
            .native_watermarks()
            .into_iter()
            .map(|(s, start)| {
                (
                    s.id(),
                    SeriesCursor {
                        id: None,
                        start,
                        pos: start,
                    },
                )
            })
            .collect();
        let interval = poll_interval.unwrap_or(Duration::from_millis(40));
        let db = tsdb.clone();
        let closing = stop.clone();
        let feeds = recording.clone();
        let handle = thread::Builder::new()
            .name("preview-run-ingest".into())
            .spawn(move || {
                let mut cursors = Vec::new();
                loop {
                    // Serialize watermark selection with Stop, never disk I/O.
                    let (last, marks) = {
                        let guard = closing.lock().expect("stop watermarks");
                        match guard.as_ref() {
                            Some(m) => (true, m.clone()),
                            None => (false, db.native_watermarks()),
                        }
                    };
                    let moved = drain_native(&engine, &mut series, marks, last)?;
                    let queued = feeds.drain(&engine, &mut cursors, last && !moved)?;
                    if !moved && !queued {
                        if last {
                            return Ok(());
                        }
                        thread::park_timeout(interval);
                    }
                }
            })?;
        if let Some(r) = &rtt {
            let feeds = recording.clone();
            r.set_recorder(Some(Arc::new(move |id, name| feeds.rtt(id, name))));
        }
        Ok(Self {
            recording,
            tsdb,
            rtt,
            stop,
            handle: Some(handle),
        })
    }
    pub(super) fn stop_and_drain(&mut self) -> RunResult<()> {
        let Some(handle) = self.handle.take() else {
            return Ok(());
        };
        if let Some(r) = &self.rtt {
            r.set_recorder(None);
        }
        *self.stop.lock().expect("stop watermarks") = Some(self.tsdb.native_watermarks());
        handle.thread().unpark();
        handle
            .join()
            .map_err(|_| std::io::Error::other("live recorder panicked"))?
    }
}
impl Drop for LiveRunIngestor {
    fn drop(&mut self) {
        let _ = self.stop_and_drain();
    }
}

fn drain_native(
    engine: &RunEngine,
    cursors: &mut BTreeMap<u32, SeriesCursor>,
    marks: Watermarks,
    last: bool,
) -> RunResult<bool> {
    let mut moved = false;
    for (series, end) in marks {
        let entry = cursors.entry(series.id()).or_default();
        if entry.pos >= end {
            continue;
        }
        let id = match entry.id {
            Some(id) => id,
            None => {
                let id = super::runs::ensure_run_source(
                    engine,
                    &SourceDesc {
                        id: SourceId(series.id()),
                        name: series.meta().name.clone(),
                        unit: None,
                        schema_rev: 1,
                        time_quality: TimeQuality::HostCaptureOnly,
                    },
                )?;
                entry.id = Some(id);
                id
            }
        };
        let chunk = series.read_since(entry.pos, (end - entry.pos).min(4096) as usize);
        let first = entry.pos.saturating_add(chunk.dropped).min(end);
        if first == end && !last {
            continue;
        }
        // Interior jumps are already counted by append_batch.
        if first > entry.pos && (entry.pos == entry.start || first == end) {
            engine.record_gap(Some(id), Some(first - entry.pos), "native ring overwrite")?;
        }
        entry.pos = chunk.next.min(end);
        if first >= entry.pos {
            continue;
        }
        let samples = chunk
            .t
            .into_iter()
            .zip(chunk.v)
            .take((entry.pos - first) as usize)
            .enumerate()
            .map(|(i, (host_capture_ns, v))| SamplePoint {
                source_seq: first - entry.start + 1 + i as u64,
                host_capture_ns,
                raw_tick: None,
                value: SampleValue::finite(v),
            })
            .collect();
        engine.append_batch(Batch {
            source_id: id,
            schema_rev: 1,
            samples,
        })?;
        moved = true;
    }
    Ok(moved)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{ExternalSourceRegistry, RegisterSeriesSpec, SourceRole};
    use haltd_run::{OpenedRun, RunConfig};

    #[test]
    fn external_and_derived_series_never_leak_across_unregister_retained_arc_or_stop() {
        let dir = std::env::temp_dir().join(format!(
            "haltd-p0-01-live-ingest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let tsdb = Arc::new(Tsdb::default());
        let ext = ExternalSourceRegistry::new();

        // Pre-create one native hardware series, one external source projection, and one derived track.
        let native = tsdb.create_series("hw.iq".into(), None, None);
        let ext_info = ext
            .register_series(
                &tsdb,
                RegisterSeriesSpec {
                    name: "ext.sig".into(),
                    role: SourceRole::Source,
                    source_group: None,
                    group: None,
                    color: None,
                    unit: None,
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("p.src".into()),
                },
            )
            .unwrap();
        let der_info = ext
            .register_series(
                &tsdb,
                RegisterSeriesSpec {
                    name: "der.sig".into(),
                    role: SourceRole::Derived,
                    source_group: None,
                    group: None,
                    color: None,
                    unit: None,
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("p.op".into()),
                },
            )
            .unwrap();

        let retained_ext = tsdb.get(ext_info.series_id).unwrap();
        let retained_der = tsdb.get(der_info.series_id).unwrap();

        let engine = RunEngine::create(RunConfig::new(&dir), None).unwrap();
        let mut ingestor = LiveRunIngestor::spawn(
            Arc::clone(&engine),
            Arc::clone(&tsdb),
            None,
            Some(Duration::from_millis(10)),
        )
        .unwrap();

        // Unregister both external and derived projections mid-recording while holding their Arcs.
        assert!(ext.unregister_series(&tsdb, ext_info.series_id));
        assert!(ext.unregister_series(&tsdb, der_info.series_id));
        assert!(ext.series_role(ext_info.series_id).is_none());
        assert!(ext.series_role(der_info.series_id).is_none());

        // Write samples to native and to the detached external/derived Arcs during recording.
        native.push(1_000, 1.25);
        retained_ext.push(1_000, 9.99);
        retained_der.push(1_000, 8.88);
        thread::sleep(Duration::from_millis(35));

        // Register and immediately unregister a fresh derived series right before stop().
        let late_der = ext
            .register_series(
                &tsdb,
                RegisterSeriesSpec {
                    name: "der.late".into(),
                    role: SourceRole::Derived,
                    source_group: None,
                    group: None,
                    color: None,
                    unit: None,
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("p.op".into()),
                },
            )
            .unwrap();
        let late_arc = tsdb.get(late_der.series_id).unwrap();
        late_arc.push(2_000, 7.77);
        assert!(ext.unregister_series(&tsdb, late_der.series_id));
        native.push(2_000, 2.50);

        ingestor.stop_and_drain().unwrap();
        engine.seal().unwrap();

        let opened = OpenedRun::open(&dir).unwrap();
        let names: Vec<&str> = opened.sources().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["hw.iq"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
