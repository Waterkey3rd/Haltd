//! Shared `.haltd/recordings/` repository management with O(1) metadata listing
//! and streaming segment-level save/export (never loads full recordings into memory).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::index::{hlidx_path_for, read_index_directory, rebuild_index_from_hlrec};
use crate::record::{export_recording_csv, SessionMeta, CHUNK_LIMIT};
use crate::replay::ReplayStore;
use crate::rolling::{
    read_manifest, write_manifest_atomic, RollingManifest, RollingSegment, MANIFEST_VERSION,
};
use crate::segment::{unix_now_ns, SegmentFile};
use crate::view::TimelineView;
use crate::CsvOptions;

/// Metadata summary of a rolling buffer or saved recording (directory or standalone `.hlrec`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingEntry {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub path: String,
    pub status: String,
    pub recovered: bool,
    pub span_secs: f64,
    pub samples: u64,
    pub bytes: u64,
    pub segments: usize,
    pub modified_unix_ms: u64,
}

/// Result of snapshotting the rolling buffer into a saved recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedRecording {
    pub path: PathBuf,
    pub samples: u64,
    pub bytes: u64,
    pub recovered: bool,
}

/// Result of pruning saved and/or rolling recordings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneSummary {
    pub deleted: usize,
    pub freed_bytes: u64,
    pub paths: Vec<String>,
}

/// Filesystem repository rooted at `<workspace>/.haltd/recordings` (or daemon cache root).
#[derive(Clone, Debug)]
pub struct RecordingStore {
    root: PathBuf,
}

impl RecordingStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn for_workspace(workspace: &Path) -> Self {
        Self::new(workspace.join(".haltd").join("recordings"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn rolling_dir(&self) -> PathBuf {
        self.root.join("rolling")
    }

    pub fn saved_dir(&self) -> PathBuf {
        self.root.join("saved")
    }

    pub fn rolling_has_artifacts(&self) -> bool {
        let rolling_dir = self.rolling_dir();
        if !rolling_dir.is_dir() {
            return false;
        }
        if rolling_dir.join("manifest.json").is_file() {
            return true;
        }
        fs::read_dir(&rolling_dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| e.path().is_file() && is_hlrec_file(&e.path()))
        })
    }

    /// O(1) rolling summary read directly from `manifest.json` (never loads `.hlrec` samples).
    pub fn rolling_entry(&self) -> io::Result<Option<RecordingEntry>> {
        let rolling_dir = self.rolling_dir();
        if !self.rolling_has_artifacts() {
            return Ok(None);
        }
        if let Some(mf) = read_manifest(&rolling_dir) {
            let (lo, hi) = manifest_span_bounds(&mf);
            let samples: u64 = mf.segments.iter().map(|s| s.samples).sum();
            let bytes: u64 = mf.segments.iter().map(|s| s.bytes).sum();
            let modified = file_modified_ms(&rolling_dir.join("manifest.json"))
                .max(file_modified_ms(&rolling_dir));
            let status = if mf.status.is_empty() {
                "sealed".to_owned()
            } else {
                mf.status.clone()
            };
            return Ok(Some(RecordingEntry {
                id: "rolling".to_owned(),
                label: "Rolling Buffer (5 min)".to_owned(),
                kind: "rolling".to_owned(),
                path: rolling_dir.to_string_lossy().into_owned(),
                status,
                recovered: false,
                span_secs: span_secs(lo, hi),
                samples,
                bytes,
                segments: mf.segments.len(),
                modified_unix_ms: modified,
            }));
        }
        let store = ReplayStore::open(&rolling_dir)?;
        let (lo, hi) = store
            .time_bounds()
            .map(|(a, b)| (Some(a), Some(b)))
            .unwrap_or((None, None));
        Ok(Some(RecordingEntry {
            id: "rolling".to_owned(),
            label: "Rolling Buffer (5 min)".to_owned(),
            kind: "rolling".to_owned(),
            path: rolling_dir.to_string_lossy().into_owned(),
            status: if store.recovery().recovered {
                "recovered".to_owned()
            } else {
                "sealed".to_owned()
            },
            recovered: store.recovery().recovered,
            span_secs: span_secs(lo, hi),
            samples: store.total_samples(),
            bytes: store.total_bytes(),
            segments: store.segment_count(),
            modified_unix_ms: file_modified_ms(&rolling_dir),
        }))
    }

