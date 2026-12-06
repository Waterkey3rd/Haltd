//! CLI subcommands for managing rolling and saved recordings (`haltd record`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Subcommand;
use engine::project::find_haltd_workspace;
use serde::Serialize;
use serde_json::json;
use tsdb::{
    export_recording_csv, read_manifest, read_recording_tolerant, read_rolling_dir,
    write_recording_hlrec, CsvOptions, RecoveryInfo, RollingManifest, SessionMeta, Tsdb,
};

use crate::cli_error::{parse_duration, CliError};

/// Inspect, snapshot, export, and prune `.haltd/recordings/`.
#[derive(Subcommand)]
pub enum RecordCommand {
    /// List rolling and saved recordings under `<dir>/.haltd/recordings/`.
    List {
        /// Project directory containing `.haltd/`.
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Save a standalone `.hlrec` snapshot from the rolling 5-minute buffer.
    Save {
        /// Project directory containing `.haltd/`.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Only export the trailing time window, e.g. `60s`, `5m`, `500ms`.
        #[arg(long)]
        last: Option<String>,
        /// Destination `.hlrec` path (defaults to `<dir>/.haltd/recordings/saved/rolling-<unix>.hlrec`).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Export `rolling`, `latest`, a saved recording name, or a `.hlrec` file path to CSV.
    Export {
        /// Target: `rolling`, `latest`, a filename in `saved/`, or an explicit `.hlrec` path.
        target: String,
        /// Output CSV path.
        #[arg(long)]
        csv: PathBuf,
        /// Project directory containing `.haltd/`.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Zero-order hold across mixed-rate series.
        #[arg(long)]
        zoh: bool,
        /// Optional series name filter (repeatable).
        #[arg(long)]
        series: Vec<String>,
        /// Emit absolute timestamps instead of t=0 relative seconds.
        #[arg(long)]
        absolute_time: bool,
    },
    /// Remove old saved `.hlrec` recordings (and optionally clear `rolling/`).
    Prune {
        /// Project directory containing `.haltd/`.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Keep saved recordings newer than this many days (`0` deletes all saved `.hlrec`).
        #[arg(long, default_value_t = 7)]
        keep_days: u64,
        /// Also delete `<dir>/.haltd/recordings/rolling/`.
        #[arg(long)]
        include_rolling: bool,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordEntry {
    id: String,
    label: String,
    kind: String,
    path: String,
    status: String,
    recovered: bool,
    span_secs: f64,
    samples: u64,
    bytes: u64,
    segments: usize,
    modified_unix_ms: u64,
}

/// Dispatch `haltd record <subcommand>`.
pub fn run_record(action: &RecordCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        RecordCommand::List { dir } => cmd_list(dir.as_deref(), json_out),
        RecordCommand::Save { dir, last, out } => {
            cmd_save(dir.as_deref(), last.as_deref(), out.as_deref(), json_out)
        }
        RecordCommand::Export {
            target,
            csv,
            dir,
            zoh,
            series,
            absolute_time,
        } => cmd_export(
            target,
            csv,
            dir.as_deref(),
            CsvOptions {
                zero_order_hold: *zoh,
                relative_time: !*absolute_time,
                session_origin_ns: 0,
            },
            series,
            json_out,
        ),
        RecordCommand::Prune {
            dir,
            keep_days,
            include_rolling,
        } => cmd_prune(dir.as_deref(), *keep_days, *include_rolling, json_out),
    }
}

fn resolve_workspace(dir: Option<&Path>) -> Result<PathBuf, CliError> {
    let base = match dir {
        Some(explicit) => {
            if explicit.join(".haltd").is_dir() {
                return Ok(explicit.to_path_buf());
            }
            explicit.to_path_buf()
        }
        None => std::env::current_dir()
            .map_err(|e| CliError::target(format!("cannot read cwd: {e}")))?,
    };
    Ok(find_haltd_workspace(&base).unwrap_or(base))
}

fn recordings_dirs(workspace: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let root = workspace.join(".haltd").join("recordings");
    let rolling = root.join("rolling");
    let saved = root.join("saved");
    (root, rolling, saved)
}

fn unix_ms_of(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_unix_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn samples_summary(samples: &BTreeMap<u32, Vec<(i64, f64)>>) -> (u64, Option<i64>, Option<i64>) {
    let mut total = 0u64;
    let mut t_min: Option<i64> = None;
    let mut t_max: Option<i64> = None;
    for series_samples in samples.values() {
        total = total.saturating_add(series_samples.len() as u64);
        if let Some(&(first, _)) = series_samples.first() {
            t_min = Some(t_min.map_or(first, |prev| prev.min(first)));
        }
        if let Some(&(last, _)) = series_samples.last() {
            t_max = Some(t_max.map_or(last, |prev| prev.max(last)));
        }
    }
    (total, t_min, t_max)
}

fn manifest_span_bounds(manifest: &RollingManifest) -> (Option<i64>, Option<i64>) {
    let mut lo: Option<i64> = None;
    let mut hi: Option<i64> = None;
    for seg in &manifest.segments {
        if let Some(t) = seg.t_min_ns {
            lo = Some(lo.map_or(t, |prev| prev.min(t)));
        }
        if let Some(t) = seg.t_max_ns {
            hi = Some(hi.map_or(t, |prev| prev.max(t)));
        }
    }
    (lo, hi)
}

fn span_secs_from(lo: Option<i64>, hi: Option<i64>) -> f64 {
    match (lo, hi) {
        (Some(a), Some(b)) if b > a => (b - a) as f64 / 1e9,
        _ => 0.0,
    }
}

fn rolling_has_artifacts(rolling_dir: &Path) -> bool {
    if !rolling_dir.is_dir() {
        return false;
    }
    if rolling_dir.join("manifest.json").is_file() {
        return true;
    }
    fs::read_dir(rolling_dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("hlrec"))
        })
    })
}

