use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

use haltd_run::{export_run_to_writer, resolve_run_dir, RunExportOptions};
use serde_json::{json, Value};
use tsdb::{write_view_csv, CsvOptions, TimelineView};

use super::{invalid, ok, series_ids, server_error, App, CsvExportRequest, RpcError, RpcResult};

fn default_output(cache_dir: &std::path::Path, extension: &str) -> Result<PathBuf, RpcError> {
    let directory = cache_dir.join("exports");
    std::fs::create_dir_all(&directory).map_err(server_error)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    Ok(directory.join(format!("{stamp}.{extension}")))
}

/// Prepared CSV export job validated upfront so HTTP can return 400 before starting the stream.
pub(crate) enum PreparedCsvExport {
    Run {
        path: PathBuf,
        series_names: Vec<String>,
        zoh: bool,
        relative_time: bool,
    },
    View {
        view: std::sync::Arc<dyn TimelineView>,
        ids: Vec<u32>,
        t0: i64,
        t1: i64,
        options: CsvOptions,
    },
}

impl PreparedCsvExport {
    pub(crate) fn write_to(self, out: impl Write) -> io::Result<u64> {
        match self {
            Self::Run {
                path,
                series_names,
                zoh,
                relative_time,
            } => export_run_to_writer(
                &path,
                &RunExportOptions {
                    series: &series_names,
                    zoh,
                    relative_time,
                    jsonl: false,
                },
                out,
            ),
            Self::View {
                view,
                ids,
                t0,
                t1,
                options,
            } => write_view_csv(view.as_ref(), &ids, t0, t1, options, out),
        }
    }
}

impl App {
    pub(crate) fn prepare_csv_export(
        &self,
        req: &CsvExportRequest,
    ) -> Result<PreparedCsvExport, RpcError> {
        if let Some(ref raw_path) = req.run_dir {
            let run_dir = resolve_run_dir(raw_path).ok_or_else(|| {
                server_error(format!("HLREC v3 Run not found at {}", raw_path.display()))
            })?;
            return Ok(PreparedCsvExport::Run {
                path: run_dir,
                series_names: req.series_names.clone().unwrap_or_default(),
                zoh: req.zoh,
                relative_time: req.relative_time,
            });
        }
        let (view, origin_ns) = self.live_view();
        let options = CsvOptions {
            zero_order_hold: req.zoh,
            relative_time: req.relative_time,
            session_origin_ns: origin_ns,
        };
        let t0 = if req.t0 == i64::MIN {
            i64::MIN
        } else {
            req.t0.saturating_add(origin_ns)
        };
        let t1 = if req.t1 == i64::MAX {
            i64::MAX
        } else {
            req.t1.saturating_add(origin_ns)
        };
        let ids = if req.series_ids.is_empty() {
            view.list_series().into_iter().map(|s| s.id()).collect()
        } else {
            req.series_ids.clone()
        };
        Ok(PreparedCsvExport::View {
            view,
            ids,
            t0,
            t1,
            options,
        })
    }

    pub(super) fn record_export(&self, params: &Value) -> RpcResult {
        if params["format"].as_str().unwrap_or("csv") != "csv" {
            return Err(invalid("only csv export is supported"));
        }
        let run_dir = params["runDir"]
            .as_str()
            .or_else(|| params["hlrecPath"].as_str())
            .map(PathBuf::from);
        let ids = if run_dir.is_some() && !params["seriesIds"].is_array() {
            Vec::new()
        } else {
            series_ids(params)?
        };
        let t0 = params["t0"].as_i64().unwrap_or(i64::MIN);
        let t1 = params["t1"].as_i64().unwrap_or(i64::MAX);
        let path = match params["path"].as_str() {
            Some(path) => PathBuf::from(path),
            None => default_output(&self.preview.profile().cache_dir, "csv")?,
        };
        let series_names = params["seriesNames"].as_array().map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        });
        let req = CsvExportRequest {
            series_ids: ids,
            t0,
            t1,
            zoh: params["zoh"].as_bool().unwrap_or(false),
            relative_time: params["relativeTime"].as_bool().unwrap_or(true),
            run_dir,
            series_names,
        };
        let job = self.prepare_csv_export(&req)?;
        let out = BufWriter::new(File::create(&path).map_err(server_error)?);
        let rows = job.write_to(out).map_err(server_error)?;
        ok(json!({"path": path, "rows": rows}))
    }
}
