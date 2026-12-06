//! Per-project segmented rolling `.hlrec` writer, FIFO pruner, and multi-segment loader.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::record::{
    encode_samples_payload, read_recording_tolerant, write_frame, Checkpoint, Recording,
    RecoveryInfo, SessionMeta, CHUNK_LIMIT, MAGIC, TAG_CHECKPOINT, TAG_EVENT, TAG_SAMPLES,
    TAG_SERIES, TAG_SESSION_META,
};
use crate::{SeriesMeta, Tsdb};

const MANIFEST_FILE: &str = "manifest.json";
const MANIFEST_VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub struct RollingConfig {
    pub dir: PathBuf,
    pub retention_secs: u64,
    pub max_size_bytes: u64,
    pub segment_secs: u64,
    pub segment_max_bytes: u64,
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
            flush_interval_ms: 200,
            sync_interval_ms: 1000,
            session_meta: SessionMeta {
                version: 1,
                status: "active".to_owned(),
                ..SessionMeta::default()
            },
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

pub fn ensure_recordings_gitignore(workspace: &Path) -> io::Result<()> {
    let haltd_dir = workspace.join(".haltd");
    fs::create_dir_all(&haltd_dir)?;
    let path = haltd_dir.join(".gitignore");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let already = existing.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "recordings/" || trimmed == "recordings" || trimmed == "/recordings/"
    });
    if already {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str("recordings/\n");
    fs::write(&path, updated)
}

fn unix_now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64)
}