fn collect_rolling_entry(rolling_dir: &Path) -> Result<Option<RecordEntry>, CliError> {
    if !rolling_has_artifacts(rolling_dir) {
        return Ok(None);
    }
    let manifest = read_manifest(rolling_dir);
    let (rec, recov, _) = read_rolling_dir(rolling_dir, None, None).map_err(|e| {
        CliError::target(format!(
            "cannot read rolling directory {}: {e}",
            rolling_dir.display()
        ))
    })?;
    let (samples, t_min, t_max) = samples_summary(&rec.samples);
    let (lo, hi) = match (t_min, t_max) {
        (Some(a), Some(b)) => (Some(a), Some(b)),
        _ => manifest
            .as_ref()
            .map(manifest_span_bounds)
            .unwrap_or((None, None)),
    };

    let mut bytes = 0u64;
    let mut seg_files = 0usize;
    let mut modified_ms = fs::metadata(rolling_dir)
        .map(|m| unix_ms_of(&m))
        .unwrap_or(0);
    if let Ok(entries) = fs::read_dir(rolling_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = entry.metadata() {
                modified_ms = modified_ms.max(unix_ms_of(&meta));
                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("hlrec"))
                {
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
        .or_else(|| rec.meta.as_ref().map(|m| m.status.clone()))
        .unwrap_or_else(|| {
            if recov.recovered {
                "recovered".to_owned()
            } else {
                "unknown".to_owned()
            }
        });

    Ok(Some(RecordEntry {
        id: "rolling".to_owned(),
        label: "Rolling 5min Buffer".to_owned(),
        kind: "rolling".to_owned(),
        path: rolling_dir.display().to_string(),
        status,
        recovered: recov.recovered,
        span_secs: span_secs_from(lo, hi),
        samples,
        bytes,
        segments,
        modified_unix_ms: modified_ms,
    }))
}

fn collect_saved_entries(saved_dir: &Path) -> Result<Vec<RecordEntry>, CliError> {
    if !saved_dir.is_dir() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(saved_dir).map_err(|e| {
        CliError::target(format!(
            "cannot read saved directory {}: {e}",
            saved_dir.display()
        ))
    })?;
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_hlrec = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("hlrec"));
        if !path.is_file() || !is_hlrec {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let bytes = meta.len();
        let modified_ms = unix_ms_of(&meta);
        let name = entry.file_name().to_string_lossy().into_owned();
        let (rec, recov) = read_recording_tolerant(&path).map_err(|e| {
            CliError::target(format!("cannot read recording {}: {e}", path.display()))
        })?;
        let (samples, lo, hi) = samples_summary(&rec.samples);
        let status = if recov.recovered {
            "recovered".to_owned()
        } else {
            rec.meta
                .as_ref()
                .map(|m| m.status.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "saved".to_owned())
        };
        items.push(RecordEntry {
            id: name.clone(),
            label: name,
            kind: "saved".to_owned(),
            path: path.display().to_string(),
            status,
            recovered: recov.recovered,
            span_secs: span_secs_from(lo, hi),
            samples,
            bytes,
            segments: 1,
            modified_unix_ms: modified_ms,
        });
    }
    items.sort_by(|a, b| {
        b.modified_unix_ms
            .cmp(&a.modified_unix_ms)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(items)
}

fn cmd_list(dir: Option<&Path>, json_out: bool) -> Result<(), CliError> {
    let workspace = resolve_workspace(dir)?;
    let (recordings_dir, rolling_dir, saved_dir) = recordings_dirs(&workspace);
    let mut items = Vec::new();
    if let Some(rolling) = collect_rolling_entry(&rolling_dir)? {
        items.push(rolling);
    }
    items.extend(collect_saved_entries(&saved_dir)?);

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "dir": recordings_dir,
                "recordings": items,
            })
        );
        return Ok(());
    }

    if items.is_empty() {
        println!("No recordings found under {}", recordings_dir.display());
        return Ok(());
    }
    println!(
        "{:<28} {:<8} {:<13} {:>10} {:>9} {:>10}  PATH",
        "ID", "KIND", "STATUS", "SAMPLES", "SPAN(s)", "BYTES"
    );
    for item in &items {
        println!(
            "{:<28} {:<8} {:<13} {:>10} {:>9.2} {:>10}  {}",
            item.id, item.kind, item.status, item.samples, item.span_secs, item.bytes, item.path
        );
    }
    Ok(())
}

