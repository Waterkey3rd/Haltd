use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use haltd_run::{export_run_to_writer, resolve_run_dir, RunExportOptions};
use serde_json::json;

use crate::capture::ensure_parent_dir;
use crate::cli_error::CliError;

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
    let run_dir = resolve_run_dir(hlrec).ok_or_else(|| {
        CliError::target(format!(
            "{} is not an HLREC v3 Run directory",
            hlrec.display()
        ))
    })?;
    ensure_parent_dir(csv)?;
    let rows = export_run(&run_dir, csv, series, zoh, absolute_time, false)
        .map_err(|e| CliError::target(format!("cannot export {}: {e}", run_dir.display())))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "hlrec": run_dir,
                "csv": csv,
                "rows": rows,
            })
        );
    } else {
        println!("Exported {rows} rows to {}", csv.display());
    }
    Ok(())
}

pub(crate) fn export_run(
    dir: &Path,
    dest: &Path,
    selected: &[String],
    zoh: bool,
    absolute: bool,
    jsonl: bool,
) -> anyhow::Result<u64> {
    let out = BufWriter::new(File::create(dest)?);
    let rows = export_run_to_writer(
        dir,
        &RunExportOptions {
            series: selected,
            zoh,
            relative_time: !absolute,
            jsonl,
        },
        out,
    )?;
    Ok(rows)
}