    /// O(1) saved recording listing reading only `manifest.json` or `.hlidx` footers.
    pub fn list_saved(&self) -> io::Result<Vec<RecordingEntry>> {
        let saved_dir = self.saved_dir();
        if !saved_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut paths: Vec<PathBuf> = fs::read_dir(&saved_dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| (p.is_file() && is_hlrec_file(p)) || is_recording_dir(p))
            .collect();
        paths.sort_by_key(|p| std::cmp::Reverse((file_modified_ms(p), p.clone())));

        let mut items = Vec::with_capacity(paths.len());
        for path in paths {
            let Some(name) = path.file_name().and_then(|s| s.to_str()).map(str::to_owned) else {
                continue;
            };
            if path.is_dir() {
                if let Some(mf) = read_manifest(&path) {
                    let (lo, hi) = manifest_span_bounds(&mf);
                    let samples: u64 = mf.segments.iter().map(|s| s.samples).sum();
                    let bytes: u64 = mf.segments.iter().map(|s| s.bytes).sum();
                    let status = if mf.status.is_empty() {
                        "sealed".to_owned()
                    } else {
                        mf.status
                    };
                    items.push(RecordingEntry {
                        id: name.clone(),
                        label: name,
                        kind: "saved".to_owned(),
                        path: path.to_string_lossy().into_owned(),
                        status,
                        recovered: false,
                        span_secs: span_secs(lo, hi),
                        samples,
                        bytes,
                        segments: mf.segments.len(),
                        modified_unix_ms: file_modified_ms(&path.join("manifest.json"))
                            .max(file_modified_ms(&path)),
                    });
                }
                continue;
            }

            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let idx_path = hlidx_path_for(&path);
            let (dir, recovered) = match read_index_directory(&idx_path) {
                Ok(dir) if dir.hlrec_bytes == meta.len() => (dir, false),
                _ => match rebuild_index_from_hlrec(&path, &idx_path) {
                    Ok((dir, recov)) => (dir, recov.recovered),
                    Err(_) => continue,
                },
            };
            let status = if recovered {
                "recovered".to_owned()
            } else {
                dir.session_meta
                    .as_ref()
                    .map(|m| m.status.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "sealed".to_owned())
            };
            items.push(RecordingEntry {
                id: name.clone(),
                label: name,
                kind: "saved".to_owned(),
                path: path.to_string_lossy().into_owned(),
                status,
                recovered,
                span_secs: span_secs(dir.t_min_ns, dir.t_max_ns),
                samples: dir.total_samples,
                bytes: meta.len(),
                segments: 1,
                modified_unix_ms: unix_ms_of(&meta),
            });
        }
        Ok(items)
    }

    pub fn list_all(&self) -> io::Result<Vec<RecordingEntry>> {
        let mut items = Vec::new();
        if let Some(rolling) = self.rolling_entry()? {
            items.push(rolling);
        }
        items.extend(self.list_saved()?);
        Ok(items)
    }

