use haltd_run::{OpenedRun, SampleValue};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::json;
use tsdb::{export_recording_csv, CsvOptions};

use crate::capture::ensure_parent_dir;
use crate::cli_error::CliError;

/// Resolve an HLREC v3 Run directory, accepting either the Run directory itself
/// or a capture root containing a single child Run directory.
pub(crate) fn resolve_v3_run_dir(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    if path.join("run_manifest.json").is_file() {
        return Some(path.to_path_buf());
    }
    let entries: Vec<PathBuf> = std::fs::read_dir(path)
        .ok()?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();
    if entries.iter().any(|p| {
        p.is_file()
            && p.extension().and_then(|e| e.to_str()) == Some("hlrec")
            && std::fs::read(p)
                .map(|b| b.starts_with(b"HLREC\x003\n"))
                .unwrap_or(false)
    }) {
        return Some(path.to_path_buf());
    }
    let mut child_runs = entries
        .into_iter()
        .filter(|p| p.is_dir() && p.join("run_manifest.json").is_file());
    let first = child_runs.next()?;
    if child_runs.next().is_none() {
        Some(first)
    } else {
        None
    }
}

pub fn run_export(
    hlrec: &Path,
    csv: &Path,
    zoh: bool,
    series: &[String],
    absolute_time: bool,
    json_out: bool,
) -> Result<(), CliError> {
    if !hlrec.exists() {
        return Err(CliError::usage(format!(
            "{} does not exist",
            hlrec.display()
        )));
    }
    ensure_parent_dir(csv)?;
    let filter = (!series.is_empty()).then_some(series);
    let rows = if let Some(run_dir) = resolve_v3_run_dir(hlrec) {
        export_run(&run_dir, csv, series, zoh, absolute_time, false)?
    } else {
        export_recording_csv(
            hlrec,
            csv,
            filter,
            CsvOptions {
                zero_order_hold: zoh,
                relative_time: !absolute_time,
                session_origin_ns: 0,
            },
        )
        .map_err(|e| CliError::target(format!("cannot export {}: {e}", hlrec.display())))?
    };

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "hlrec": hlrec,
                "csv": csv,
                "rows": rows,
            })
        );
    } else {
        println!("Exported {rows} rows to {}", csv.display());
    }
    Ok(())
}

/// Read a sealed Run without reusing the live ring or assuming a common rate.
/// Sort references, not cloned batches. Hold only past values within a continuous Run.
pub(crate) fn export_run(
    dir: &Path,
    dest: &Path,
    selected: &[String],
    zoh: bool,
    absolute: bool,
    jsonl: bool,
) -> anyhow::Result<u64> {
    let run = OpenedRun::open(dir)?;
    let sources: Vec<_> = run
        .sources()
        .iter()
        .filter(|s| selected.is_empty() || selected.contains(&s.name))
        .collect();
    if sources.is_empty() {
        anyhow::bail!("no matching Run sources");
    }
    let mut points = Vec::new();
    for batch in run.iter_batches() {
        if let Some(col) = sources.iter().position(|s| s.id == batch.source_id) {
            points.extend(batch.samples.iter().map(|p| (col, p)));
        }
    }
    points.sort_unstable_by_key(|(col, p)| (p.host_capture_ns, *col, p.source_seq));
    let origin = if absolute {
        0
    } else {
        points.first().map_or(0, |(_, p)| p.host_capture_ns)
    };
    let mut out = BufWriter::new(File::create(dest)?);
    if !jsonl {
        write!(out, "t_s")?;
        for s in &sources {
            write!(out, ",{}", s.name.replace(',', ";"))?;
        }
        writeln!(out)?;
    }
    let mut values = vec![None; sources.len()];
    let mut rows = 0;
    let mut points = points.into_iter().peekable();
    let mut edges = run
        .boundaries()
        .into_iter()
        .filter(|e| e.kind.breaks_continuity())
        .map(|e| e.host_time_ns)
        .collect::<Vec<_>>();
    edges.sort_unstable();
    let mut edges = edges.into_iter().peekable();
    while let Some((_, point)) = points.peek() {
        let t = point.host_capture_ns;
        let seconds = t.saturating_sub(origin) as f64 / 1e9;
        if !zoh {
            values.fill(None);
        }
        while edges.next_if(|edge| *edge <= t).is_some() {
            values.fill(None);
        }
        while let Some((col, p)) = points.next_if(|(_, p)| p.host_capture_ns == t) {
            values[col] = match p.value {
                SampleValue::Value(v) => Some(v),
                _ => None,
            };
            if jsonl {
                writeln!(
                    out,
                    "{}",
                    json!({"t_s":seconds,"series":sources[col].name,"value":values[col]})
                )?;
                rows += 1;
            }
        }
        if !jsonl {
            write!(out, "{seconds:.9}")?;
            for value in &values {
                write!(out, ",")?;
                if let Some(v) = value {
                    write!(out, "{v}")?;
                }
            }
            writeln!(out)?;
            rows += 1;
        }
    }
    out.flush()?;
    Ok(rows)
}