fn build_saved_meta(
    existing: Option<SessionMeta>,
    manifest: Option<&RollingManifest>,
    workspace: &Path,
) -> SessionMeta {
    let origin_unix_ns = manifest
        .and_then(|mf| mf.segments.first().map(|seg| seg.started_unix_ns))
        .unwrap_or_else(now_unix_ns);
    let mut meta = existing.unwrap_or(SessionMeta {
        version: 2,
        workspace: Some(workspace.display().to_string()),
        device: manifest.and_then(|mf| mf.device.clone()),
        elf: manifest.and_then(|mf| mf.elf.clone()),
        origin_unix_ns,
        rate_hz: None,
        segment_seq: 0,
        status: "saved".to_owned(),
    });
    if meta.status.is_empty() {
        meta.status = "saved".to_owned();
    }
    meta
}

fn default_saved_path(saved_dir: &Path) -> PathBuf {
    let stamp = now_unix_secs();
    let candidate = saved_dir.join(format!("rolling-{stamp}.hlrec"));
    if !candidate.exists() {
        return candidate;
    }
    for idx in 1..1000u32 {
        let next = saved_dir.join(format!("rolling-{stamp}-{idx}.hlrec"));
        if !next.exists() {
            return next;
        }
    }
    candidate
}

fn merge_recovery(a: RecoveryInfo, b: RecoveryInfo) -> RecoveryInfo {
    RecoveryInfo {
        recovered: a.recovered || b.recovered,
        dropped_tail_bytes: a.dropped_tail_bytes.saturating_add(b.dropped_tail_bytes),
    }
}

