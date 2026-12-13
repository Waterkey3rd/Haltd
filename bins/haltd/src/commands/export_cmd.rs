use std::path::Path;

use serde_json::json;
use tsdb::{export_recording_csv, CsvOptions};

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
    if !hlrec.is_file() {
        return Err(CliError::usage(format!(
            "{} is not a file",
            hlrec.display()
        )));
    }
    ensure_parent_dir(csv)?;
    let filter = (!series.is_empty()).then_some(series);
    let rows = export_recording_csv(
        hlrec,
        csv,
        filter,
        CsvOptions {
            zero_order_hold: zoh,
            relative_time: !absolute_time,
            session_origin_ns: 0,
        },
    )
    .map_err(|e| CliError::target(format!("cannot export {}: {e}", hlrec.display())))?;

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