    /// Default directory path for a new segmented recording under `<root>/saved/`.
    pub fn default_saved_path(&self, prefix: &str) -> io::Result<PathBuf> {
        let saved_dir = self.saved_dir();
        fs::create_dir_all(&saved_dir)?;
        let stamp = unix_now_secs();
        let candidate = saved_dir.join(format!("{prefix}-{stamp}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
        for idx in 1..1000u32 {
            let next = saved_dir.join(format!("{prefix}-{stamp}-{idx}"));
            if !next.exists() {
                return Ok(next);
            }
        }
        Ok(saved_dir.join(format!("{prefix}-{}", unix_now_ms())))
    }

    pub fn resolve_saved_path(&self, target: &str) -> Option<PathBuf> {
        let direct = Path::new(target);
        if direct.is_file() || is_recording_dir(direct) {
            return Some(direct.to_path_buf());
        }
        if !is_safe_filename(target) {
            return None;
        }
        let saved_dir = self.saved_dir();
        let in_saved = saved_dir.join(target);
        if in_saved.is_file() || is_recording_dir(&in_saved) {
            return Some(in_saved);
        }
        if !target.ends_with(".hlrec") {
            let with_ext = saved_dir.join(format!("{target}.hlrec"));
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
        None
    }

    /// Save the rolling buffer (optionally time-sliced) with zero full-file in-memory loading.
    pub fn save_rolling(
        &self,
        t0_ns: Option<i64>,
        t1_ns: Option<i64>,
        last_ns: Option<i64>,
        out: Option<&Path>,
        fallback_meta: Option<SessionMeta>,
    ) -> io::Result<SavedRecording> {
        let rolling_dir = self.rolling_dir();
        if !self.rolling_has_artifacts() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no rolling recording found under {}", rolling_dir.display()),
            ));
        }

        let store = ReplayStore::open(&rolling_dir)?;
        let bounds = store.time_bounds();
        let (slice_t0, slice_t1) = if let Some(win) = last_ns.filter(|&w| w > 0) {
            (bounds.map(|(_, hi)| hi.saturating_sub(win)), None)
        } else {
            (t0_ns, t1_ns)
        };

        let dest = match out {
            Some(path) => {
                ensure_parent(path)?;
                path.to_path_buf()
            }
            None => self.default_saved_path("rolling")?,
        };
        let manifest = read_manifest(&rolling_dir);
        let mut meta = store
            .session_meta()
            .cloned()
            .or(fallback_meta)
            .unwrap_or_else(|| SessionMeta {
                version: 2,
                status: "saved".to_owned(),
                ..SessionMeta::default()
            });
        meta.version = 2;
        if let Some(mf) = manifest.as_ref() {
            meta.device = meta.device.or_else(|| mf.device.clone());
            meta.elf = meta.elf.or_else(|| mf.elf.clone());
            meta.workspace = meta.workspace.or_else(|| mf.workspace.clone());
        }
        if meta.origin_unix_ns <= 0 {
            meta.origin_unix_ns = bounds.map_or_else(unix_now_ns, |(lo, _)| lo);
        }
        meta.status = "saved".to_owned();

        let single_file = is_hlrec_file(&dest);
        if !single_file && slice_t0.is_none() && slice_t1.is_none() {
            if let Some(mf) = manifest {
                return copy_rolling_segments(
                    &rolling_dir,
                    &dest,
                    &mf,
                    &meta,
                    store.recovery().recovered,
                );
            }
        }

        let t0 = slice_t0.unwrap_or(i64::MIN);
        let t1 = slice_t1.map_or(i64::MAX, |hi| hi.saturating_add(1));
        if single_file {
            let (samples, bytes) = stream_view_to_single_segment(&store, t0, t1, &dest, &meta)?;
            return Ok(SavedRecording {
                path: dest,
                samples,
                bytes,
                recovered: store.recovery().recovered,
            });
        }

        fs::create_dir_all(&dest)?;
        let series_metas: Vec<_> = store.list_series().into_iter().map(|s| s.meta()).collect();
        let mut seg = SegmentFile::open_in_dir(&dest, 1, &meta, &series_metas)?;
        stream_view_into_segment(&store, t0, t1, &mut seg)?;
        let (sealed_seg, _) = seg.seal("saved")?;
        let samples = sealed_seg.samples;
        let bytes = sealed_seg.bytes;
        let new_mf = RollingManifest {
            version: MANIFEST_VERSION,
            session_id: format!("{}", unix_now_ns()),
            status: "saved".to_owned(),
            active_seq: sealed_seg.seq,
            retention_secs: 0,
            max_size_bytes: 0,
            device: meta.device,
            elf: meta.elf,
            workspace: meta.workspace,
            segments: vec![sealed_seg],
        };
        write_manifest_atomic(&dest, &new_mf)?;
        Ok(SavedRecording {
            path: dest,
            samples,
            bytes,
            recovered: store.recovery().recovered,
        })
    }

