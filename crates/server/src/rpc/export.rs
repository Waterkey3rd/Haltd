use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tsdb::{
    export_recording_csv, export_recording_csv_to, hlidx_path_for, read_manifest, write_view_csv,
    CsvOptions, ReplayStore, SegmentFile, SessionMeta, TimelineView,
};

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

/// Prepared CSV export job validated upfront so HTTP can return 400 before starting the stream.
pub(crate) enum PreparedCsvExport {
    Recording {
        path: PathBuf,
        series_names: Option<Vec<String>>,
        options: CsvOptions,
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
            Self::Recording {
                path,
                series_names,
                options,
            } => export_recording_csv_to(&path, series_names.as_deref(), options, out),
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

    pub(crate) fn prepare_csv_export(
        &self,
        req: &CsvExportRequest,
    ) -> Result<PreparedCsvExport, RpcError> {
        if req.from_recording {
            let path = self.resolve_hlrec_path(req.hlrec_path.clone())?;
            if !path.exists() {
                return Err(server_error(format!(
                    "recording not found: {}",
                    path.display()
                )));
            }
            return Ok(PreparedCsvExport::Recording {
                path,
                series_names: req.series_names.clone(),
                options: self.csv_options(req),
            });
        }
        let (view, origin_ns, _) = self.active_view();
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

    /// Resolve a recording target to a readable `.hlrec` file path for streaming download.
    /// For a multi-segment directory, returns the directory path itself so HTTP can stream it cleanly.
    pub(crate) fn resolve_download_recording(
        &self,
        given: Option<PathBuf>,
    ) -> Result<PathBuf, RpcError> {
        let path = self.resolve_hlrec_path(given)?;
        if path.is_file() {
            return Ok(path);
        }
        if path.is_dir() {
            if let Some(mf) = read_manifest(&path) {
                if mf.segments.len() == 1 {
                    let single = path.join(&mf.segments[0].file);
                    if single.is_file() {
                        return Ok(single);
                    }
                }
            }
            return Ok(path);
        }
        Err(server_error(format!(
            "recording not found: {}",
            path.display()
        )))
    }

    #[cfg(test)]
    pub(crate) fn export_csv_bytes(
        &self,
        req: &CsvExportRequest,
    ) -> Result<(Vec<u8>, u64), RpcError> {
        let job = self.prepare_csv_export(req)?;
        let mut out = Vec::new();
        let rows = job.write_to(&mut out).map_err(server_error)?;
        Ok((out, rows))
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
            let job = self.prepare_csv_export(&req)?;
            let out = BufWriter::new(File::create(&path).map_err(server_error)?);
            job.write_to(out).map_err(server_error)?
        };
        ok(json!({"path": path, "rows": rows}))
    }

    pub(super) fn record_save_hlrec(&self, params: &Value) -> RpcResult {
        let dest = PathBuf::from(string_param(params, "path")?);
        let src = self.resolve_hlrec_path(params["hlrecPath"].as_str().map(PathBuf::from))?;
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(server_error)?;
        }
        let bytes = if src.is_file() {
            let n = std::fs::copy(&src, &dest).map_err(server_error)?;
            let src_idx = hlidx_path_for(&src);
            if src_idx.is_file() {
                let _ = std::fs::copy(&src_idx, hlidx_path_for(&dest));
            }
            n
        } else {
            merge_recording_dir_to_single_file(&src, &dest).map_err(server_error)?
        };
        ok(json!({"path": dest, "bytes": bytes}))
    }
}

/// Stream a multi-segment recording directory into a standalone v2 `.hlrec` file with bounded RAM.
pub(crate) fn merge_recording_dir_to_single_file(src_dir: &Path, dest: &Path) -> io::Result<u64> {
    let store = ReplayStore::open(src_dir)?;
    let meta = store
        .session_meta()
        .cloned()
        .unwrap_or_else(|| SessionMeta {
            version: 2,
            status: "saved".to_owned(),
            ..SessionMeta::default()
        });
    let series_metas: Vec<_> = store.list_series().into_iter().map(|s| s.meta()).collect();
    let mut seg = SegmentFile::create_standalone(dest.to_path_buf(), &meta, &series_metas)?;
    for src in store.list_series() {
        let id = src.id();
        let mut cursor = 0u64;
        loop {
            let (chunk, next) = src.read_range_chunk(i64::MIN, i64::MAX, cursor, 8192)?;
            if chunk.is_empty() {
                break;
            }
            cursor = next;
            let times: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
            let values: Vec<f64> = chunk.iter().map(|(_, v)| *v).collect();
            seg.write_samples(id, &times, &values)?;
        }
    }
    for ev in store.events_in(i64::MIN, i64::MAX) {
        seg.write_event(&ev)?;
    }
    let (sealed, _) = seg.seal("saved")?;
    Ok(sealed.bytes)
}