pub fn read_manifest(rolling_dir: &Path) -> Option<RollingManifest> {
    let text = fs::read_to_string(rolling_dir.join(MANIFEST_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_manifest_atomic(rolling_dir: &Path, manifest: &RollingManifest) -> io::Result<()> {
    fs::create_dir_all(rolling_dir)?;
    let target = rolling_dir.join(MANIFEST_FILE);
    let tmp = rolling_dir.join("manifest.json.tmp");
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

struct ActiveSegment {
    seq: u64,
    file_name: String,
    path: PathBuf,
    out: BufWriter<File>,
    started: Instant,
    started_unix_ns: i64,
    t_min_ns: Option<i64>,
    t_max_ns: Option<i64>,
    samples: u64,
    dirty_since_sync: bool,
    last_sync: Instant,
    manifest_dirty: bool,
}

impl ActiveSegment {
    fn open(dir: &Path, seq: u64, meta: &SessionMeta, series: &[SeriesMeta]) -> io::Result<Self> {
        let now_ns = unix_now_ns();
        let unix_secs = (now_ns / 1_000_000_000).max(0);
        let file_name = format!("seg_{seq:06}_{unix_secs}.hlrec");
        let path = dir.join(&file_name);
        let file = File::create(&path)?;
        let mut out = BufWriter::new(file);
        out.write_all(MAGIC)?;
        let mut seg_meta = meta.clone();
        seg_meta.segment_seq = seq;
        seg_meta.origin_unix_ns = if seg_meta.origin_unix_ns == 0 {
            now_ns
        } else {
            seg_meta.origin_unix_ns
        };
        if seg_meta.status.is_empty() {
            seg_meta.status = "active".to_owned();
        }
        let meta_payload = serde_json::to_vec(&seg_meta).map_err(io::Error::other)?;
        write_frame(&mut out, TAG_SESSION_META, &meta_payload)?;
        for s in series {
            let s_payload = serde_json::to_vec(s).map_err(io::Error::other)?;
            write_frame(&mut out, TAG_SERIES, &s_payload)?;
        }
        out.flush()?;
        Ok(Self {
            seq,
            file_name,
            path,
            out,
            started: Instant::now(),
            started_unix_ns: now_ns,
            t_min_ns: None,
            t_max_ns: None,
            samples: 0,
            dirty_since_sync: true,
            last_sync: Instant::now(),
            manifest_dirty: true,
        })
    }

    fn current_bytes(&self) -> u64 {
        let disk = self.out.get_ref().metadata().map_or(0, |m| m.len());
        disk.saturating_add(self.out.buffer().len() as u64)
    }

    fn sync_file(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        self.dirty_since_sync = false;
        self.last_sync = Instant::now();
        Ok(())
    }

    fn seal(mut self, status: &str) -> io::Result<RollingSegment> {
        let cp = Checkpoint {
            samples: self.samples,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
        };
        let payload = serde_json::to_vec(&cp).map_err(io::Error::other)?;
        write_frame(&mut self.out, TAG_CHECKPOINT, &payload)?;
        self.sync_file()?;
        let bytes = fs::metadata(&self.path).map_or(0, |m| m.len());
        Ok(RollingSegment {
            seq: self.seq,
            file: self.file_name,
            started_unix_ns: self.started_unix_ns,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            samples: self.samples,
            bytes,
            status: status.to_owned(),
        })
    }

    fn snapshot_meta(&self) -> RollingSegment {
        RollingSegment {
            seq: self.seq,
            file: self.file_name.clone(),
            started_unix_ns: self.started_unix_ns,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            samples: self.samples,
            bytes: self.current_bytes(),
            status: "active".to_owned(),
        }
    }
}

struct RollingWorker {
    tsdb: Arc<Tsdb>,
    config: RollingConfig,
    manifest: RollingManifest,
    cursors: BTreeMap<u32, u64>,
    last_event: u64,
    active: ActiveSegment,
    status_out: Arc<Mutex<RollingStatus>>,
}

impl RollingWorker {
    fn sync_manifest_with_active(&mut self) -> io::Result<()> {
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
                let meta = serde_json::to_vec(&series.meta()).map_err(io::Error::other)?;
                write_frame(&mut self.active.out, TAG_SERIES, &meta)?;
                self.active.dirty_since_sync = true;
                // New series added while running start at cursor 0 so zero early samples are lost.
                self.cursors.insert(id, 0);
            }
            loop {
                let cursor = self.cursors[&id];
                let chunk = series.read_since(cursor, CHUNK_LIMIT);
                if chunk.t.is_empty() {
                    break;
                }
                if let (Some(&first), Some(&last)) = (chunk.t.first(), chunk.t.last()) {
                    self.active.t_min_ns =
                        Some(self.active.t_min_ns.map_or(first, |p| p.min(first)));
                    self.active.t_max_ns = Some(self.active.t_max_ns.map_or(last, |p| p.max(last)));
                }
                let payload = encode_samples_payload(id, &chunk.t, &chunk.v);
                write_frame(&mut self.active.out, TAG_SAMPLES, &payload)?;
                self.active.samples += chunk.t.len() as u64;
                self.active.dirty_since_sync = true;
                self.active.manifest_dirty = true;
                wrote_new_samples = true;
                self.cursors.insert(id, chunk.next);
            }
        }
        for event in self.tsdb.events_since(self.last_event) {
            self.last_event = event.seq;
            let payload = serde_json::to_vec(&event).map_err(io::Error::other)?;
            write_frame(&mut self.active.out, TAG_EVENT, &payload)?;
            self.active.dirty_since_sync = true;
            self.active.manifest_dirty = true;
        }
        self.active.out.flush()?;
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
        let seg_secs = Duration::from_secs(self.config.segment_secs.max(1));
        let seg_max_bytes = self.config.segment_max_bytes.max(1024);
        let should_rotate = self.active.samples > 0
            && (self.active.started.elapsed() >= seg_secs
                || self.active.current_bytes() >= seg_max_bytes);
        if !should_rotate {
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

        // Replace placeholder active segment safely on rotation.
        let dummy = ActiveSegment::open(
            &self.config.dir,
            next_seq,
            &self.config.session_meta,
            &known_series,
        )?;
        let old = std::mem::replace(&mut self.active, dummy);
        let sealed = old.seal("sealed")?;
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
        let sealed = self.active.seal(final_status)?;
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

fn prune_manifest_segments(dir: &Path, manifest: &mut RollingManifest, active_seq: Option<u64>) {
    let retention_ns = i128::from(manifest.retention_secs) * 1_000_000_000;
    let max_bytes = manifest.max_size_bytes;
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
        let _ = fs::remove_file(dir.join(&removed.file));
    }
}

pub struct RollingRecorder {
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    final_status: Arc<Mutex<String>>,
    status: Arc<Mutex<RollingStatus>>,
    thread: Option<JoinHandle<io::Result<RollingManifest>>>,
}

impl RollingRecorder {
    pub fn start(tsdb: Arc<Tsdb>, config: RollingConfig) -> io::Result<Self> {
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
        // Keep only prior segments that actually remain on disk; heal stale "active" status.
        manifest.segments.retain(|seg| {
            let p = config.dir.join(&seg.file);
            p.is_file()
        });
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
        for s in &initial_series {
            // Existing series start from their current total so stale pre-bind samples don't duplicate.
            cursors.insert(s.id(), s.total());
        }
        let last_event = tsdb.events_since(0).last().map_or(0, |e| e.seq);

        let active = ActiveSegment::open(&config.dir, seq, &config.session_meta, &initial_metas)?;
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
            last_event,
            active,
            status_out: status.clone(),
        };

        let stop_flag = stop.clone();
        let final_status_flag = final_status.clone();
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

/// Merge all rolling segments in `rolling_dir` into a single [`Recording`],
/// optionally sliced to `[t0, t1]` inclusive/exclusive nanoseconds (`t0 <= t <= t1`).
pub fn read_rolling_dir(
    rolling_dir: &Path,
    t0: Option<i64>,
    t1: Option<i64>,
) -> io::Result<(Recording, RecoveryInfo, Option<RollingManifest>)> {
    let manifest = read_manifest(rolling_dir);
    let files: Vec<PathBuf> = if let Some(ref mf) = manifest {
        mf.segments
            .iter()
            .map(|seg| rolling_dir.join(&seg.file))
            .filter(|p| p.is_file())
            .collect()
    } else {
        let mut found: Vec<PathBuf> = fs::read_dir(rolling_dir)?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("hlrec"))
            .collect();
        found.sort();
        found
    };

    let mut merged = Recording::default();
    let mut recovery = RecoveryInfo::default();
    let mut name_to_id: BTreeMap<String, u32> = BTreeMap::new();
    let mut next_id = 1u32;

    for path in files {
        let (seg_rec, seg_recov) = match read_recording_tolerant(&path) {
            Ok(pair) => pair,
            Err(_) => continue,
        };
        if seg_recov.recovered {
            recovery.recovered = true;
            recovery.dropped_tail_bytes += seg_recov.dropped_tail_bytes;
        }
        if merged.meta.is_none() {
            merged.meta = seg_rec.meta;
        }

        let mut local_map: BTreeMap<u32, u32> = BTreeMap::new();
        for meta in seg_rec.series {
            let unified_id = if let Some(&id) = name_to_id.get(&meta.name) {
                id
            } else {
                let id = next_id;
                next_id += 1;
                name_to_id.insert(meta.name.clone(), id);
                let mut cloned = meta.clone();
                cloned.id = id;
                merged.series.push(cloned);
                id
            };
            local_map.insert(meta.id, unified_id);
        }

        for (local_id, pts) in seg_rec.samples {
            let Some(&unified_id) = local_map.get(&local_id) else {
                continue;
            };
            let entry = merged.samples.entry(unified_id).or_default();
            for (t, v) in pts {
                if t0.is_some_and(|lo| t < lo) || t1.is_some_and(|hi| t > hi) {
                    continue;
                }
                entry.push((t, v));
            }
        }

        for ev in seg_rec.events {
            if t0.is_some_and(|lo| ev.t < lo) || t1.is_some_and(|hi| ev.t > hi) {
                continue;
            }
            merged.events.push(ev);
        }
    }

    for pts in merged.samples.values_mut() {
        pts.sort_by_key(|(t, _)| *t);
        pts.dedup_by_key(|(t, _)| *t);
    }
    merged.events.sort_by_key(|e| (e.t, e.seq));

    let total_samples: u64 = merged.samples.values().map(|v| v.len() as u64).sum();
    let t_min_ns = merged
        .samples
        .values()
        .filter_map(|v| v.first().map(|(t, _)| *t))
        .min();
    let t_max_ns = merged
        .samples
        .values()
        .filter_map(|v| v.last().map(|(t, _)| *t))
        .max();
    merged.checkpoint = Some(Checkpoint {
        samples: total_samples,
        t_min_ns,
        t_max_ns,
    });

    Ok((merged, recovery, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventKind;
    use serde_json::json;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("haltd-rolling-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn gitignore_helper_adds_recordings_once_idempotently() {
        let ws = scratch("gitignore");
        ensure_recordings_gitignore(&ws).unwrap();
        ensure_recordings_gitignore(&ws).unwrap();
        let text = fs::read_to_string(ws.join(".haltd/.gitignore")).unwrap();
        assert_eq!(text.matches("recordings/").count(), 1);
        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn rolling_recorder_rotates_cleanly_without_gaps_or_duplicates() {
        let dir = scratch("rotate");
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("sig_a".to_owned(), None, None);

        let mut cfg = RollingConfig::with_dir(dir.clone());
        cfg.segment_max_bytes = 128; // force frequent rotations
        cfg.segment_secs = 60;
        cfg.flush_interval_ms = 20;
        cfg.sync_interval_ms = 50;

        let rolling = RollingRecorder::start(tsdb.clone(), cfg).unwrap();
        for i in 1..=200i64 {
            a.push(i * 1_000_000, i as f64);
            if i % 40 == 0 {
                thread::sleep(Duration::from_millis(35));
            }
        }
        tsdb.push_event(EventKind::Disconnected, json!({"reason": "usb lost"}));
        thread::sleep(Duration::from_millis(40));
        let manifest = rolling.flush_and_seal("interrupted").unwrap();

        assert!(
            manifest.segments.len() >= 2,
            "expected multiple segments, got {}",
            manifest.segments.len()
        );
        assert_eq!(manifest.status, "interrupted");
        assert_eq!(manifest.segments.last().unwrap().status, "interrupted");

        let (merged, recovery, _) = read_rolling_dir(&dir, None, None).unwrap();
        assert!(!recovery.recovered);
        let id = merged.series[0].id;
        let samples = &merged.samples[&id];
        assert_eq!(samples.len(), 200);
        for i in 1..=200usize {
            assert_eq!(samples[i - 1], ((i as i64) * 1_000_000, i as f64));
        }
        assert!(merged
            .events
            .iter()
            .any(|e| e.kind == EventKind::Disconnected));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rolling_recorder_prunes_by_retention_secs_and_size_cap_keeping_latest() {
        let dir = scratch("prune");
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("sig_a".to_owned(), None, None);

        let mut cfg = RollingConfig::with_dir(dir.clone());
        cfg.retention_secs = 300; // 5 minutes
        cfg.max_size_bytes = 2048; // tight disk cap too
        cfg.segment_max_bytes = 128;
        cfg.segment_secs = 60;
        cfg.flush_interval_ms = 20;
        cfg.sync_interval_ms = 50;

        let rolling = RollingRecorder::start(tsdb.clone(), cfg).unwrap();
        // Push samples spanning 0s .. 600s in bursts so rotations trigger FIFO retention pruning.
        for sec in (0..=600i64).step_by(20) {
            for k in 0..8i64 {
                a.push(sec * 1_000_000_000 + k * 1_000_000, (sec + k) as f64);
            }
            thread::sleep(Duration::from_millis(35));
        }
        let manifest = rolling.flush_and_seal("sealed").unwrap();
        assert!(!manifest.segments.is_empty());

        let (merged, _, _) = read_rolling_dir(&dir, None, None).unwrap();
        let id = merged.series[0].id;
        let samples = &merged.samples[&id];
        // Oldest sample around t=0s must have been pruned, newest sample at t=600s retained!
        assert!(samples.first().unwrap().0 > 0);
        assert!(samples.last().unwrap().0 >= 600 * 1_000_000_000);

        let _ = fs::remove_dir_all(&dir);
    }
}
