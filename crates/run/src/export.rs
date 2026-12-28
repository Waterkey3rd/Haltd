//! Offline CSV / JSONL export for sealed HLREC v3 Runs (shared SSOT for CLI and server).

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::format::{HLREC_MAGIC_V3, MANIFEST_FILE};
use crate::reopen::OpenedRun;
use crate::types::SampleValue;

/// Options controlling HLREC v3 Run export to CSV or JSONL.
#[derive(Clone, Debug)]
pub struct RunExportOptions<'a> {
    pub series: &'a [String],
    pub zoh: bool,
    pub relative_time: bool,
    pub jsonl: bool,
}

impl Default for RunExportOptions<'_> {
    fn default() -> Self {
        Self {
            series: &[],
            zoh: false,
            relative_time: true,
            jsonl: false,
        }
    }
}

/// Resolve an HLREC v3 Run directory, accepting either the Run directory itself
/// or a capture root containing a single child Run directory.
pub fn resolve_run_dir(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    if path.join(MANIFEST_FILE).is_file() {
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
                .map(|b| b.starts_with(HLREC_MAGIC_V3))
                .unwrap_or(false)
    }) {
        return Some(path.to_path_buf());
    }
    let mut child_runs = entries
        .into_iter()
        .filter(|p| p.is_dir() && p.join(MANIFEST_FILE).is_file());
    let first = child_runs.next()?;
    child_runs.next().is_none().then_some(first)
}

/// Stream a sealed HLREC v3 Run to CSV or JSONL without cloning sample batches.
/// Holds only past values within continuous regions (clears ZOH across continuity breaks).
pub fn export_run_to_writer(
    dir: &Path,
    opts: &RunExportOptions<'_>,
    mut out: impl Write,
) -> io::Result<u64> {
    let resolved = resolve_run_dir(dir).unwrap_or_else(|| dir.to_path_buf());
    let run = OpenedRun::open(&resolved).map_err(|e| io::Error::other(e.to_string()))?;
    let sources: Vec<_> = run
        .sources()
        .iter()
        .filter(|s| opts.series.is_empty() || opts.series.contains(&s.name))
        .collect();
    if sources.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no matching Run sources",
        ));
    }
    let mut points = Vec::new();
    for batch in run.iter_batches() {
        if let Some(col) = sources.iter().position(|s| s.id == batch.source_id) {
            points.extend(batch.samples.iter().map(|p| (col, p)));
        }
    }
    points.sort_unstable_by_key(|(col, p)| (p.host_capture_ns, *col, p.source_seq));
    let origin = if opts.relative_time {
        points.first().map_or(0, |(_, p)| p.host_capture_ns)
    } else {
        0
    };
    if !opts.jsonl {
        write!(out, "t_s")?;
        for s in &sources {
            write!(out, ",{}", s.name.replace(',', ";"))?;
        }
        writeln!(out)?;
    }
    let mut values = vec![None; sources.len()];
    let mut rows = 0u64;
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
        if !opts.zoh {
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
            if opts.jsonl {
                writeln!(
                    out,
                    "{}",
                    json!({"t_s": seconds, "series": sources[col].name, "value": values[col]})
                )?;
                rows += 1;
            }
        }
        if !opts.jsonl {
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