    pub fn export_target_csv(
        &self,
        target: &str,
        csv: &Path,
        only_names: &[String],
        options: CsvOptions,
    ) -> io::Result<(PathBuf, u64)> {
        let filter = (!only_names.is_empty()).then_some(only_names);
        let rolling_dir = self.rolling_dir();

        if target == "rolling" {
            if !self.rolling_has_artifacts() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no rolling recording found under {}", rolling_dir.display()),
                ));
            }
            ensure_parent(csv)?;
            let rows = export_recording_csv(&rolling_dir, csv, filter, options)?;
            return Ok((rolling_dir, rows));
        }

        if target == "latest" {
            let saved = self.list_saved()?;
            if let Some(newest) = saved.first() {
                let src = PathBuf::from(&newest.path);
                ensure_parent(csv)?;
                let rows = export_recording_csv(&src, csv, filter, options)?;
                return Ok((src, rows));
            }
            if self.rolling_has_artifacts() {
                ensure_parent(csv)?;
                let rows = export_recording_csv(&rolling_dir, csv, filter, options)?;
                return Ok((rolling_dir, rows));
            }
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no saved or rolling recording found under {}",
                    self.root.display()
                ),
            ));
        }

        let Some(src) = self.resolve_saved_path(target) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("recording target `{target}` was not found"),
            ));
        };
        ensure_parent(csv)?;
        let rows = export_recording_csv(&src, csv, filter, options)?;
        Ok((src, rows))
    }

    pub fn delete_rolling(&self) -> io::Result<(usize, u64)> {
        let rolling_dir = self.rolling_dir();
        if !rolling_dir.is_dir() {
            return Ok((0, 0));
        }
        let stats = dir_files_stats(&rolling_dir);
        fs::remove_dir_all(&rolling_dir)?;
        Ok(stats)
    }

    pub fn delete_saved(&self, name: &str) -> io::Result<u64> {
        if !is_safe_filename(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid recording filename",
            ));
        }
        let path = self.saved_dir().join(name);
        if path.is_dir() {
            let (_, bytes) = dir_files_stats(&path);
            fs::remove_dir_all(&path)?;
            return Ok(bytes);
        }
        if !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "recording not found",
            ));
        }
        let bytes = fs::metadata(&path).map_or(0, |m| m.len());
        fs::remove_file(&path)?;
        let _ = fs::remove_file(hlidx_path_for(&path));
        Ok(bytes)
    }

    pub fn prune(&self, keep_days: u64, include_rolling: bool) -> io::Result<PruneSummary> {
        let cutoff = if keep_days == 0 {
            None
        } else {
            SystemTime::now().checked_sub(Duration::from_secs(keep_days.saturating_mul(86_400)))
        };

        let mut summary = PruneSummary::default();
        let saved_dir = self.saved_dir();
        if saved_dir.is_dir() {
            for entry in fs::read_dir(&saved_dir)?.flatten() {
                let path = entry.path();
                let is_saved_item =
                    (path.is_file() && is_hlrec_file(&path)) || is_recording_dir(&path);
                if !is_saved_item {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let stale = match cutoff {
                    None => true,
                    Some(limit) => meta.modified().map(|m| m < limit).unwrap_or(false),
                };
                if !stale {
                    continue;
                }
                if path.is_dir() {
                    let (_, bytes) = dir_files_stats(&path);
                    fs::remove_dir_all(&path)?;
                    summary.deleted += 1;
                    summary.freed_bytes = summary.freed_bytes.saturating_add(bytes);
                    summary.paths.push(path.to_string_lossy().into_owned());
                } else {
                    let len = meta.len();
                    fs::remove_file(&path)?;
                    let _ = fs::remove_file(hlidx_path_for(&path));
                    summary.deleted += 1;
                    summary.freed_bytes = summary.freed_bytes.saturating_add(len);
                    summary.paths.push(path.to_string_lossy().into_owned());
                }
            }
        }

        if include_rolling && self.rolling_dir().is_dir() {
            let rolling_dir = self.rolling_dir();
            let (files, bytes) = self.delete_rolling()?;
            summary.deleted += files;
            summary.freed_bytes = summary.freed_bytes.saturating_add(bytes);
            summary
                .paths
                .push(rolling_dir.to_string_lossy().into_owned());
        }

        Ok(summary)
    }
}