fn cmd_save(
    dir: Option<&Path>,
    last: Option<&str>,
    out: Option<&Path>,
    json_out: bool,
) -> Result<(), CliError> {
    let workspace = resolve_workspace(dir)?;
    let (_, rolling_dir, saved_dir) = recordings_dirs(&workspace);
    if !rolling_has_artifacts(&rolling_dir) {
        return Err(CliError::target(format!(
            "no rolling recording found under {}",
            rolling_dir.display()
        )));
    }

    let (mut rec, mut recov, manifest) = read_rolling_dir(&rolling_dir, None, None)
        .map_err(|e| CliError::target(format!("cannot read rolling buffer: {e}")))?;

    if let Some(raw_last) = last {
        let dur = parse_duration(raw_last)?;
        let window_ns = dur.as_nanos().min(i64::MAX as u128) as i64;
        let (_, _, t_max_all) = samples_summary(&rec.samples);
        let t0_abs = t_max_all.map(|hi| hi.saturating_sub(window_ns));
        let (sliced, slice_recov, _) = read_rolling_dir(&rolling_dir, t0_abs, None)
            .map_err(|e| CliError::target(format!("cannot slice rolling buffer: {e}")))?;
        rec = sliced;
        recov = merge_recovery(recov, slice_recov);
    }

    rec.meta = Some(build_saved_meta(
        rec.meta.take(),
        manifest.as_ref(),
        &workspace,
    ));

    let dest = match out {
        Some(p) => p.to_path_buf(),
        None => default_saved_path(&saved_dir),
    };
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                CliError::target(format!("cannot create {}: {e}", parent.display()))
            })?;
        }
    }

    let written_samples = write_recording_hlrec(&rec, &dest)
        .map_err(|e| CliError::target(format!("cannot write {}: {e}", dest.display())))?;
    let (sample_count, _, _) = samples_summary(&rec.samples);
    let samples = sample_count.max(written_samples);
    let bytes = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "path": dest,
                "samples": samples,
                "bytes": bytes,
                "recovered": recov.recovered,
            })
        );
    } else {
        println!(
            "Saved {samples} samples ({bytes} bytes) to {}",
            dest.display()
        );
    }
    Ok(())
}

fn ensure_parent(path: &Path) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                CliError::target(format!("cannot create {}: {e}", parent.display()))
            })?;
        }
    }
    Ok(())
}

fn export_rolling_to_csv(
    rolling_dir: &Path,
    csv: &Path,
    only_names: &[String],
    options: CsvOptions,
) -> Result<u64, CliError> {
    if !rolling_has_artifacts(rolling_dir) {
        return Err(CliError::target(format!(
            "no rolling recording found under {}",
            rolling_dir.display()
        )));
    }
    let (rec, _, _) = read_rolling_dir(rolling_dir, None, None)
        .map_err(|e| CliError::target(format!("cannot read rolling buffer: {e}")))?;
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
        .map_err(|e| CliError::target(format!("cannot export rolling CSV {}: {e}", csv.display())))
}

