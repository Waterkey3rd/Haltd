//! CLI subcommands for managing rolling and saved recordings (`haltd record`).

use std::path::{Path, PathBuf};

use clap::Subcommand;
use engine::project::find_haltd_workspace;
use serde_json::json;
use tsdb::{CsvOptions, RecordingStore, SessionMeta};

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

fn resolve_store(dir: Option<&Path>) -> Result<(PathBuf, RecordingStore), CliError> {
    let base = match dir {
        Some(explicit) => {
            if explicit.join(".haltd").is_dir() {
                return Ok((
                    explicit.to_path_buf(),
                    RecordingStore::for_workspace(explicit),
                ));
            }
            explicit.to_path_buf()
        }
        None => std::env::current_dir()
            .map_err(|e| CliError::target(format!("cannot read cwd: {e}")))?,
    };
    let ws = find_haltd_workspace(&base).unwrap_or(base);
    Ok((ws.clone(), RecordingStore::for_workspace(&ws)))
}

fn cmd_list(dir: Option<&Path>, json_out: bool) -> Result<(), CliError> {
    let (_, store) = resolve_store(dir)?;
    let items = store
        .list_all()
        .map_err(|e| CliError::target(format!("cannot list recordings: {e}")))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "dir": store.root(),
                "recordings": items,
            })
        );
        return Ok(());
    }

    if items.is_empty() {
        println!("No recordings found under {}", store.root().display());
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

fn cmd_save(
    dir: Option<&Path>,
    last: Option<&str>,
    out: Option<&Path>,
    json_out: bool,
) -> Result<(), CliError> {
    let (workspace, store) = resolve_store(dir)?;
    let last_ns = match last {
        Some(raw) => Some(parse_duration(raw)?.as_nanos().min(i64::MAX as u128) as i64),
        None => None,
    };
    let fallback_meta = SessionMeta {
        version: 2,
        workspace: Some(workspace.display().to_string()),
        status: "saved".to_owned(),
        ..SessionMeta::default()
    };
    let saved = store
        .save_rolling(None, None, last_ns, out, Some(fallback_meta))
        .map_err(|e| CliError::target(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "path": saved.path,
                "samples": saved.samples,
                "bytes": saved.bytes,
                "recovered": saved.recovered,
            })
        );
    } else {
        println!(
            "Saved {} samples ({} bytes) to {}",
            saved.samples,
            saved.bytes,
            saved.path.display()
        );
    }
    Ok(())
}

fn cmd_export(
    target: &str,
    csv: &Path,
    dir: Option<&Path>,
    options: CsvOptions,
    series: &[String],
    json_out: bool,
) -> Result<(), CliError> {
    let (_, store) = resolve_store(dir)?;
    let (resolved_target, rows) = store
        .export_target_csv(target, csv, series, options)
        .map_err(|e| CliError::target(e.to_string()))?;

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
            "Exported {rows} rows from {} to {}",
            resolved_target.display(),
            csv.display()
        );
    }
    Ok(())
}

fn cmd_prune(
    dir: Option<&Path>,
    keep_days: u64,
    include_rolling: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let (_, store) = resolve_store(dir)?;
    let summary = store
        .prune(keep_days, include_rolling)
        .map_err(|e| CliError::target(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "deleted": summary.deleted,
                "freedBytes": summary.freed_bytes,
                "paths": summary.paths,
            })
        );
    } else {
        println!(
            "Pruned {} item(s), freed {} bytes",
            summary.deleted, summary.freed_bytes
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tsdb::{RollingConfig, RollingRecorder, Tsdb};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let now_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!(
                "haltd-record-cmd-{}-{}-{label}",
                std::process::id(),
                now_ns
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
                    origin_unix_ns: 1_000_000_000,
                    rate_hz: Some(100),
                    segment_seq: 1,
                    status: "recording".to_owned(),
                },
                ..RollingConfig::with_dir(RecordingStore::for_workspace(ws).rolling_dir())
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

        let store = RecordingStore::for_workspace(ws);
        // 1. list shows sealed rolling recording
        let rolling_entry = store.rolling_entry().unwrap().unwrap();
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
        let saved = store.list_saved().unwrap();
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
        assert!(store.list_saved().unwrap().is_empty());
        assert!(!store.rolling_dir().exists());
    }
}
