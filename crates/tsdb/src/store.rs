//! Shared `.haltd/recordings/` repository management used by both CLI (`haltd record`)
//! and daemon RPC (`record.*`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::{
    export_recording_csv, read_manifest, read_recording_tolerant, read_rolling_dir,
    write_recording_hlrec, CsvOptions, Recording, RecoveryInfo, RollingManifest, SessionMeta, Tsdb,
};

/// Metadata summary of a rolling buffer or saved `.hlrec` recording.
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

/// Result of snapshotting the rolling buffer into a standalone `.hlrec` file.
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
        let dir = self.rolling_dir();
        if !dir.is_dir() {
            return false;
        }
        if dir.join("manifest.json").is_file() {
            return true;
        }
        fs::read_dir(&dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| is_hlrec_ext(&entry.path(), false))
        })
    }

    pub fn rolling_entry(&self) -> io::Result<Option<RecordingEntry>> {
        let rolling_dir = self.rolling_dir();
        if !self.rolling_has_artifacts() {
            return Ok(None);
        }
        let manifest = read_manifest(&rolling_dir);
        let (rec, recov, _) = read_rolling_dir(&rolling_dir, None, None)?;
        let (samples, t_min, t_max) = recording_summary(&rec);
        let (lo, hi) = match (t_min, t_max) {
            (Some(a), Some(b)) => (Some(a), Some(b)),
            _ => manifest
                .as_ref()
                .map(manifest_span_bounds)
                .unwrap_or((None, None)),
        };

        let mut bytes = 0u64;
        let mut seg_files = 0usize;
        let mut modified_ms = file_modified_ms(&rolling_dir);
        if let Ok(entries) = fs::read_dir(&rolling_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(meta) = entry.metadata() {
                    modified_ms = modified_ms.max(unix_ms_of(&meta));
                    if is_hlrec_ext(&path, true) {
                        seg_files += 1;
                        bytes = bytes.saturating_add(meta.len());
                    }
                }
            }
        }

        let segments = manifest
            .as_ref()
            .map(|m| m.segments.len().max(seg_files))
            .unwrap_or(seg_files);
        let status = manifest
            .as_ref()
            .map(|m| m.status.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                rec.meta
                    .as_ref()
                    .map(|m| m.status.clone())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| {
                if recov.recovered {
                    "recovered".to_owned()
                } else {
                    "sealed".to_owned()
                }
            });

        Ok(Some(RecordingEntry {
            id: "rolling".to_owned(),
            label: "Rolling Buffer (5 min)".to_owned(),
            kind: "rolling".to_owned(),
            path: rolling_dir.to_string_lossy().into_owned(),
            status,
            recovered: recov.recovered,
            span_secs: span_secs(lo, hi),
            samples,
            bytes,
            segments,
            modified_unix_ms: modified_ms,
        }))
    }

    pub fn list_saved(&self) -> io::Result<Vec<RecordingEntry>> {
        let saved_dir = self.saved_dir();
        if !saved_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut paths: Vec<PathBuf> = fs::read_dir(&saved_dir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_hlrec_ext(p, true))
            .collect();
        paths.sort_by_key(|p| std::cmp::Reverse((file_modified_ms(p), p.clone())));

        let mut items = Vec::with_capacity(paths.len());
        for path in paths {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let Ok((rec, recov)) = read_recording_tolerant(&path) else {
                continue;
            };
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("recording.hlrec")
                .to_owned();
            let (samples, lo, hi) = recording_summary(&rec);
            let status = if recov.recovered {
                "recovered".to_owned()
            } else {
                rec.meta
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
                recovered: recov.recovered,
                span_secs: span_secs(lo, hi),
                samples,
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

    pub fn default_saved_path(&self, prefix: &str) -> io::Result<PathBuf> {
        let saved_dir = self.saved_dir();
        fs::create_dir_all(&saved_dir)?;
        let stamp = unix_now_secs();
        let candidate = saved_dir.join(format!("{prefix}-{stamp}.hlrec"));
        if !candidate.exists() {
            return Ok(candidate);
        }
        for idx in 1..1000u32 {
            let next = saved_dir.join(format!("{prefix}-{stamp}-{idx}.hlrec"));
            if !next.exists() {
                return Ok(next);
            }
        }
        Ok(saved_dir.join(format!("{prefix}-{}.hlrec", unix_now_ms())))
    }

    pub fn resolve_saved_path(&self, target: &str) -> Option<PathBuf> {
        let direct = Path::new(target);
        if direct.is_file() {
            return Some(direct.to_path_buf());
        }
        if !is_safe_filename(target) {
            return None;
        }
        let saved_dir = self.saved_dir();
        let in_saved = saved_dir.join(target);
        if in_saved.is_file() {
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

        let (mut rec, mut recov, manifest) = read_rolling_dir(&rolling_dir, None, None)?;
        let (_, t_min_all, t_max_all) = recording_summary(&rec);

        let (slice_t0, slice_t1) = if let Some(win) = last_ns.filter(|&w| w > 0) {
            (t_max_all.map(|hi| hi.saturating_sub(win)), None)
        } else {
            (t0_ns, t1_ns)
        };
        if slice_t0.is_some() || slice_t1.is_some() {
            let (sliced, slice_recov, _) = read_rolling_dir(&rolling_dir, slice_t0, slice_t1)?;
            rec = sliced;
            recov = merge_recovery(recov, slice_recov);
        }

        let mut meta = rec.meta.take().unwrap_or_else(|| {
            let mut base = fallback_meta.unwrap_or_else(|| SessionMeta {
                version: 2,
                status: "saved".to_owned(),
                ..SessionMeta::default()
            });
            if let Some(mf) = manifest.as_ref() {
                base.device = mf.device.clone().or(base.device);
                base.elf = mf.elf.clone().or(base.elf);
                if !mf.status.is_empty() {
                    base.status = mf.status.clone();
                }
                if base.origin_unix_ns <= 0 {
                    if let Some(seg) = mf.segments.first() {
                        base.origin_unix_ns = seg.started_unix_ns;
                    }
                }
            }
            if let Some(lo) = t_min_all {
                base.origin_unix_ns = lo;
            }
            if base.origin_unix_ns <= 0 {
                base.origin_unix_ns = unix_now_ns();
            }
            base
        });
        if meta.status.is_empty() {
            meta.status = "saved".to_owned();
        }
        rec.meta = Some(meta);

        let dest = match out {
            Some(path) => {
                ensure_parent(path)?;
                path.to_path_buf()
            }
            None => self.default_saved_path("rolling")?,
        };
        let written = write_recording_hlrec(&rec, &dest)?;
        let (summary_samples, _, _) = recording_summary(&rec);
        let bytes = fs::metadata(&dest).map_or(0, |m| m.len());
        Ok(SavedRecording {
            path: dest,
            samples: summary_samples.max(written),
            bytes,
            recovered: recov.recovered,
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
            let rows = self.export_rolling_csv(csv, only_names, options)?;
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
                let rows = self.export_rolling_csv(csv, only_names, options)?;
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

    fn export_rolling_csv(
        &self,
        csv: &Path,
        only_names: &[String],
        options: CsvOptions,
    ) -> io::Result<u64> {
        let rolling_dir = self.rolling_dir();
        if !self.rolling_has_artifacts() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no rolling recording found under {}", rolling_dir.display()),
            ));
        }
        let (rec, _, _) = read_rolling_dir(&rolling_dir, None, None)?;
        ensure_parent(csv)?;
        let tsdb = Tsdb::from_recording(rec);
        let series_ids: Vec<u32> = tsdb
            .list()
            .into_iter()
            .filter(|s| {
                only_names.is_empty() || only_names.iter().any(|wanted| wanted == &s.meta().name)
            })
            .map(|s| s.id())
            .collect();
        let (t0, t1) = tsdb
            .time_bounds()
            .map(|(lo, hi)| (lo, hi.saturating_add(1)))
            .unwrap_or((0, 0));
        tsdb.export_csv_with(&series_ids, t0, t1, options, csv)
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
        if !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "recording not found",
            ));
        }
        let bytes = fs::metadata(&path).map_or(0, |m| m.len());
        fs::remove_file(&path)?;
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
                if !path.is_file() || !is_hlrec_ext(&path, true) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let stale = match cutoff {
                    None => true,
                    Some(limit) => meta.modified().map(|m| m < limit).unwrap_or(false),
                };
                if stale {
                    let len = meta.len();
                    fs::remove_file(&path)?;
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

pub fn is_safe_filename(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && !name.contains("..")
}

pub fn file_modified_ms(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |meta| unix_ms_of(&meta))
}

pub fn recording_summary(rec: &Recording) -> (u64, Option<i64>, Option<i64>) {
    let samples = rec.checkpoint.map_or_else(
        || rec.samples.values().map(|v| v.len() as u64).sum(),
        |cp| cp.samples,
    );
    let t_min = rec.checkpoint.and_then(|cp| cp.t_min_ns).or_else(|| {
        rec.samples
            .values()
            .filter_map(|v| v.first().map(|(t, _)| *t))
            .min()
    });
    let t_max = rec.checkpoint.and_then(|cp| cp.t_max_ns).or_else(|| {
        rec.samples
            .values()
            .filter_map(|v| v.last().map(|(t, _)| *t))
            .max()
    });
    (samples, t_min, t_max)
}

pub fn span_secs(lo: Option<i64>, hi: Option<i64>) -> f64 {
    match (lo, hi) {
        (Some(a), Some(b)) if b > a => (b - a) as f64 / 1e9,
        _ => 0.0,
    }
}

fn is_hlrec_ext(path: &Path, include_legacy_jlrec: bool) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("hlrec")
                || (include_legacy_jlrec && ext.eq_ignore_ascii_case("jlrec"))
        })
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn unix_ms_of(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis().min(u64::MAX as u128) as u64)
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unix_now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn unix_now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64)
}

fn manifest_span_bounds(manifest: &RollingManifest) -> (Option<i64>, Option<i64>) {
    let lo = manifest.segments.iter().filter_map(|s| s.t_min_ns).min();
    let hi = manifest.segments.iter().filter_map(|s| s.t_max_ns).max();
    (lo, hi)
}

fn merge_recovery(a: RecoveryInfo, b: RecoveryInfo) -> RecoveryInfo {
    RecoveryInfo {
        recovered: a.recovered || b.recovered,
        dropped_tail_bytes: a.dropped_tail_bytes.saturating_add(b.dropped_tail_bytes),
    }
}

fn dir_files_stats(dir: &Path) -> (usize, u64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let (sub_count, sub_bytes) = dir_files_stats(&path);
            count += sub_count;
            bytes = bytes.saturating_add(sub_bytes);
        } else if let Ok(meta) = entry.metadata() {
            count += 1;
            bytes = bytes.saturating_add(meta.len());
        }
    }
    (count, bytes)
}
