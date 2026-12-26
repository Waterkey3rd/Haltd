//! Segmented `HLREC\x002\n` + `.hlidx` recorder and FIFO pruner shared by
//! rolling buffers (retention/size capped) and explicit multi-segment recordings.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::index::hlidx_path_for;
use crate::record::{RecordingStats, SessionMeta, CHUNK_LIMIT};
use crate::replay::ReplayStore;
use crate::segment::{unix_now_ns, SegmentFile};
use crate::view::TimelineView;
use crate::{SeriesMeta, Tsdb};

const MANIFEST_FILE: &str = "manifest.json";
pub const MANIFEST_VERSION: u32 = 2;
/// Default max compressed segment size for explicit recordings (256 MB).
pub const DEFAULT_EXPLICIT_SEGMENT_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Hard per-segment sample cap (`10⁸`) ensuring `.hlidx` `u32` counts never overflow.
pub const DEFAULT_SEGMENT_MAX_SAMPLES: u64 = 100_000_000;

#[derive(Clone, Debug)]
pub struct RollingConfig {
    pub dir: PathBuf,
    /// `0` disables time-based retention pruning (explicit segmented recording mode).
    pub retention_secs: u64,
    /// `0` disables size-based retention pruning.
    pub max_size_bytes: u64,
    /// `0` disables wall-clock segment rotation (rotate only on byte/sample caps).
    pub segment_secs: u64,
    pub segment_max_bytes: u64,
    pub segment_max_samples: u64,
    pub flush_interval_ms: u64,
    pub sync_interval_ms: u64,
    pub session_meta: SessionMeta,
}