fn resolve_saved_path(saved_dir: &Path, target: &str) -> Option<PathBuf> {
    let direct_path = Path::new(target);
    if direct_path.is_file() {
        return Some(direct_path.to_path_buf());
    }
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

fn cmd_export(
    target: &str,
    csv: &Path,
    dir: Option<&Path>,
    options: CsvOptions,
    series: &[String],
    json_out: bool,
) -> Result<(), CliError> {
    let workspace = resolve_workspace(dir)?;
    let (_, rolling_dir, saved_dir) = recordings_dirs(&workspace);
    let filter = (!series.is_empty()).then_some(series);

    let (resolved_target, rows) = if target == "rolling" {
        let rows = export_rolling_to_csv(&rolling_dir, csv, series, options)?;
        (rolling_dir.display().to_string(), rows)
    } else if target == "latest" {
        let saved = collect_saved_entries(&saved_dir)?;
        if let Some(newest) = saved.first() {
            ensure_parent(csv)?;
            let src = Path::new(&newest.path);
            let rows = export_recording_csv(src, csv, filter, options)
                .map_err(|e| CliError::target(format!("cannot export {}: {e}", src.display())))?;
            (newest.path.clone(), rows)
        } else if rolling_has_artifacts(&rolling_dir) {
            let rows = export_rolling_to_csv(&rolling_dir, csv, series, options)?;
            (rolling_dir.display().to_string(), rows)
        } else {
            return Err(CliError::target(format!(
                "no saved or rolling recording found under {}",
                workspace.join(".haltd").join("recordings").display()
            )));
        }
    } else if let Some(src) = resolve_saved_path(&saved_dir, target) {
        ensure_parent(csv)?;
        let rows = export_recording_csv(&src, csv, filter, options)
            .map_err(|e| CliError::target(format!("cannot export {}: {e}", src.display())))?;
        (src.display().to_string(), rows)
    } else {
        return Err(CliError::usage(format!(
            "recording target `{target}` was not found"
        )));
    };

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "target": resolved_target,
                "csv": csv,
                "rows": rows,
            })
        );
    } else {
        println!(
            "Exported {rows} rows from {resolved_target} to {}",
            csv.display()
        );
    }
    Ok(())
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