fn copy_rolling_segments(
    src_dir: &Path,
    dest_dir: &Path,
    mf: &RollingManifest,
    meta: &SessionMeta,
    recovered: bool,
) -> io::Result<SavedRecording> {
    fs::create_dir_all(dest_dir)?;
    let mut copied_segments: Vec<RollingSegment> = Vec::with_capacity(mf.segments.len());
    let mut total_samples = 0u64;
    let mut total_bytes = 0u64;
    for seg in &mf.segments {
        let src_rec = src_dir.join(&seg.file);
        if !src_rec.is_file() {
            continue;
        }
        let dst_rec = dest_dir.join(&seg.file);
        fs::copy(&src_rec, &dst_rec)?;
        let src_idx = hlidx_path_for(&src_rec);
        let dst_idx = hlidx_path_for(&dst_rec);
        if src_idx.is_file() {
            let _ = fs::copy(&src_idx, &dst_idx);
        }
        let bytes = fs::metadata(&dst_rec).map_or(seg.bytes, |m| m.len());
        total_samples = total_samples.saturating_add(seg.samples);
        total_bytes = total_bytes.saturating_add(bytes);
        let mut cloned = seg.clone();
        cloned.bytes = bytes;
        cloned.status = "saved".to_owned();
        copied_segments.push(cloned);
    }
    let saved_mf = RollingManifest {
        version: MANIFEST_VERSION,
        session_id: format!("{}", unix_now_ns()),
        status: "saved".to_owned(),
        active_seq: copied_segments.last().map_or(0, |s| s.seq),
        retention_secs: 0,
        max_size_bytes: 0,
        device: meta.device.clone(),
        elf: meta.elf.clone(),
        workspace: meta.workspace.clone(),
        segments: copied_segments,
    };
    write_manifest_atomic(dest_dir, &saved_mf)?;
    Ok(SavedRecording {
        path: dest_dir.to_path_buf(),
        samples: total_samples,
        bytes: total_bytes,
        recovered,
    })
}

fn stream_view_to_single_segment(
    store: &ReplayStore,
    t0: i64,
    t1: i64,
    dest: &Path,
    meta: &SessionMeta,
) -> io::Result<(u64, u64)> {
    let series_metas: Vec<_> = store.list_series().into_iter().map(|s| s.meta()).collect();
    let mut seg = SegmentFile::create_standalone(dest.to_path_buf(), meta, &series_metas)?;
    stream_view_into_segment(store, t0, t1, &mut seg)?;
    let (sealed, _) = seg.seal("saved")?;
    Ok((sealed.samples, sealed.bytes))
}

fn stream_view_into_segment(
    store: &ReplayStore,
    t0: i64,
    t1: i64,
    seg: &mut SegmentFile,
) -> io::Result<()> {
    for src in store.list_series() {
        let id = src.id();
        let mut cursor = 0u64;
        loop {
            let (chunk, next) = src.read_range_chunk(t0, t1, cursor, CHUNK_LIMIT)?;
            if chunk.is_empty() {
                break;
            }
            cursor = next;
            let times: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
            let values: Vec<f64> = chunk.iter().map(|(_, v)| *v).collect();
            seg.write_samples(id, &times, &values)?;
        }
    }
    for ev in store.events_in(t0, t1) {
        seg.write_event(&ev)?;
    }
    Ok(())
}

pub fn is_safe_filename(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.contains("..")
}

pub fn file_modified_ms(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |meta| unix_ms_of(&meta))
}

pub fn span_secs(lo: Option<i64>, hi: Option<i64>) -> f64 {
    match (lo, hi) {
        (Some(a), Some(b)) if b > a => (b - a) as f64 / 1e9,
        _ => 0.0,
    }
}

fn is_hlrec_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("hlrec"))
}

fn is_recording_dir(path: &Path) -> bool {
    path.is_dir() && path.join("manifest.json").is_file()
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn unix_ms_of(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

fn manifest_span_bounds(mf: &RollingManifest) -> (Option<i64>, Option<i64>) {
    let lo = mf.segments.iter().filter_map(|s| s.t_min_ns).min();
    let hi = mf.segments.iter().filter_map(|s| s.t_max_ns).max();
    (lo, hi)
}

fn dir_files_stats(dir: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    files += 1;
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
    }
    (files, bytes)
}