impl RollingConfig {
    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            retention_secs: 300,
            max_size_bytes: 512 * 1024 * 1024,
            segment_secs: 10,
            segment_max_bytes: 4 * 1024 * 1024,
            segment_max_samples: DEFAULT_SEGMENT_MAX_SAMPLES,
            flush_interval_ms: 200,
            sync_interval_ms: 1000,
            session_meta: SessionMeta {
                version: 2,
                status: "active".to_owned(),
                ..SessionMeta::default()
            },
        }
    }

    /// Unbounded 256 MB / `10⁸`-sample segmented configuration for explicit recordings.
    pub fn explicit(dir: PathBuf, session_meta: SessionMeta) -> Self {
        Self {
            dir,
            retention_secs: 0,
            max_size_bytes: 0,
            segment_secs: 0,
            segment_max_bytes: DEFAULT_EXPLICIT_SEGMENT_MAX_BYTES,
            segment_max_samples: DEFAULT_SEGMENT_MAX_SAMPLES,
            flush_interval_ms: 200,
            sync_interval_ms: 1000,
            session_meta,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollingSegment {
    pub seq: u64,
    pub file: String,
    pub started_unix_ns: i64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub samples: u64,
    pub bytes: u64,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RollingManifest {
    pub version: u32,
    pub session_id: String,
    pub status: String,
    pub active_seq: u64,
    pub retention_secs: u64,
    pub max_size_bytes: u64,
    pub device: Option<String>,
    pub elf: Option<String>,
    pub workspace: Option<String>,
    pub segments: Vec<RollingSegment>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollingStatus {
    pub active: bool,
    pub dir: String,
    pub segments: usize,
    pub span_secs: f64,
    pub total_bytes: u64,
    pub retention_secs: u64,
    pub samples: u64,
    pub status: String,
}

pub fn read_manifest(dir: &Path) -> Option<RollingManifest> {
    let text = fs::read_to_string(dir.join(MANIFEST_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write_manifest_atomic(dir: &Path, manifest: &RollingManifest) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(MANIFEST_FILE);
    let tmp = dir.join("manifest.json.tmp");
    let bytes = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_data()?;
    fs::rename(tmp, target)
}

fn status_from_manifest(dir: &Path, manifest: &RollingManifest, active: bool) -> RollingStatus {
    let t_min = manifest.segments.iter().filter_map(|s| s.t_min_ns).min();
    let t_max = manifest.segments.iter().filter_map(|s| s.t_max_ns).max();
    let span_secs = match (t_min, t_max) {
        (Some(lo), Some(hi)) if hi >= lo => (hi - lo) as f64 / 1e9,
        _ => 0.0,
    };
    RollingStatus {
        active,
        dir: dir.to_string_lossy().into_owned(),
        segments: manifest.segments.len(),
        span_secs,
        total_bytes: manifest.segments.iter().map(|s| s.bytes).sum(),
        retention_secs: manifest.retention_secs,
        samples: manifest.segments.iter().map(|s| s.samples).sum(),
        status: manifest.status.clone(),
    }
}

pub(crate) struct SegmentCounters {
    pub samples: AtomicU64,
    pub dropped: AtomicU64,
}

impl SegmentCounters {
    pub fn new() -> Self {
        Self {
            samples: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn stats(&self) -> RecordingStats {
        RecordingStats {
            samples: self.samples.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
        }
    }
}

struct RollingWorker {
    tsdb: Arc<Tsdb>,
    config: RollingConfig,
    manifest: RollingManifest,
    cursors: BTreeMap<u32, u64>,
    skip_until_t: BTreeMap<u32, i64>,
    last_event: u64,
    skip_event_until_t: Option<i64>,
    active: SegmentFile,
    counters: Arc<SegmentCounters>,
    status_out: Arc<Mutex<RollingStatus>>,
}

impl RollingWorker {
    fn sync_manifest_with_active(&mut self) -> io::Result<()> {
        self.update_active_slot();
        self.manifest.active_seq = self.active.seq;
        write_manifest_atomic(&self.config.dir, &self.manifest)?;
        self.active.manifest_dirty = false;
        self.publish_status(true);
        Ok(())
    }

    fn publish_status(&self, active: bool) {
        if let Ok(mut guard) = self.status_out.lock() {
            *guard = status_from_manifest(&self.config.dir, &self.manifest, active);
        }
    }

    fn update_active_slot(&mut self) {
        let active_meta = self.active.snapshot_meta();
        if let Some(slot) = self
            .manifest
            .segments
            .iter_mut()
            .find(|s| s.seq == active_meta.seq)
        {
            *slot = active_meta;
        } else {
            self.manifest.segments.push(active_meta);
        }
    }

    fn flush_once(&mut self) -> io::Result<()> {
        let sync_interval = Duration::from_millis(self.config.sync_interval_ms.max(50));
        let mut wrote_new_samples = false;
        for series in self.tsdb.list() {
            let id = series.id();
            if !self.cursors.contains_key(&id) {
                self.active.write_series(&series.meta())?;
                self.cursors.insert(id, 0);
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
                self.active.write_samples(id, &times, &values)?;
                self.counters
                    .samples
                    .fetch_add(times.len() as u64, Ordering::Relaxed);
                wrote_new_samples = true;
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
            self.active.write_event(&event)?;
        }
        self.skip_event_until_t = None;
        self.active.flush()?;
        if self.active.dirty_since_sync && self.active.last_sync.elapsed() >= sync_interval {
            self.active.sync_file()?;
            self.sync_manifest_with_active()?;
        } else if wrote_new_samples {
            self.update_active_slot();
            self.publish_status(true);
        }
        Ok(())
    }

    fn maybe_rotate_and_prune(&mut self) -> io::Result<()> {
        if self.active.samples == 0 {
            return Ok(());
        }
        let time_hit = self.config.segment_secs > 0
            && self.active.started.elapsed() >= Duration::from_secs(self.config.segment_secs);
        let bytes_hit = self.config.segment_max_bytes > 0
            && self.active.current_bytes() >= self.config.segment_max_bytes.max(1024);
        let samples_hit = self.config.segment_max_samples > 0
            && self.active.samples >= self.config.segment_max_samples;
        if !time_hit && !bytes_hit && !samples_hit {
            return Ok(());
        }

        let next_seq = self.active.seq + 1;
        let known_series: Vec<SeriesMeta> = self
            .tsdb
            .list()
            .into_iter()
            .filter(|s| self.cursors.contains_key(&s.id()))
            .map(|s| s.meta())
            .collect();

        let next = SegmentFile::open_in_dir(
            &self.config.dir,
            next_seq,
            &self.config.session_meta,
            &known_series,
        )?;
        let old = std::mem::replace(&mut self.active, next);
        let (sealed, _) = old.seal("sealed")?;
        if let Some(slot) = self
            .manifest
            .segments
            .iter_mut()
            .find(|s| s.seq == sealed.seq)
        {
            *slot = sealed;
        } else {
            self.manifest.segments.push(sealed);
        }
        prune_manifest_segments(&self.config.dir, &mut self.manifest, Some(next_seq));
        self.sync_manifest_with_active()?;
        Ok(())
    }

    fn finish(mut self, final_status: &str) -> io::Result<RollingManifest> {
        self.flush_once()?;
        let (sealed, _) = self.active.seal(final_status)?;
        if let Some(slot) = self
            .manifest
            .segments
            .iter_mut()
            .find(|s| s.seq == sealed.seq)
        {
            *slot = sealed;
        } else {
            self.manifest.segments.push(sealed);
        }
        self.manifest.status = final_status.to_owned();
        prune_manifest_segments(&self.config.dir, &mut self.manifest, None);
        write_manifest_atomic(&self.config.dir, &self.manifest)?;
        if let Ok(mut guard) = self.status_out.lock() {
            *guard = status_from_manifest(&self.config.dir, &self.manifest, false);
        }
        Ok(self.manifest)
    }
}

fn remove_segment_files(dir: &Path, file_name: &str) {
    let hlrec = dir.join(file_name);
    let hlidx = hlidx_path_for(&hlrec);
    let journal = hlidx.with_extension("hlidx.journal");
    let _ = fs::remove_file(&hlrec);
    let _ = fs::remove_file(&hlidx);
    let _ = fs::remove_file(&journal);
}

fn prune_manifest_segments(dir: &Path, manifest: &mut RollingManifest, active_seq: Option<u64>) {
    let retention_ns = i128::from(manifest.retention_secs) * 1_000_000_000;
    let max_bytes = manifest.max_size_bytes;
    if retention_ns == 0 && max_bytes == 0 {
        return;
    }
    let latest_sample_t = manifest.segments.iter().filter_map(|s| s.t_max_ns).max();
    let now_unix_ns = unix_now_ns();

    while manifest.segments.len() > 1 {
        if active_seq == Some(manifest.segments[0].seq) {
            break;
        }
        let total_bytes: u64 = manifest.segments.iter().map(|s| s.bytes).sum();
        let over_size = max_bytes > 0 && total_bytes > max_bytes;
        let over_time = if retention_ns > 0 {
            let first = &manifest.segments[0];
            match (latest_sample_t, first.t_max_ns) {
                (Some(latest), Some(oldest_end)) => {
                    i128::from(latest).saturating_sub(i128::from(oldest_end)) > retention_ns
                }
                _ => {
                    i128::from(now_unix_ns).saturating_sub(i128::from(first.started_unix_ns))
                        > retention_ns
                }
            }
        } else {
            false
        };
        if !over_size && !over_time {
            break;
        }
        let removed = manifest.segments.remove(0);
        remove_segment_files(dir, &removed.file);
    }
}

/// Stream pre-roll samples `[t0_ns, +inf)` from an existing recording path into `active` in bounded chunks.
pub(crate) fn stream_pre_roll_into(
    active: &mut SegmentFile,
    pre_roll_path: &Path,
    t0_ns: i64,
    series_id_by_name: &BTreeMap<String, u32>,
    skip_until_t: &mut BTreeMap<u32, i64>,
    skip_event_until_t: &mut Option<i64>,
    counters: &SegmentCounters,
) -> io::Result<()> {
    let store = match ReplayStore::open(pre_roll_path) {
        Ok(s) => s,
        Err(_) => return Ok(()),
    };
    for src in store.list_series() {
        let meta = src.meta();
        let target_id = series_id_by_name
            .get(&meta.name)
            .copied()
            .unwrap_or(meta.id);
        if !series_id_by_name.contains_key(&meta.name) {
            let mut m = meta;
            m.id = target_id;
            active.write_series(&m)?;
        }
        let mut cursor = 0u64;
        loop {
            let (chunk, next) = src.read_range_chunk(t0_ns, i64::MAX, cursor, CHUNK_LIMIT)?;
            if chunk.is_empty() {
                break;
            }
            cursor = next;
            let times: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
            let values: Vec<f64> = chunk.iter().map(|(_, v)| *v).collect();
            if let Some(&last_t) = times.last() {
                let entry = skip_until_t.entry(target_id).or_insert(last_t);
                *entry = (*entry).max(last_t);
            }
            active.write_samples(target_id, &times, &values)?;
            counters
                .samples
                .fetch_add(times.len() as u64, Ordering::Relaxed);
        }
    }
    for ev in store.events_in(t0_ns, i64::MAX) {
        *skip_event_until_t = Some(skip_event_until_t.map_or(ev.t, |p| p.max(ev.t)));
        active.write_event(&ev)?;
    }
    Ok(())
}

pub struct RollingRecorder {
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    final_status: Arc<Mutex<String>>,
    status: Arc<Mutex<RollingStatus>>,
    counters: Arc<SegmentCounters>,
    thread: Option<JoinHandle<io::Result<RollingManifest>>>,
}

impl RollingRecorder {
    pub fn start(tsdb: Arc<Tsdb>, config: RollingConfig) -> io::Result<Self> {
        Self::start_with_pre_roll(tsdb, config, None)
    }

    pub(crate) fn start_with_pre_roll(
        tsdb: Arc<Tsdb>,
        config: RollingConfig,
        pre_roll: Option<(PathBuf, i64)>,
    ) -> io::Result<Self> {
        fs::create_dir_all(&config.dir)?;

        let mut manifest = read_manifest(&config.dir).unwrap_or_else(|| RollingManifest {
            version: MANIFEST_VERSION,
            session_id: format!("{}", unix_now_ns()),
            status: "active".to_owned(),
            active_seq: 0,
            retention_secs: config.retention_secs,
            max_size_bytes: config.max_size_bytes,
            device: config.session_meta.device.clone(),
            elf: config.session_meta.elf.clone(),
            workspace: config.session_meta.workspace.clone(),
            segments: Vec::new(),
        });
        manifest.version = MANIFEST_VERSION;
        manifest.retention_secs = config.retention_secs;
        manifest.max_size_bytes = config.max_size_bytes;
        manifest.status = "active".to_owned();
        if config.session_meta.device.is_some() {
            manifest.device = config.session_meta.device.clone();
        }
        if config.session_meta.elf.is_some() {
            manifest.elf = config.session_meta.elf.clone();
        }
        if config.session_meta.workspace.is_some() {
            manifest.workspace = config.session_meta.workspace.clone();
        }
        manifest
            .segments
            .retain(|seg| config.dir.join(&seg.file).is_file());
        for seg in &mut manifest.segments {
            if seg.status == "active" {
                seg.status = "interrupted".to_owned();
            }
        }

        let seq = manifest.segments.iter().map(|s| s.seq).max().unwrap_or(0) + 1;
        manifest.active_seq = seq;

        let initial_series = tsdb.list();
        let initial_metas: Vec<SeriesMeta> = initial_series.iter().map(|s| s.meta()).collect();
        let mut cursors = BTreeMap::new();
        let mut id_by_name = BTreeMap::new();
        for s in &initial_series {
            let meta = s.meta();
            id_by_name.insert(meta.name, meta.id);
            cursors.insert(s.id(), s.total());
        }
        let last_event = tsdb.events_since(0).last().map_or(0, |e| e.seq);

        let mut active =
            SegmentFile::open_in_dir(&config.dir, seq, &config.session_meta, &initial_metas)?;
        let counters = Arc::new(SegmentCounters::new());
        let mut skip_until_t = BTreeMap::new();
        let mut skip_event_until_t = None;
        if let Some((pre_path, t0_ns)) = pre_roll {
            stream_pre_roll_into(
                &mut active,
                &pre_path,
                t0_ns,
                &id_by_name,
                &mut skip_until_t,
                &mut skip_event_until_t,
                &counters,
            )?;
        }

        manifest.segments.push(active.snapshot_meta());
        prune_manifest_segments(&config.dir, &mut manifest, Some(seq));
        write_manifest_atomic(&config.dir, &manifest)?;

        let status = Arc::new(Mutex::new(status_from_manifest(
            &config.dir,
            &manifest,
            true,
        )));
        let final_status = Arc::new(Mutex::new("sealed".to_owned()));
        let stop = Arc::new(AtomicBool::new(false));
        let flush_interval = Duration::from_millis(config.flush_interval_ms.max(20));

        let mut worker = RollingWorker {
            tsdb,
            config: config.clone(),
            manifest,
            cursors,
            skip_until_t,
            last_event,
            skip_event_until_t,
            active,
            counters: Arc::clone(&counters),
            status_out: Arc::clone(&status),
        };

        let stop_flag = Arc::clone(&stop);
        let final_status_flag = Arc::clone(&final_status);
        let thread = thread::Builder::new()
            .name("rolling-recorder".to_owned())
            .spawn(move || {
                while !stop_flag.load(Ordering::SeqCst) {
                    worker.flush_once()?;
                    worker.maybe_rotate_and_prune()?;
                    thread::sleep(flush_interval);
                }
                let final_st = final_status_flag
                    .lock()
                    .map_or_else(|_| "sealed".to_owned(), |g| g.clone());
                worker.finish(&final_st)
            })?;

        Ok(Self {
            dir: config.dir,
            stop,
            final_status,
            status,
            counters,
            thread: Some(thread),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn status(&self) -> RollingStatus {
        self.status
            .lock()
            .map_or_else(|_| RollingStatus::default(), |g| g.clone())
    }

    pub fn stats(&self) -> RecordingStats {
        self.counters.stats()
    }

    pub(crate) fn flush_and_seal_stats(self, status: &str) -> io::Result<RecordingStats> {
        let counters = Arc::clone(&self.counters);
        self.flush_and_seal(status)?;
        Ok(counters.stats())
    }

    pub fn flush_and_seal(mut self, status: &str) -> io::Result<RollingManifest> {
        if let Ok(mut g) = self.final_status.lock() {
            *g = status.to_owned();
        }
        self.stop.store(true, Ordering::SeqCst);
        match self.thread.take() {
            Some(handle) => handle
                .join()
                .map_err(|_| io::Error::other("the rolling-recorder thread panicked"))?,
            None => Ok(read_manifest(&self.dir).unwrap_or_default()),
        }
    }
}

impl Drop for RollingRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventKind;
    use serde_json::json;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("haltd-rolling-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn rolling_recorder_rotates_cleanly_without_gaps_or_duplicates() {
        let dir = scratch_dir("rotate");
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);

        let mut cfg = RollingConfig::with_dir(dir.clone());
        cfg.segment_secs = 60;
        cfg.segment_max_bytes = 1200;
        cfg.flush_interval_ms = 20;
        cfg.sync_interval_ms = 50;
        cfg.retention_secs = 3600;
        cfg.max_size_bytes = 64 * 1024 * 1024;

        let rolling = RollingRecorder::start(tsdb.clone(), cfg).unwrap();

        for i in 1..=2000 {
            a.push(i * 1_000_000, i as f64 + (i as f64 * 0.13).sin());
            if i % 200 == 0 {
                thread::sleep(Duration::from_millis(35));
            }
        }
        tsdb.push_event(EventKind::Disconnected, json!({"reason": "usb"}));
        thread::sleep(Duration::from_millis(60));

        let manifest = rolling.flush_and_seal("interrupted").unwrap();
        assert_eq!(manifest.status, "interrupted");
        assert!(
            manifest.segments.len() >= 2,
            "expected multiple segments, got {}",
            manifest.segments.len()
        );
        for seg in &manifest.segments {
            assert!(hlidx_path_for(&dir.join(&seg.file)).is_file());
        }

        let store = ReplayStore::open(&dir).unwrap();
        assert!(!store.recovery().recovered);
        assert_eq!(store.total_samples(), 2000);
        let s = store.get_series(a.id()).unwrap();
        let all = s.read_range(0, i64::MAX, 3000).unwrap();
        assert_eq!(all.t.len(), 2000);
        assert_eq!(all.t[0], 1_000_000);
        assert_eq!(all.t[1999], 2_000_000_000);
        assert_eq!(store.events_in(0, i64::MAX).len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rolling_recorder_prunes_by_retention_secs_and_size_cap_keeping_latest() {
        let dir = scratch_dir("prune");
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);

        let mut cfg = RollingConfig::with_dir(dir.clone());
        cfg.segment_secs = 60;
        cfg.segment_max_bytes = 1024;
        cfg.flush_interval_ms = 20;
        cfg.sync_interval_ms = 50;
        cfg.retention_secs = 10;
        cfg.max_size_bytes = 4 * 1024;

        let rolling = RollingRecorder::start(tsdb.clone(), cfg).unwrap();

        for batch in 0..8i64 {
            let base = batch * 5_000_000_000;
            for i in 0..250i64 {
                a.push(base + i * 1_000_000, (batch * 1000 + i) as f64 * 1.17);
            }
            thread::sleep(Duration::from_millis(55));
        }

        let manifest = rolling.flush_and_seal("sealed").unwrap();
        let total_bytes: u64 = manifest.segments.iter().map(|s| s.bytes).sum();
        assert!(
            total_bytes <= 4 * 1024 || manifest.segments.len() == 1,
            "pruner failed to cap bytes: {total_bytes} bytes across {} segs",
            manifest.segments.len()
        );

        let store = ReplayStore::open(&dir).unwrap();
        let s = store.get_series(a.id()).unwrap();
        let (_, hi) = s.time_bounds().unwrap();
        assert_eq!(hi, 7 * 5_000_000_000 + 249 * 1_000_000);

        let _ = fs::remove_dir_all(&dir);
    }
}