fn cmd_prune(
    dir: Option<&Path>,
    keep_days: u64,
    include_rolling: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let workspace = resolve_workspace(dir)?;
    let (_, rolling_dir, saved_dir) = recordings_dirs(&workspace);
    let cutoff = if keep_days == 0 {
        None
    } else {
        SystemTime::now().checked_sub(Duration::from_secs(keep_days.saturating_mul(86_400)))
    };

    let mut deleted_count = 0usize;
    let mut freed_bytes = 0u64;
    let mut deleted_paths = Vec::new();

    if saved_dir.is_dir() {
        let entries = fs::read_dir(&saved_dir).map_err(|e| {
            CliError::target(format!(
                "cannot read saved directory {}: {e}",
                saved_dir.display()
            ))
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            let is_hlrec = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("hlrec"));
            if !path.is_file() || !is_hlrec {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let should_delete = match cutoff {
                None => true,
                Some(limit) => meta.modified().map(|m| m < limit).unwrap_or(false),
            };
            if should_delete {
                let len = meta.len();
                fs::remove_file(&path).map_err(|e| {
                    CliError::target(format!("cannot remove {}: {e}", path.display()))
                })?;
                deleted_count += 1;
                freed_bytes = freed_bytes.saturating_add(len);
                deleted_paths.push(path.display().to_string());
            }
        }
    }

    if include_rolling && rolling_dir.is_dir() {
        let (files, bytes) = dir_files_stats(&rolling_dir);
        fs::remove_dir_all(&rolling_dir).map_err(|e| {
            CliError::target(format!(
                "cannot remove rolling directory {}: {e}",
                rolling_dir.display()
            ))
        })?;
        deleted_count += files;
        freed_bytes = freed_bytes.saturating_add(bytes);
        deleted_paths.push(rolling_dir.display().to_string());
    }

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "deleted": deleted_count,
                "freedBytes": freed_bytes,
                "paths": deleted_paths,
            })
        );
    } else {
        println!("Pruned {deleted_count} item(s), freed {freed_bytes} bytes");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use tsdb::{RollingConfig, RollingRecorder};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "haltd-record-cmd-{}-{}-{label}",
                std::process::id(),
                now_unix_ns()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed_rolling_workspace(ws: &Path) {
        fs::create_dir_all(ws.join(".haltd")).unwrap();
        let rolling_dir = ws.join(".haltd").join("recordings").join("rolling");
        let tsdb = Arc::new(Tsdb::default());
        let spd = tsdb.create_series("g_spd".to_owned(), None, None);
        let rolling = RollingRecorder::start(
            tsdb.clone(),
            RollingConfig {
                flush_interval_ms: 20,
                sync_interval_ms: 40,
                session_meta: SessionMeta {
                    version: 2,
                    workspace: Some(ws.display().to_string()),
                    device: Some("STM32H723VG".to_owned()),
                    elf: None,
                    origin_unix_ns: now_unix_ns(),
                    rate_hz: Some(100),
                    segment_seq: 1,
                    status: "recording".to_owned(),
                },
                ..RollingConfig::with_dir(rolling_dir)
            },
        )
        .unwrap();
        spd.push(1_000_000_000, 12.5);
        spd.push(2_000_000_000, 24.5);
        spd.push(10_000_000_000, 36.5);
        thread::sleep(Duration::from_millis(80));
        rolling.flush_and_seal("sealed").unwrap();
    }

    #[test]
    fn list_save_export_and_prune_roundtrip() {
        let tmp = TempDir::new("roundtrip");
        let ws = tmp.0.as_path();
        seed_rolling_workspace(ws);

        // 1. list shows sealed rolling recording
        let (_, rolling_dir, saved_dir) = recordings_dirs(ws);
        let rolling_entry = collect_rolling_entry(&rolling_dir).unwrap().unwrap();
        assert_eq!(rolling_entry.id, "rolling");
        assert_eq!(rolling_entry.samples, 3);
        assert_eq!(rolling_entry.status, "sealed");

        // 2. save --last 3s keeps only the trailing 3s window (sample at t=10s)
        run_record(
            &RecordCommand::Save {
                dir: Some(ws.to_path_buf()),
                last: Some("3s".to_owned()),
                out: None,
            },
            false,
        )
        .unwrap();
        let saved = collect_saved_entries(&saved_dir).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].samples, 1);

        // 3. export rolling writes all 3 samples directly without creating temp hlrec files
        let rolling_csv = tmp.0.join("rolling.csv");
        run_record(
            &RecordCommand::Export {
                target: "rolling".to_owned(),
                csv: rolling_csv.clone(),
                dir: Some(ws.to_path_buf()),
                zoh: false,
                series: Vec::new(),
                absolute_time: false,
            },
            false,
        )
        .unwrap();
        let rolling_csv_text = fs::read_to_string(&rolling_csv).unwrap();
        assert_eq!(rolling_csv_text.lines().count(), 4);
        assert!(rolling_csv_text.contains("g_spd"));
        assert!(rolling_csv_text.contains("12.5"));
        assert!(rolling_csv_text.contains("36.5"));

        // 4. export latest exports the saved 1-sample snapshot
        let latest_csv = tmp.0.join("latest.csv");
        run_record(
            &RecordCommand::Export {
                target: "latest".to_owned(),
                csv: latest_csv.clone(),
                dir: Some(ws.to_path_buf()),
                zoh: false,
                series: vec!["g_spd".to_owned()],
                absolute_time: false,
            },
            false,
        )
        .unwrap();
        let latest_csv_text = fs::read_to_string(&latest_csv).unwrap();
        assert_eq!(latest_csv_text.lines().count(), 2);
        assert!(latest_csv_text.contains("36.5"));

        // 5. prune --keep-days 0 --include-rolling removes both saved and rolling
        run_record(
            &RecordCommand::Prune {
                dir: Some(ws.to_path_buf()),
                keep_days: 0,
                include_rolling: true,
            },
            false,
        )
        .unwrap();
        assert!(collect_saved_entries(&saved_dir).unwrap().is_empty());
        assert!(!rolling_dir.exists());
    }
}
