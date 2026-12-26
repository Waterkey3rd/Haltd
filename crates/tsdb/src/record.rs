//! Explicit `.hlrec` v2 recordings backed by the unified [`SegmentFile`] + `.hlidx` writer.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::replay::ReplayStore;
use crate::rolling::{stream_pre_roll_into, RollingConfig, RollingRecorder, SegmentCounters};
use crate::segment::SegmentFile;
use crate::view::{write_view_csv, TimelineView};
use crate::{CsvOptions, Tsdb};

const FLUSH_INTERVAL: Duration = Duration::from_millis(200);
const DEFAULT_SYNC_INTERVAL: Duration = Duration::from_millis(1000);
pub(crate) const CHUNK_LIMIT: usize = 1 << 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionMeta {
    pub version: u32,
    pub workspace: Option<String>,
    pub device: Option<String>,
    pub elf: Option<String>,
    pub origin_unix_ns: i64,
    pub rate_hz: Option<u32>,
    pub segment_seq: u64,
    pub status: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Checkpoint {
    pub samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryInfo {
    pub recovered: bool,
    pub dropped_tail_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingStats {
    pub samples: u64,
    /// Samples lost because the ring overwrote them before they were written.
    pub dropped: u64,
}

enum RecorderBackend {
    Segmented(RollingRecorder),
    SingleFile {
        stop: Arc<AtomicBool>,
        counters: Arc<SegmentCounters>,
        thread: Option<JoinHandle<io::Result<()>>>,
    },
}

pub struct Recorder {
    path: PathBuf,
    started_ns: i64,
    backend: RecorderBackend,
}

struct SingleFileWorker {
    tsdb: Arc<Tsdb>,
    segment: SegmentFile,
    cursors: BTreeMap<u32, u64>,
    skip_until_t: BTreeMap<u32, i64>,
    last_event: u64,
    skip_event_until_t: Option<i64>,
    counters: Arc<SegmentCounters>,
}

impl SingleFileWorker {
    fn flush_once(&mut self) -> io::Result<()> {
        for series in self.tsdb.list() {
            let id = series.id();
            if !self.cursors.contains_key(&id) {
                self.segment.write_series(&series.meta())?;
                self.cursors.insert(id, series.total());
                continue;
            }
            loop {
                let cursor = self.cursors[&id];
                let chunk = series.read_since(cursor, CHUNK_LIMIT);
                self.counters
                    .dropped
                    .fetch_add(chunk.dropped, Ordering::Relaxed);
                if chunk.t.is_empty() {
                    break;
                }
                let min_t = self.skip_until_t.get(&id).copied();
                let (times, values): (Vec<i64>, Vec<f64>) = match min_t {
                    Some(cutoff) => chunk
                        .t
                        .into_iter()
                        .zip(chunk.v)
                        .filter(|(t, _)| *t > cutoff)
                        .unzip(),
                    None => (chunk.t, chunk.v),
                };
                self.cursors.insert(id, chunk.next);
                if times.is_empty() {
                    continue;
                }
                self.skip_until_t.remove(&id);
                self.segment.write_samples(id, &times, &values)?;
                self.counters
                    .samples
                    .fetch_add(times.len() as u64, Ordering::Relaxed);
            }
        }
        for event in self.tsdb.events_since(self.last_event) {
            self.last_event = event.seq;
            if self
                .skip_event_until_t
                .is_some_and(|cutoff| event.t <= cutoff)
            {
                continue;
            }
            self.segment.write_event(&event)?;
        }
        self.skip_event_until_t = None;
        self.segment.flush()?;
        if self.segment.dirty_since_sync
            && self.segment.last_sync.elapsed() >= DEFAULT_SYNC_INTERVAL
        {
            self.segment.sync_file()?;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.flush_once()?;
        self.segment.seal("sealed")?;
        Ok(())
    }
}

impl Recorder {
    /// Start an explicit recording at `path`.
    /// - Paths ending in `.hlrec` write a single `HLREC\x002\n` file + companion `.hlidx`.
    /// - Directory paths write 256 MB / `10⁸`-sample segments + `manifest.json` + `.hlidx`.
    pub fn start(tsdb: Arc<Tsdb>, path: &Path) -> io::Result<Self> {
        Self::start_with_options(tsdb, path, None, None)
    }

    pub fn start_with_options(
        tsdb: Arc<Tsdb>,
        path: &Path,
        session_meta: Option<SessionMeta>,
        pre_roll: Option<(PathBuf, i64)>,
    ) -> io::Result<Self> {
        let started_ns = tsdb.now_ns();
        let meta = session_meta.unwrap_or_else(|| SessionMeta {
            version: 2,
            status: "active".to_owned(),
            ..SessionMeta::default()
        });

        let single_file = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("hlrec"));

        if !single_file {
            let cfg = RollingConfig::explicit(path.to_path_buf(), meta);
            let rolling = RollingRecorder::start_with_pre_roll(tsdb, cfg, pre_roll)?;
            return Ok(Self {
                path: path.to_path_buf(),
                started_ns,
                backend: RecorderBackend::Segmented(rolling),
            });
        }

        let initial_series = tsdb.list();
        let initial_metas = initial_series.iter().map(|s| s.meta()).collect::<Vec<_>>();
        let mut cursors = BTreeMap::new();
        let mut id_by_name = BTreeMap::new();
        for s in &initial_series {
            let m = s.meta();
            id_by_name.insert(m.name, m.id);
            cursors.insert(s.id(), s.total());
        }
        let last_event = tsdb.events_since(0).last().map_or(0, |e| e.seq);

        let mut segment =
            SegmentFile::create_standalone(path.to_path_buf(), &meta, &initial_metas)?;
        let counters = Arc::new(SegmentCounters::new());
        let mut skip_until_t = BTreeMap::new();
        let mut skip_event_until_t = None;
        if let Some((pre_path, t0_ns)) = pre_roll {
            stream_pre_roll_into(
                &mut segment,
                &pre_path,
                t0_ns,
                &id_by_name,
                &mut skip_until_t,
                &mut skip_event_until_t,
                &counters,
            )?;
        }

        let mut worker = SingleFileWorker {
            tsdb,
            segment,
            cursors,
            skip_until_t,
            last_event,
            skip_event_until_t,
            counters: Arc::clone(&counters),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("recorder".to_owned())
            .spawn(move || {
                while !stop_flag.load(Ordering::SeqCst) {
                    worker.flush_once()?;
                    thread::sleep(FLUSH_INTERVAL);
                }
                worker.finish()
            })?;

        Ok(Self {
            path: path.to_path_buf(),
            started_ns,
            backend: RecorderBackend::SingleFile {
                stop,
                counters,
                thread: Some(thread),
            },
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn started_ns(&self) -> i64 {
        self.started_ns
    }

    pub fn stats(&self) -> RecordingStats {
        match &self.backend {
            RecorderBackend::Segmented(r) => r.stats(),
            RecorderBackend::SingleFile { counters, .. } => counters.stats(),
        }
    }

    /// Flush remaining samples, seal `.hlidx`, and close the recording.
    pub fn stop(mut self) -> io::Result<RecordingStats> {
        match &mut self.backend {
            RecorderBackend::Segmented(_) => {
                let RecorderBackend::Segmented(r) = std::mem::replace(
                    &mut self.backend,
                    RecorderBackend::SingleFile {
                        stop: Arc::new(AtomicBool::new(true)),
                        counters: Arc::new(SegmentCounters::new()),
                        thread: None,
                    },
                ) else {
                    unreachable!()
                };
                r.flush_and_seal_stats("sealed")
            }
            RecorderBackend::SingleFile {
                stop,
                counters,
                thread,
            } => {
                stop.store(true, Ordering::SeqCst);
                if let Some(handle) = thread.take() {
                    handle
                        .join()
                        .map_err(|_| io::Error::other("the recorder thread panicked"))??;
                }
                Ok(counters.stats())
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let RecorderBackend::SingleFile { stop, thread, .. } = &mut self.backend {
            stop.store(true, Ordering::SeqCst);
            if let Some(handle) = thread.take() {
                let _ = handle.join();
            }
        }
    }
}

/// Stream a recording (directory or standalone v2 `.hlrec`) directly to CSV using bounded RAM.
pub fn export_recording_csv_to(
    path: &Path,
    only_names: Option<&[String]>,
    options: CsvOptions,
    out: impl Write,
) -> io::Result<u64> {
    let store = ReplayStore::open(path)?;
    let ids: Vec<u32> = store
        .list_series()
        .into_iter()
        .filter(|s| {
            let name = s.meta().name;
            only_names.is_none_or(|wanted| wanted.iter().any(|w| w == &name))
        })
        .map(|s| s.id())
        .collect();
    let (t0, t1) = store
        .time_bounds()
        .map(|(lo, hi)| (lo, hi.saturating_add(1)))
        .unwrap_or((0, 0));
    write_view_csv(&store, &ids, t0, t1, options, out)
}

/// Export a v2 recording (directory or standalone `.hlrec`) to a CSV file with constant memory.
pub fn export_recording_csv(
    recording_path: &Path,
    csv_path: &Path,
    only_names: Option<&[String]>,
    options: CsvOptions,
) -> io::Result<u64> {
    let out = BufWriter::new(File::create(csv_path)?);
    export_recording_csv_to(recording_path, only_names, options, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::hlidx_path_for;
    use crate::EventKind;
    use serde_json::json;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("haltd-rec2-{}-{name}", std::process::id()))
    }

    #[test]
    fn single_file_and_segmented_recorders_produce_indexed_v2_recordings() {
        let file_path = scratch("single.hlrec");
        let dir_path = scratch("segmented");
        let _ = fs::remove_file(&file_path);
        let _ = fs::remove_file(hlidx_path_for(&file_path));
        let _ = fs::remove_dir_all(&dir_path);

        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), Some("g".to_owned()), None);
        a.push(1, 0.0);

        let rec = Recorder::start(tsdb.clone(), &file_path).unwrap();
        a.push(10, 1.5);
        a.push(20, 2.5);
        tsdb.push_event(EventKind::Halted, json!({"reason": "bp"}));
        let stats = rec.stop().unwrap();
        assert_eq!(stats.samples, 2);
        assert!(hlidx_path_for(&file_path).is_file());

        let store = ReplayStore::open(&file_path).unwrap();
        assert_eq!(store.total_samples(), 2);
        assert_eq!(store.events_in(0, i64::MAX).len(), 1);
        let s = store.get_series(a.id()).unwrap();
        let raw = s.read_range(0, i64::MAX, 16).unwrap();
        assert_eq!(raw.t, vec![10, 20]);
        assert_eq!(raw.v, vec![1.5, 2.5]);

        let rec_dir = Recorder::start(tsdb.clone(), &dir_path).unwrap();
        a.push(30, 3.5);
        a.push(40, 4.5);
        let stats2 = rec_dir.stop().unwrap();
        assert_eq!(stats2.samples, 2);
        let store2 = ReplayStore::open(&dir_path).unwrap();
        assert_eq!(store2.total_samples(), 2);

        let _ = fs::remove_file(&file_path);
        let _ = fs::remove_file(hlidx_path_for(&file_path));
        let _ = fs::remove_dir_all(&dir_path);
    }

    #[test]
    fn v1_and_non_hlrec_files_are_rejected() {
        let p = scratch("v1.hlrec");
        fs::write(&p, b"HLREC\x001\n").unwrap();
        assert!(ReplayStore::open(&p).is_err());
        fs::write(&p, b"JLREC\x001\n").unwrap();
        assert!(ReplayStore::open(&p).is_err());
        fs::write(&p, b"not a recording").unwrap();
        assert!(ReplayStore::open(&p).is_err());
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn tolerant_recovery_handles_truncated_v2_tail() {
        let p = scratch("trunc.hlrec");
        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(hlidx_path_for(&p));

        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);
        let rec = Recorder::start(tsdb.clone(), &p).unwrap();
        a.push(100, 1.0);
        a.push(200, 2.0);
        rec.stop().unwrap();

        let _ = fs::remove_file(hlidx_path_for(&p));
        let mut raw = fs::read(&p).unwrap();
        raw.extend_from_slice(&[2, 0xff, 0xff, 0x00, 0x00, 0xde, 0xad]);
        fs::write(&p, &raw).unwrap();

        let store = ReplayStore::open(&p).unwrap();
        assert!(store.recovery().recovered);
        assert_eq!(store.recovery().dropped_tail_bytes, 7);
        assert_eq!(store.total_samples(), 2);

        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(hlidx_path_for(&p));
    }

    #[test]
    fn pre_roll_streams_without_duplicating_live_samples() {
        let pre_path = scratch("pre.hlrec");
        let out_path = scratch("with_pre.hlrec");
        let _ = fs::remove_file(&pre_path);
        let _ = fs::remove_file(hlidx_path_for(&pre_path));
        let _ = fs::remove_file(&out_path);
        let _ = fs::remove_file(hlidx_path_for(&out_path));

        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);
        let rec1 = Recorder::start(tsdb.clone(), &pre_path).unwrap();
        a.push(100, 1.0);
        a.push(200, 2.0);
        rec1.stop().unwrap();

        let rec2 = Recorder::start_with_options(
            tsdb.clone(),
            &out_path,
            None,
            Some((pre_path.clone(), 0)),
        )
        .unwrap();
        a.push(300, 3.0);
        rec2.stop().unwrap();

        let store = ReplayStore::open(&out_path).unwrap();
        let s = store.get_series(a.id()).unwrap();
        let raw = s.read_range(0, i64::MAX, 16).unwrap();
        assert_eq!(raw.t, vec![100, 200, 300]);

        let _ = fs::remove_file(&pre_path);
        let _ = fs::remove_file(hlidx_path_for(&pre_path));
        let _ = fs::remove_file(&out_path);
        let _ = fs::remove_file(hlidx_path_for(&out_path));
    }
}
