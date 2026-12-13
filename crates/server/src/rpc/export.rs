use std::path::PathBuf;

use serde_json::{json, Value};
use tsdb::{export_recording_csv, export_recording_csv_bytes, CsvOptions};

use super::{
    invalid, ok, series_ids, server_error, string_param, App, CsvExportRequest, RpcError, RpcResult,
};

fn default_output(extension: &str) -> Result<PathBuf, RpcError> {
    let directory = symbols::paths::cache_root()
        .ok_or_else(|| server_error("no cache directory: set HALTD_CACHE_DIR or give a path"))?
        .join("recordings");
    std::fs::create_dir_all(&directory).map_err(server_error)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    Ok(directory.join(format!("{stamp}.{extension}")))
}

impl App {
    fn csv_options(&self, req: &CsvExportRequest) -> CsvOptions {
        CsvOptions {
            zero_order_hold: req.zoh,
            relative_time: req.relative_time,
            session_origin_ns: self.origin_ns,
        }
    }

    fn resolve_hlrec_path(&self, given: Option<PathBuf>) -> Result<PathBuf, RpcError> {
        given
            .or_else(|| {
                self.last_recording
                    .lock()
                    .expect("last recording lock")
                    .clone()
            })
            .ok_or_else(|| server_error("no recording available to export"))
    }

    pub(crate) fn export_csv_bytes(
        &self,
        req: &CsvExportRequest,
    ) -> Result<(Vec<u8>, u64), RpcError> {
        if req.from_recording {
            let hlrec = self.resolve_hlrec_path(req.hlrec_path.clone())?;
            let options = CsvOptions {
                zero_order_hold: req.zoh,
                relative_time: req.relative_time,
                session_origin_ns: self.origin_ns,
            };
            return export_recording_csv_bytes(&hlrec, req.series_names.as_deref(), options)
                .map_err(server_error);
        }
        let (tsdb, origin_ns, _) = self.active_view();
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
            tsdb.list().into_iter().map(|s| s.id()).collect()
        } else {
            req.series_ids.clone()
        };
        tsdb.export_csv_bytes(&ids, t0, t1, options)
            .map_err(server_error)
    }

    pub(crate) fn read_recording_bytes(
        &self,
        given: Option<PathBuf>,
    ) -> Result<(PathBuf, Vec<u8>), RpcError> {
        let path = self.resolve_hlrec_path(given)?;
        let bytes = std::fs::read(&path).map_err(server_error)?;
        Ok((path, bytes))
    }

    pub(super) fn record_export(&self, params: &Value) -> RpcResult {
        if params["format"].as_str().unwrap_or("csv") != "csv" {
            return Err(invalid("only csv export is supported"));
        }
        let from_recording = params["fromRecording"].as_bool().unwrap_or(false);
        let ids = if from_recording && !params["seriesIds"].is_array() {
            Vec::new()
        } else {
            series_ids(params)?
        };
        let t0 = params["t0"].as_i64().unwrap_or(i64::MIN);
        let t1 = params["t1"].as_i64().unwrap_or(i64::MAX);
        let path = match params["path"].as_str() {
            Some(path) => PathBuf::from(path),
            None => default_output("csv")?,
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
            from_recording,
            hlrec_path: params["hlrecPath"].as_str().map(PathBuf::from),
            series_names,
        };
        let rows = if req.from_recording {
            let options = self.csv_options(&req);
            let hlrec = self.resolve_hlrec_path(req.hlrec_path)?;
            export_recording_csv(&hlrec, &path, req.series_names.as_deref(), options)
                .map_err(server_error)?
        } else {
            let (tsdb, origin_ns, _) = self.active_view();
            let options = CsvOptions {
                zero_order_hold: req.zoh,
                relative_time: req.relative_time,
                session_origin_ns: origin_ns,
            };
            let abs_t0 = if req.t0 == i64::MIN {
                i64::MIN
            } else {
                req.t0.saturating_add(origin_ns)
            };
            let abs_t1 = if req.t1 == i64::MAX {
                i64::MAX
            } else {
                req.t1.saturating_add(origin_ns)
            };
            let ids = if req.series_ids.is_empty() {
                tsdb.list().into_iter().map(|s| s.id()).collect()
            } else {
                req.series_ids
            };
            tsdb.export_csv_with(&ids, abs_t0, abs_t1, options, &path)
                .map_err(server_error)?
        };
        ok(json!({"path": path, "rows": rows}))
    }

    pub(super) fn record_save_hlrec(&self, params: &Value) -> RpcResult {
        let dest = PathBuf::from(string_param(params, "path")?);
        let src = self.resolve_hlrec_path(params["hlrecPath"].as_str().map(PathBuf::from))?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(server_error)?;
        }
        let bytes = std::fs::copy(&src, &dest).map_err(server_error)?;
        ok(json!({"path": dest, "bytes": bytes}))
    }
}
