//! JSON-RPC methods of the data channel (DESIGN §6.2).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use base64::Engine as _;
use haltd_protocol::wire::{
    KIND_QUERY, KIND_QUERY_RAW, KIND_QUERY_UNCHANGED, WIRE_VERSION as VERSION,
};
use haltd_protocol::{
    DeviceCatalogEntry, PathsInfo, RecordingStateNotification, SymbolCompleteItem,
    SymbolResolveReply,
};
use rtt::Rtt;
use sampler::{BatchSignal, Mode, Sampler};
use serde_json::{json, Value};
use symbols::{LoadOptions, SymbolDb, SymbolError};
use tokio::sync::{broadcast, Notify};
use tsdb::{
    export_recording_csv, export_recording_csv_bytes, CsvOptions, RawWindow, Recorder, Tsdb,
};
use visualizer::Visualizers;

use crate::control::{Control, ControlBus};
use crate::diagnose::Diagnostic;
use crate::presets::{self, TimelinePreset};
use crate::ws::Subscriptions;

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const SERVER_ERROR: i64 = -32000;
const MAX_COLUMNS: usize = 8192;
const MAX_RAW_POINTS: usize = 24_000;

#[derive(Debug)]
pub(crate) enum Reply {
    Json(Value),
    Binary(Vec<u8>),
}

pub(crate) struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Box<Diagnostic>>,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: String, data: Option<Diagnostic>) -> Self {
        Self {
            code,
            message,
            data: data.map(Box::new),
        }
    }

    pub(crate) fn from_diagnostic(diag: Diagnostic) -> Self {
        let message = diag.message.clone();
        Self::new(SERVER_ERROR, message, Some(diag))
    }

    pub(crate) fn method_not_found(message: String) -> Self {
        Self::new(METHOD_NOT_FOUND, message, None)
    }
}

type RpcResult = Result<Reply, RpcError>;

fn server_error(message: impl std::fmt::Display) -> RpcError {
    RpcError::from_diagnostic(Diagnostic::from_message(&message.to_string()))
}

fn invalid(message: &str) -> RpcError {
    RpcError::new(
        INVALID_PARAMS,
        message.to_owned(),
        Some(Diagnostic::from_message(message)),
    )
}

fn ok(value: Value) -> RpcResult {
    Ok(Reply::Json(value))
}

fn string_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    params[name]
        .as_str()
        .ok_or_else(|| invalid(&format!("{name} must be a string")))
}

fn u32_param(params: &Value, name: &str) -> Result<u32, RpcError> {
    params[name]
        .as_u64()
        .map(|value| value as u32)
        .ok_or_else(|| invalid(&format!("{name} must be a number")))
}

fn i64_param(params: &Value, name: &str) -> Result<i64, RpcError> {
    params[name]
        .as_i64()
        .or_else(|| params[name].as_f64().map(|value| value as i64))
        .ok_or_else(|| invalid(&format!("{name} must be a number")))
}

fn series_ids(params: &Value) -> Result<Vec<u32>, RpcError> {
    params["seriesIds"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_u64().map(|id| id as u32))
                .collect()
        })
        .ok_or_else(|| invalid("seriesIds must be an array"))
}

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

const SYMBOL_CACHE_CAPACITY: usize = 4;

struct CachedSymbolDb {
    path: PathBuf,
    mtime: Option<SystemTime>,
    len: u64,
    db: Arc<SymbolDb>,
}

pub struct App {
    sampler: Arc<Sampler>,
    rtt: Arc<Rtt>,
    control: Arc<ControlBus>,
    recorder: Mutex<Option<Recorder>>,
    last_recording: Mutex<Option<PathBuf>>,
    symbol_cache: Mutex<Vec<CachedSymbolDb>>,
    origin_ns: i64,
    clients: Arc<AtomicUsize>,
    change_notify: Arc<Notify>,
    record_events: broadcast::Sender<RecordingStateNotification>,
}

pub(crate) struct CsvExportRequest {
    pub series_ids: Vec<u32>,
    pub t0: i64,
    pub t1: i64,
    pub zoh: bool,
    pub relative_time: bool,
    pub from_recording: bool,
    pub hlrec_path: Option<PathBuf>,
    pub series_names: Option<Vec<String>>,
}

/// Counts a connected data client for as long as it lives.
pub(crate) struct ClientGuard(Arc<AtomicUsize>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn revision_tag(tsdb: &Tsdb) -> u32 {
    let rev = tsdb.revision() as u32;
    if rev == 0 {
        1
    } else {
        rev
    }
}

fn encode_unchanged_frame(tsdb: &Tsdb, request: u32) -> Vec<u8> {
    let mut frame = Vec::with_capacity(16);
    frame.extend_from_slice(&[KIND_QUERY_UNCHANGED, VERSION, 0, 0]);
    frame.extend_from_slice(&request.to_le_bytes());
    frame.extend_from_slice(&revision_tag(tsdb).to_le_bytes());
    frame.extend_from_slice(&0u32.to_le_bytes());
    frame
}

fn encode_raw_query_frame(
    tsdb: &Tsdb,
    origin_ns: i64,
    request: u32,
    ids: &[u32],
    t0: i64,
    t1: i64,
    max_raw_points: usize,
) -> Option<Vec<u8>> {
    let cap = max_raw_points.min(MAX_RAW_POINTS);
    if cap == 0 {
        return None;
    }
    let (start, end) = (t0 + origin_ns, t1 + origin_ns);
    let mut windows: Vec<Option<RawWindow>> = Vec::with_capacity(ids.len());
    for &id in ids {
        match tsdb.get(id) {
            Some(series) => {
                let win = series.raw_window(start, end, cap)?;
                windows.push(Some(win));
            }
            None => windows.push(None),
        }
    }
    let shared_t: Option<&[i64]> = windows
        .iter()
        .flatten()
        .find(|w| !w.t.is_empty())
        .map(|w| w.t.as_slice());
    if let Some(ref_t) = shared_t {
        for win in windows.iter().flatten() {
            if !win.t.is_empty() && win.t.as_slice() != ref_t {
                return None;
            }
        }
    }
    let n = shared_t.map_or(0, |t| t.len());
    let non_empty_count = windows
        .iter()
        .filter(|w| w.as_ref().is_some_and(|raw| !raw.v.is_empty()))
        .count();
    let mut frame = Vec::with_capacity(32 + n * 8 + ids.len() * 8 + non_empty_count * n * 8);
    frame.extend_from_slice(&[KIND_QUERY_RAW, VERSION]);
    frame.extend_from_slice(&(ids.len() as u16).to_le_bytes());
    frame.extend_from_slice(&request.to_le_bytes());
    frame.extend_from_slice(&(n as u32).to_le_bytes());
    frame.extend_from_slice(&revision_tag(tsdb).to_le_bytes());
    frame.extend_from_slice(&t0.to_le_bytes());
    frame.extend_from_slice(&t1.to_le_bytes());
    if let Some(ts) = shared_t {
        for &t in ts {
            let sec = (t - origin_ns) as f64 / 1e9;
            frame.extend_from_slice(&sec.to_le_bytes());
        }
    }
    for (&id, win_opt) in ids.iter().zip(&windows) {
        let vals = win_opt.as_ref().map(|w| w.v.as_slice()).unwrap_or(&[]);
        let has_data = u32::from(!vals.is_empty());
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&has_data.to_le_bytes());
        for &v in vals {
            frame.extend_from_slice(&v.to_le_bytes());
        }
    }
    Some(frame)
}

fn encode_query_frame(
    tsdb: &Tsdb,
    origin_ns: i64,
    request: u32,
    ids: &[u32],
    t0: i64,
    t1: i64,
    width: usize,
) -> Vec<u8> {
    let (start, end) = (t0 + origin_ns, t1 + origin_ns);
    let (mut min, mut max) = (vec![0.0f64; width], vec![0.0f64; width]);
    let mut frame = Vec::with_capacity(32 + ids.len() * (8 + width * 16));
    frame.extend_from_slice(&[KIND_QUERY, VERSION]);
    frame.extend_from_slice(&(ids.len() as u16).to_le_bytes());
    frame.extend_from_slice(&request.to_le_bytes());
    frame.extend_from_slice(&(width as u32).to_le_bytes());
    frame.extend_from_slice(&revision_tag(tsdb).to_le_bytes());
    frame.extend_from_slice(&t0.to_le_bytes());
    frame.extend_from_slice(&t1.to_le_bytes());
    for &id in ids {
        match tsdb.get(id) {
            Some(series) => series.columns(start, end, &mut min, &mut max),
            None => {
                min.fill(f64::NAN);
                max.fill(f64::NAN);
            }
        }
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&0u32.to_le_bytes());
        for value in &min {
            frame.extend_from_slice(&value.to_le_bytes());
        }
        for value in &max {
            frame.extend_from_slice(&value.to_le_bytes());
        }
    }
    frame
}

impl App {
    pub fn new(sampler: Arc<Sampler>, rtt: Arc<Rtt>, control: Arc<ControlBus>) -> Arc<Self> {
        let origin_ns = sampler.tsdb().now_ns();
        let change_notify = Arc::new(Notify::new());
        let notify = Arc::clone(&change_notify);
        sampler.tsdb().on_change(Arc::new(move || {
            notify.notify_waiters();
        }));
        let (record_events, _) = broadcast::channel(16);
        Arc::new(Self {
            sampler,
            rtt,
            control,
            recorder: Mutex::new(None),
            last_recording: Mutex::new(None),
            symbol_cache: Mutex::new(Vec::new()),
            origin_ns,
            clients: Arc::default(),
            change_notify,
            record_events,
        })
    }

    pub(crate) fn subscribe_record_events(
        &self,
    ) -> broadcast::Receiver<RecordingStateNotification> {
        self.record_events.subscribe()
    }

    pub(crate) fn recording_state(&self) -> RecordingStateNotification {
        let rec_guard = self.recorder.lock().expect("recorder lock");
        let last_recording_path = self
            .last_recording
            .lock()
            .expect("last recording lock")
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        match rec_guard.as_ref() {
            Some(recorder) => {
                let stats = recorder.stats();
                RecordingStateNotification {
                    active: true,
                    path: Some(recorder.path().to_string_lossy().into_owned()),
                    started_ns: Some(recorder.started_ns() - self.origin_ns),
                    samples: stats.samples,
                    dropped: stats.dropped,
                    last_recording_path,
                }
            }
            None => RecordingStateNotification {
                active: false,
                path: None,
                started_ns: None,
                samples: 0,
                dropped: 0,
                last_recording_path,
            },
        }
    }

    fn resolve_workspace(&self, params: &Value) -> Option<PathBuf> {
        params["workspace"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.sampler.workspace())
    }

    fn load_or_cached_db(&self, elf: &Path) -> Result<(PathBuf, Arc<SymbolDb>), RpcError> {
        let canon = std::fs::canonicalize(elf).unwrap_or_else(|_| elf.to_path_buf());
        let meta = std::fs::metadata(&canon).ok();
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let len = meta.as_ref().map_or(0, |m| m.len());

        {
            let mut cache = self.symbol_cache.lock().expect("symbol cache lock");
            if let Some(pos) = cache
                .iter()
                .position(|item| item.path == canon && item.mtime == mtime && item.len == len)
            {
                let entry = cache.remove(pos);
                let db = Arc::clone(&entry.db);
                cache.push(entry);
                return Ok((canon, db));
            }
        }

        let db = Arc::new(
            SymbolDb::load(&canon, &LoadOptions::default())
                .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?,
        );

        let mut cache = self.symbol_cache.lock().expect("symbol cache lock");
        cache.retain(|item| item.path != canon);
        while cache.len() >= SYMBOL_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push(CachedSymbolDb {
            path: canon.clone(),
            mtime,
            len,
            db: Arc::clone(&db),
        });
        Ok((canon, db))
    }

    fn resolve_elf_and_db(
        &self,
        params: &Value,
    ) -> Result<(PathBuf, Arc<SymbolDb>, Option<PathBuf>), RpcError> {
        let explicit_ws = params["workspace"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let ws_opt = explicit_ws.clone().or_else(|| self.sampler.workspace());

        if let Some(elf_str) = params["elf"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (canon, db) = self.load_or_cached_db(Path::new(elf_str))?;
            return Ok((canon, db, ws_opt));
        }

        if let Some(ws) = &ws_opt {
            if let Some((bound_elf, bound_db, bound_ws)) = self.sampler.bound_symbols() {
                if bound_ws.as_ref() == Some(ws) || explicit_ws.is_none() {
                    return Ok((bound_elf, bound_db, bound_ws));
                }
            }
            let summary = engine::project::discover_project(ws).map_err(server_error)?;
            if let Some(elf_str) = summary.elf {
                let (canon, db) = self.load_or_cached_db(Path::new(&elf_str))?;
                return Ok((canon, db, Some(ws.clone())));
            }
        } else if let Some((bound_elf, bound_db, bound_ws)) = self.sampler.bound_symbols() {
            return Ok((bound_elf, bound_db, bound_ws));
        }

        Err(RpcError::from_diagnostic(Diagnostic::from(
            &SymbolError::Object("no ELF file configured or target bound".to_owned()),
        )))
    }

    fn load_offline_visualizers(
        &self,
        elf: &Path,
        workspace: Option<&Path>,
        extra: &[PathBuf],
    ) -> Result<Option<Visualizers>, RpcError> {
        let rules = Visualizers::with_builtin().map_err(server_error)?;
        let ws = workspace
            .map(Path::to_path_buf)
            .or_else(|| engine::project::find_haltd_workspace(elf));
        if let Some(root) = ws {
            let project_yaml = root.join(".haltd").join("project.yaml");
            let configured = if project_yaml.is_file() {
                engine::project::ProjectConfig::load(&project_yaml)
                    .map(|cfg| cfg.visualizers)
                    .unwrap_or_else(|error| {
                        tracing::warn!("cannot load {}: {error}", project_yaml.display());
                        Vec::new()
                    })
            } else {
                Vec::new()
            };
            for file in engine::project::ProjectConfig::resolve_visualizer_files(&root, &configured)
            {
                if let Err(error) = rules.load_file(&file) {
                    tracing::warn!("cannot load {}: {error}", file.display());
                }
            }
        }
        for file in extra {
            rules
                .load_file(file)
                .map_err(|e| invalid(&format!("cannot load visualizer {}: {e}", file.display())))?;
        }
        Ok(Some(rules))
    }

    pub(crate) fn change_notify(&self) -> &Arc<Notify> {
        &self.change_notify
    }

    pub(crate) fn client_count(&self) -> usize {
        self.clients.load(Ordering::SeqCst)
    }

    pub(crate) fn client_connected(&self) -> ClientGuard {
        self.clients.fetch_add(1, Ordering::SeqCst);
        ClientGuard(self.clients.clone())
    }

    pub(crate) fn sampler(&self) -> &Arc<Sampler> {
        &self.sampler
    }

    pub(crate) fn rtt(&self) -> &Arc<Rtt> {
        &self.rtt
    }

    pub(crate) fn tsdb(&self) -> &Arc<Tsdb> {
        self.sampler.tsdb()
    }

    pub(crate) fn origin_ns(&self) -> i64 {
        self.origin_ns
    }

    fn control(&self, command: Control) -> RpcResult {
        let (reply, result) = mpsc::channel();
        self.control.send(command, reply);
        match result.recv() {
            Ok(Ok(value)) => ok(value),
            Ok(Err(diag)) => Err(RpcError::from_diagnostic(diag)),
            Err(_) => Err(server_error("the debug session ended")),
        }
    }

    fn query(&self, params: &Value, id: &Value) -> RpcResult {
        let request =
            id.as_u64()
                .ok_or_else(|| invalid("timeline.query needs a numeric id"))? as u32;
        let ids = series_ids(params)?;
        let t0 = i64_param(params, "t0")?;
        let t1 = i64_param(params, "t1")?;
        let width = u32_param(params, "widthPx")? as usize;
        if t1 <= t0 || width == 0 || width > MAX_COLUMNS {
            return Err(invalid("need t1 > t0 and a sensible widthPx"));
        }
        if let Some(prev_rev) = params["ifChangedSince"].as_u64() {
            if (prev_rev as u32) == revision_tag(self.tsdb()) {
                return Ok(Reply::Binary(encode_unchanged_frame(self.tsdb(), request)));
            }
        }
        let max_raw = params["maxRawPoints"].as_u64().unwrap_or(0) as usize;
        if max_raw > 0 {
            if let Some(frame) =
                encode_raw_query_frame(self.tsdb(), self.origin_ns, request, &ids, t0, t1, max_raw)
            {
                return Ok(Reply::Binary(frame));
            }
        }
        Ok(Reply::Binary(encode_query_frame(
            self.tsdb(),
            self.origin_ns,
            request,
            &ids,
            t0,
            t1,
            width,
        )))
    }

    fn record_stop(&self) -> RpcResult {
        let recorder = self
            .recorder
            .lock()
            .expect("recorder lock")
            .take()
            .ok_or_else(|| server_error("not recording"))?;
        let path = recorder.path().to_owned();
        let started_ns = recorder.started_ns() - self.origin_ns;
        let stats = recorder.stop().map_err(server_error)?;
        *self.last_recording.lock().expect("last recording lock") = Some(path.clone());
        let path_str = path.to_string_lossy().into_owned();
        let _ = self.record_events.send(RecordingStateNotification {
            active: false,
            path: Some(path_str.clone()),
            started_ns: Some(started_ns),
            samples: stats.samples,
            dropped: stats.dropped,
            last_recording_path: Some(path_str),
        });
        ok(json!({
            "path": path,
            "startedNs": started_ns,
            "samples": stats.samples,
            "dropped": stats.dropped,
        }))
    }

    fn record_start(&self, params: &Value) -> RpcResult {
        let mut slot = self.recorder.lock().expect("recorder lock");
        if slot.is_some() {
            return Err(server_error("already recording"));
        }
        let path = match params["path"].as_str() {
            Some(path) => PathBuf::from(path),
            None => default_output("hlrec")?,
        };
        let recorder =
            Recorder::start(self.tsdb().clone(), Path::new(&path)).map_err(server_error)?;
        *self.last_recording.lock().expect("last recording lock") = Some(path.clone());
        *slot = Some(recorder);
        drop(slot);
        let _ = self.record_events.send(self.recording_state());
        ok(json!({"path": path}))
    }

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
        let options = self.csv_options(req);
        if req.from_recording {
            let hlrec = self.resolve_hlrec_path(req.hlrec_path.clone())?;
            return export_recording_csv_bytes(&hlrec, req.series_names.as_deref(), options)
                .map_err(server_error);
        }
        let t0 = if req.t0 == i64::MIN {
            i64::MIN
        } else {
            req.t0 + self.origin_ns
        };
        let t1 = if req.t1 == i64::MAX {
            i64::MAX
        } else {
            req.t1 + self.origin_ns
        };
        self.tsdb()
            .export_csv_bytes(&req.series_ids, t0, t1, options)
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

    fn record_export(&self, params: &Value) -> RpcResult {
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
        let options = self.csv_options(&req);
        let rows = if req.from_recording {
            let hlrec = self.resolve_hlrec_path(req.hlrec_path)?;
            export_recording_csv(&hlrec, &path, req.series_names.as_deref(), options)
                .map_err(server_error)?
        } else {
            let abs_t0 = if req.t0 == i64::MIN {
                i64::MIN
            } else {
                req.t0 + self.origin_ns
            };
            let abs_t1 = if req.t1 == i64::MAX {
                i64::MAX
            } else {
                req.t1 + self.origin_ns
            };
            self.tsdb()
                .export_csv_with(&req.series_ids, abs_t0, abs_t1, options, &path)
                .map_err(server_error)?
        };
        ok(json!({"path": path, "rows": rows}))
    }

    fn record_save_hlrec(&self, params: &Value) -> RpcResult {
        let dest = PathBuf::from(string_param(params, "path")?);
        let src = self.resolve_hlrec_path(params["hlrecPath"].as_str().map(PathBuf::from))?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(server_error)?;
        }
        let bytes = std::fs::copy(&src, &dest).map_err(server_error)?;
        ok(json!({"path": dest, "bytes": bytes}))
    }

    fn events(&self, params: &Value) -> RpcResult {
        let t0 = params["t0"].as_i64().unwrap_or(0) + self.origin_ns;
        let t1 = params["t1"]
            .as_i64()
            .map_or(i64::MAX, |t| t + self.origin_ns);
        let events: Vec<Value> = self
            .tsdb()
            .events_in(t0, t1)
            .into_iter()
            .map(|event| {
                json!({
                    "t": event.t - self.origin_ns,
                    "kind": event.kind as u16,
                    "detail": event.detail,
                })
            })
            .collect();
        ok(json!({"events": events}))
    }

    pub(crate) fn dispatch(
        &self,
        method: &str,
        params: &Value,
        id: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        let sampler = &self.sampler;
        match method {
            "session.status" => {
                let mut status = sampler.status_json();
                status["nowNs"] = json!(self.tsdb().now_ns() - self.origin_ns);
                let rec_guard = self.recorder.lock().expect("recorder lock");
                let rec_path = rec_guard
                    .as_ref()
                    .map(|recorder| recorder.path().to_owned());
                let rec_info = rec_guard.as_ref().map(|recorder| {
                    let stats = recorder.stats();
                    json!({
                        "active": true,
                        "path": recorder.path(),
                        "startedNs": recorder.started_ns() - self.origin_ns,
                        "samples": stats.samples,
                        "dropped": stats.dropped,
                    })
                });
                drop(rec_guard);
                status["recording"] = json!(rec_path);
                status["recordingInfo"] = json!(rec_info);
                status["lastRecordingPath"] = json!(self
                    .last_recording
                    .lock()
                    .expect("last recording lock")
                    .clone());
                status["controller"] = json!(self.control.has_controller());
                ok(status)
            }
            "session.stats" => {
                if params["includeCalls"].as_bool().unwrap_or(false) {
                    ok(sampler.stats_full_json())
                } else {
                    ok(sampler.stats_json())
                }
            }
            "project.discover" => {
                let dir = params["dir"]
                    .as_str()
                    .or_else(|| params["workspace"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| self.sampler.workspace())
                    .unwrap_or_else(|| PathBuf::from("."));
                let summary = engine::project::discover_project(&dir).map_err(server_error)?;
                ok(json!(summary))
            }
            "paths.info" => {
                let cache_root = symbols::paths::cache_root();
                let serve_log = cache_root.as_ref().map(|r| r.join("serve.log"));
                let recordings_dir = cache_root.as_ref().map(|r| r.join("recordings"));
                let info = PathsInfo {
                    cache_root: cache_root.map(|p| p.to_string_lossy().into_owned()),
                    serve_log: serve_log.map(|p| p.to_string_lossy().into_owned()),
                    recordings_dir: recordings_dir.map(|p| p.to_string_lossy().into_owned()),
                };
                ok(json!(info))
            }
            "devices.list" => {
                let filter = params["filter"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_uppercase);
                let dll = params["dll"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                let raw = probe_jlink::list_devices(dll.as_deref())
                    .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
                let devices: Vec<DeviceCatalogEntry> = raw
                    .into_iter()
                    .filter(|d| {
                        filter
                            .as_ref()
                            .is_none_or(|needle| d.name.to_ascii_uppercase().contains(needle))
                    })
                    .map(|d| DeviceCatalogEntry {
                        family: engine::project::family_for_device(&d.name).map(str::to_owned),
                        name: d.name,
                        core: d.core,
                        manufacturer: d.manufacturer,
                        flash_size: u64::from(d.flash_size),
                        ram_size: u64::from(d.ram_size),
                    })
                    .collect();
                ok(json!({ "devices": devices }))
            }
            "symbols.complete" => {
                let query = params["query"].as_str().unwrap_or("");
                let limit = params["limit"].as_u64().unwrap_or(40) as usize;
                let items: Vec<SymbolCompleteItem> = if params["elf"].is_string()
                    || params["workspace"].is_string()
                    || sampler.bound_symbols().is_none()
                {
                    match self.resolve_elf_and_db(params) {
                        Ok((_elf, db, _ws)) => {
                            let found = if query.trim().is_empty() {
                                db.list_globals(None, limit)
                            } else {
                                db.complete_globals(query, limit)
                            };
                            found
                                .into_iter()
                                .map(|item| SymbolCompleteItem {
                                    name: item.name,
                                    type_name: item.type_name,
                                    address: format!("{:#010x}", item.addr),
                                })
                                .collect()
                        }
                        Err(_)
                            if sampler.bound_symbols().is_none() && !params["elf"].is_string() =>
                        {
                            Vec::new()
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    sampler
                        .complete_globals(query, limit)
                        .into_iter()
                        .map(|item| SymbolCompleteItem {
                            name: item.name,
                            type_name: item.type_name,
                            address: format!("{:#010x}", item.addr),
                        })
                        .collect()
                };
                ok(json!({"items": items}))
            }
            "symbols.inspect" => {
                let expr = string_param(params, "expr")?;
                let depth = params["depth"].as_u64().unwrap_or(3) as usize;
                let max_children = params["maxChildren"].as_u64().unwrap_or(128) as usize;
                let extra_vis: Vec<PathBuf> = match params.get("visualizers") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(val) => {
                        let arr = val
                            .as_array()
                            .ok_or_else(|| invalid("visualizers must be an array of paths"))?;
                        arr.iter()
                            .map(|item| {
                                item.as_str().map(PathBuf::from).ok_or_else(|| {
                                    invalid("each entry in visualizers must be a string")
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()?
                    }
                };
                let (elf, db, ws) = self.resolve_elf_and_db(params)?;
                let rules = self.load_offline_visualizers(&elf, ws.as_deref(), &extra_vis)?;
                let virtuals = rules.as_ref().map(|r| r as &dyn symbols::VirtualMembers);
                let node = db
                    .inspect_expression_virtual(expr, depth, max_children, virtuals)
                    .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
                let leaves = db
                    .inspect_leaves_virtual(expr, virtuals)
                    .unwrap_or_default();
                ok(json!({
                    "ok": true,
                    "elf": elf,
                    "node": node,
                    "leaves": leaves,
                }))
            }
            "symbols.resolve" => {
                let arr = params["candidates"]
                    .as_array()
                    .ok_or_else(|| invalid("candidates must be an array"))?;
                let candidates: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                if candidates.is_empty() {
                    return Err(invalid("candidates must not be empty"));
                }
                let res_opt = if params["elf"].is_string() || params["workspace"].is_string() {
                    let (_elf, db, _ws) = self.resolve_elf_and_db(params)?;
                    Some(db.resolve_candidates(&candidates))
                } else if let Some(res) = sampler.resolve_candidates(&candidates) {
                    Some(res)
                } else if let Ok((_elf, db, _ws)) = self.resolve_elf_and_db(params) {
                    Some(db.resolve_candidates(&candidates))
                } else {
                    None
                };
                if let Some(res) = res_opt {
                    ok(json!(SymbolResolveReply {
                        resolved: res.resolved,
                        matched: res.matched,
                        address: res.address.map(|a| format!("{a:#010x}")),
                        type_name: res.type_name,
                    }))
                } else {
                    ok(json!(SymbolResolveReply {
                        resolved: candidates.last().cloned().unwrap_or_default(),
                        matched: false,
                        address: None,
                        type_name: None,
                    }))
                }
            }
            "symbols.list" => {
                let filter = params["filter"].as_str();
                let limit = params["limit"].as_u64().unwrap_or(100) as usize;
                let (elf, db, _ws) = self.resolve_elf_and_db(params)?;
                let items: Vec<SymbolCompleteItem> = db
                    .list_globals(filter, limit)
                    .into_iter()
                    .map(|item| SymbolCompleteItem {
                        name: item.name,
                        type_name: item.type_name,
                        address: format!("{:#010x}", item.addr),
                    })
                    .collect();
                ok(json!({
                    "ok": true,
                    "elf": elf,
                    "items": items,
                }))
            }
            "symbols.sizes" => {
                let top = params["top"].as_u64().unwrap_or(20) as usize;
                let (elf, db, _ws) = self.resolve_elf_and_db(params)?;
                let report = db
                    .section_sizes(top)
                    .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
                ok(json!({
                    "ok": true,
                    "elf": elf,
                    "flashBytes": report.flash_bytes,
                    "ramBytes": report.ram_bytes,
                    "sections": report.sections,
                    "largestGlobals": report.largest_globals,
                    "largestFunctions": report.largest_functions,
                }))
            }

            "watch.add" => {
                let rate = params["rateHz"].as_u64().map(|rate| rate as u32);
                let info = sampler
                    .watch_add(string_param(params, "expr")?, rate)
                    .map_err(server_error)?;
                ok(json!(info))
            }
            "watch.modify" => {
                let info = sampler
                    .watch_modify(u32_param(params, "id")?, string_param(params, "expr")?)
                    .map_err(server_error)?;
                ok(json!(info))
            }
            "watch.remove" => {
                sampler
                    .watch_remove(u32_param(params, "id")?)
                    .map_err(server_error)?;
                ok(json!({}))
            }
            "watch.list" => ok(json!(sampler.watch_list())),
            "watch.write" => {
                sampler
                    .watch_write(u32_param(params, "id")?, string_param(params, "value")?)
                    .map_err(server_error)?;
                ok(json!({}))
            }
            "watch.expand" => ok(json!(sampler
                .watch_expand(u32_param(params, "id")?)
                .map_err(server_error)?)),
            "watch.collapse" => {
                sampler
                    .watch_collapse(u32_param(params, "id")?)
                    .map_err(server_error)?;
                ok(json!({}))
            }
            "watch.setRate" => {
                sampler
                    .watch_set_rate(u32_param(params, "id")?, u32_param(params, "rateHz")?)
                    .map_err(server_error)?;
                ok(json!({}))
            }

            "timeline.add" if params["rttSignal"].is_string() => {
                let name = string_param(params, "rttSignal")?;
                let group = params["group"].as_str().map(str::to_owned);
                let id = self.rtt.plot_signal(name, group).map_err(server_error)?;
                ok(json!({"series": [{
                    "seriesId": id,
                    "name": name,
                    "actualMode": "rtt",
                    "error": null,
                }]}))
            }
            "timeline.add" => {
                let mode = Mode::parse(params["mode"].as_str()).map_err(|e| invalid(&e))?;
                let group = params["group"].as_str().map(str::to_owned);
                let color = params["color"].as_str().map(str::to_owned);
                let priority = params["priority"].as_i64().unwrap_or(0) as i32;
                let series = sampler
                    .timeline_add(string_param(params, "expr")?, mode, group, color, priority)
                    .map_err(server_error)?;
                ok(json!({"series": series}))
            }
            "timeline.remove" => {
                let id = u32_param(params, "seriesId")?;
                if !self.rtt.remove_series(id) {
                    sampler.timeline_remove(id).map_err(server_error)?;
                }
                ok(json!({}))
            }
            "timeline.clear" => {
                self.rtt.clear_plotted();
                sampler.timeline_clear();
                ok(json!({}))
            }
            "timeline.applyBatch" => {
                let replace = params["replace"].as_bool().unwrap_or(true);
                let rate_hz = params["rateHz"].as_u64().map(|rate| rate as u32);
                let signals = params["signals"]
                    .as_array()
                    .ok_or_else(|| invalid("signals must be an array"))?;
                if replace {
                    self.rtt.clear_plotted();
                }
                let mut expr_items = Vec::new();
                let mut rtt_items = Vec::new();
                for item in signals {
                    let kind = item["kind"].as_str().unwrap_or("expr");
                    let expr = item["expr"]
                        .as_str()
                        .ok_or_else(|| invalid("signal expr must be a string"))?
                        .to_owned();
                    let group = item["group"].as_str().map(str::to_owned);
                    let color = item["color"].as_str().map(str::to_owned);
                    let mode_str = item["mode"].as_str();
                    if kind == "rtt" || mode_str == Some("rtt") {
                        rtt_items.push((expr, group, color));
                    } else {
                        let mode = Mode::parse(mode_str).map_err(|e| invalid(&e))?;
                        let priority = item["priority"].as_i64().unwrap_or(0) as i32;
                        expr_items.push(BatchSignal {
                            expr,
                            mode,
                            group,
                            color,
                            priority,
                        });
                    }
                }
                let mut added: Vec<Value> = sampler
                    .timeline_apply_batch(replace, rate_hz, &expr_items)
                    .map_err(server_error)?
                    .into_iter()
                    .map(|status| json!(status))
                    .collect();
                for (name, group, color) in rtt_items {
                    match self.rtt.plot_signal(&name, group.clone()) {
                        Ok(id) => {
                            if color.is_some() || group.is_some() {
                                self.tsdb().update_meta(id, group.clone(), color.clone());
                            }
                            added.push(json!({
                                "seriesId": id,
                                "name": name,
                                "root": name,
                                "mode": "rtt",
                                "actualMode": "rtt",
                                "rateHz": 0,
                                "error": null,
                            }));
                        }
                        Err(err) => {
                            added.push(json!({
                                "seriesId": 0,
                                "name": name,
                                "root": name,
                                "mode": "rtt",
                                "actualMode": "none",
                                "rateHz": 0,
                                "error": err,
                            }));
                        }
                    }
                }
                self.rtt.set_paused(sampler.rate().rate_hz == 0);
                ok(json!({"series": added}))
            }
            "timeline.presets.list" => {
                let ws = self.resolve_workspace(params);
                let data = presets::load(ws.as_deref()).map_err(server_error)?;
                ok(json!(data))
            }
            "timeline.presets.save" => {
                let ws = self.resolve_workspace(params);
                let preset: TimelinePreset = serde_json::from_value(params["preset"].clone())
                    .map_err(|e| invalid(&format!("invalid preset: {e}")))?;
                let overwrite = params["overwriteName"].as_str();
                let data =
                    presets::save_preset(ws.as_deref(), preset, overwrite).map_err(server_error)?;
                ok(json!(data))
            }
            "timeline.presets.delete" => {
                let ws = self.resolve_workspace(params);
                let data = presets::delete_preset(ws.as_deref(), string_param(params, "name")?)
                    .map_err(server_error)?;
                ok(json!(data))
            }
            "timeline.presets.rename" => {
                let ws = self.resolve_workspace(params);
                let data = presets::rename_preset(
                    ws.as_deref(),
                    string_param(params, "from")?,
                    string_param(params, "to")?,
                )
                .map_err(server_error)?;
                ok(json!(data))
            }
            "timeline.presets.setActive" => {
                let ws = self.resolve_workspace(params);
                let data = presets::set_active(ws.as_deref(), params["name"].as_str())
                    .map_err(server_error)?;
                ok(json!(data))
            }
            "timeline.presets.appendSignals" => {
                let ws = self.resolve_workspace(params);
                let arr = params["exprs"]
                    .as_array()
                    .ok_or_else(|| invalid("exprs must be an array of strings"))?;
                let mut exprs = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| invalid("each expr must be a string"))?;
                    exprs.push(s.to_owned());
                }
                let (file, preset_name, added, skipped) =
                    presets::append_signals(ws.as_deref(), &exprs).map_err(server_error)?;
                ok(json!({
                    "file": file,
                    "presetName": preset_name,
                    "added": added,
                    "skipped": skipped,
                }))
            }
            "timeline.presets.removeSignal" => {
                let ws = self.resolve_workspace(params);
                let expr = string_param(params, "expr")?;
                let (file, removed, preset_name) =
                    presets::remove_signal(ws.as_deref(), expr).map_err(server_error)?;
                ok(json!({
                    "file": file,
                    "removed": removed,
                    "presetName": preset_name,
                }))
            }
            "timeline.list" => {
                let decorate = |mut item: Value, id: u32| {
                    let meta = self.tsdb().get(id).map(|series| series.meta());
                    item["group"] = json!(meta.as_ref().and_then(|m| m.group.clone()));
                    item["color"] = json!(meta.as_ref().and_then(|m| m.color.clone()));
                    item
                };
                let mut series: Vec<Value> = sampler
                    .timeline_list()
                    .iter()
                    .map(|status| decorate(json!(status), status.series_id))
                    .collect();
                for (id, name) in self.rtt.plotted() {
                    let item = json!({
                        "seriesId": id,
                        "name": name,
                        "root": name,
                        "mode": "rtt",
                        "actualMode": "rtt",
                        "rateHz": 0,
                        "error": null,
                    });
                    series.push(decorate(item, id));
                }
                ok(json!({"series": series}))
            }
            "rtt.status" => ok(json!(self.rtt.status())),
            "rtt.channels" => ok(json!({"channels": self.rtt.channels()})),
            "rtt.signals" => ok(json!({"signals": self.rtt.signals()})),
            "rtt.subscribe" => {
                let channel = u32_param(params, "ch")?;
                let cursor = self.rtt.terminal_cursor(channel);
                subscriptions
                    .lock()
                    .expect("subscription lock")
                    .rtt
                    .insert(channel, cursor);
                ok(json!({}))
            }
            "rtt.unsubscribe" => {
                subscriptions
                    .lock()
                    .expect("subscription lock")
                    .rtt
                    .remove(&u32_param(params, "ch")?);
                ok(json!({}))
            }
            "rtt.read" => {
                let ch = u32_param(params, "ch")?;
                let from_tail = params["fromTail"].as_bool().unwrap_or(false);
                if from_tail && params["cursor"].is_null() {
                    let tail = self.rtt.terminal_tail(ch);
                    ok(json!({"data": "", "base64": "", "cursor": tail}))
                } else {
                    let cursor = params["cursor"]
                        .as_u64()
                        .unwrap_or_else(|| self.rtt.terminal_cursor(ch));
                    match self.rtt.terminal_read(ch, cursor) {
                        Some((bytes, next)) => ok(json!({
                            "data": String::from_utf8_lossy(&bytes),
                            "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                            "cursor": next,
                        })),
                        None => ok(json!({"data": "", "base64": "", "cursor": cursor})),
                    }
                }
            }
            "rtt.write" => {
                let written = self
                    .rtt
                    .write(
                        u32_param(params, "ch")?,
                        string_param(params, "data")?.as_bytes().to_vec(),
                    )
                    .map_err(server_error)?;
                ok(json!({"written": written}))
            }
            "timeline.update" => {
                let group = params["group"].as_str().map(str::to_owned);
                let color = params["color"].as_str().map(str::to_owned);
                if !self
                    .tsdb()
                    .update_meta(u32_param(params, "seriesId")?, group, color)
                {
                    return Err(server_error("no such series"));
                }
                ok(json!({}))
            }
            "timeline.rate" => ok(json!(sampler.rate())),
            "timeline.setRate" => {
                let rate = sampler
                    .set_rate(u32_param(params, "rateHz")?)
                    .map_err(server_error)?;
                self.rtt.set_paused(rate.rate_hz == 0);
                ok(json!(rate))
            }
            "timeline.query" => self.query(params, id),
            "timeline.subscribe" => {
                let ids = series_ids(params)?;
                let replace = params["replace"].as_bool().unwrap_or(false);
                let mut subscribed = subscriptions.lock().unwrap_or_else(|err| err.into_inner());
                if replace {
                    subscribed.series.retain(|id, _| ids.contains(id));
                    for series in ids {
                        if let Some(item) = self.tsdb().get(series) {
                            subscribed
                                .series
                                .entry(series)
                                .or_insert_with(|| item.total());
                        }
                    }
                } else {
                    for series in ids {
                        if let Some(item) = self.tsdb().get(series) {
                            subscribed.series.insert(series, item.total());
                        }
                    }
                }
                ok(json!({}))
            }
            "timeline.unsubscribe" => {
                let mut subscribed = subscriptions.lock().expect("subscription lock");
                for series in series_ids(params)? {
                    subscribed.series.remove(&series);
                }
                ok(json!({}))
            }
            "events.query" => self.events(params),

            "record.status" => ok(json!(self.recording_state())),
            "record.start" => self.record_start(params),
            "record.stop" => self.record_stop(),
            "record.export" => self.record_export(params),
            "record.saveHlrec" => self.record_save_hlrec(params),

            "eval.read" => {
                let target = string_param(params, "target")?;
                let count = params["count"].as_u64().unwrap_or(1) as usize;
                let width = params["width"].as_u64().unwrap_or(4) as usize;
                let result = sampler
                    .eval_read(target, count, width)
                    .map_err(server_error)?;
                ok(result)
            }
            "eval.readBatch" => {
                let items = params["items"]
                    .as_array()
                    .ok_or_else(|| invalid("items must be an array"))?;
                if items.is_empty() || items.len() > 256 {
                    return Err(invalid("items must contain 1 to 256 entries"));
                }
                let mut reqs = Vec::with_capacity(items.len());
                for item in items {
                    let target = item["target"]
                        .as_str()
                        .ok_or_else(|| invalid("item target must be a string"))?
                        .to_owned();
                    let count = item["count"].as_u64().unwrap_or(1) as usize;
                    let width = item["width"].as_u64().unwrap_or(4) as usize;
                    reqs.push(sampler::EvalReadRequest {
                        target,
                        count,
                        width,
                    });
                }
                let result = sampler.eval_read_batch(&reqs).map_err(server_error)?;
                ok(result)
            }
            "eval.write" => {
                let target = string_param(params, "target")?;
                let value = string_param(params, "value")?;
                let width = params["width"].as_u64().unwrap_or(4) as usize;
                let result = sampler
                    .eval_write(target, value, width)
                    .map_err(server_error)?;
                ok(result)
            }
            "eval.truthy" => {
                let expr = string_param(params, "expr")?;
                let (truthy, value) = sampler.eval_truthy(expr).map_err(server_error)?;
                ok(json!({
                    "ok": truthy,
                    "expr": expr,
                    "value": value,
                }))
            }
            "visualizers.reload" => {
                let files: Vec<PathBuf> = match params.get("files") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(val) => {
                        let arr = val
                            .as_array()
                            .ok_or_else(|| invalid("files must be an array of paths"))?;
                        arr.iter()
                            .map(|item| {
                                item.as_str()
                                    .map(PathBuf::from)
                                    .ok_or_else(|| invalid("each entry in files must be a string"))
                            })
                            .collect::<Result<Vec<_>, _>>()?
                    }
                };
                let reloaded = sampler.reload_visualizers(&files).map_err(server_error)?;
                ok(json!({ "reloaded": reloaded }))
            }
            "session.fault" => self.control(Control::FaultInfo),
            "target.halt" => self.control(Control::Halt),
            "target.go" => self.control(Control::Go),
            "target.reset" => self.control(Control::Reset {
                halt: params["halt"].as_bool().unwrap_or(false),
            }),
            "target.tasks" => self.control(Control::RtosTasks {
                halt: params["halt"].as_bool().unwrap_or(false),
                backtrace: params["backtrace"].as_bool().unwrap_or(false),
            }),
            "target.breakAt" => {
                let target = string_param(params, "target")?.to_owned();
                let timeout_ms = params["timeoutMs"]
                    .as_u64()
                    .unwrap_or(5_000)
                    .clamp(10, 120_000);
                let locals = params["locals"].as_bool().unwrap_or(false);
                let backtrace = params["backtrace"].as_bool().unwrap_or(false);
                let resume = params["resume"].as_bool().unwrap_or(false);
                self.control(Control::BreakAt {
                    target,
                    timeout_ms,
                    locals,
                    backtrace,
                    resume,
                })
            }
            "flash.reload" => self.control(Control::Reload {
                elf: params["elf"].as_str().map(PathBuf::from),
            }),

            other => Err(RpcError::method_not_found(format!(
                "unknown method {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_frame_matches_preallocated_capacity_and_wire_layout() {
        let db = Tsdb::default();
        let s1 = db.create_series("a".to_owned(), None, None);
        let s2 = db.create_series("b".to_owned(), None, None);
        let origin = 1_000_000;
        s1.push(origin + 100, 1.25);
        s2.push(origin + 200, -2.5);

        let width = 16;
        let ids = [s1.id(), s2.id(), 999];
        let frame = encode_query_frame(&db, origin, 42, &ids, 0, 1000, width);
        let expected_len = 32 + ids.len() * (8 + width * 16);
        assert_eq!(frame.len(), expected_len);
        assert_eq!(frame.capacity(), expected_len);
        assert_eq!(frame[0], KIND_QUERY);
        assert_eq!(frame[1], VERSION);
        assert_eq!(u16::from_le_bytes(frame[2..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(frame[4..8].try_into().unwrap()), 42);
        assert_eq!(u32::from_le_bytes(frame[8..12].try_into().unwrap()), 16);
        assert_eq!(i64::from_le_bytes(frame[16..24].try_into().unwrap()), 0);
        assert_eq!(i64::from_le_bytes(frame[24..32].try_into().unwrap()), 1000);
        assert_ne!(u32::from_le_bytes(frame[12..16].try_into().unwrap()), 0);
    }

    #[test]
    fn raw_and_unchanged_query_frames_encode_aligned_wire_layouts() {
        let db = Tsdb::default();
        let s1 = db.create_series("x".to_owned(), None, None);
        let s2 = db.create_series("y".to_owned(), None, None);
        let origin = 1_000_000_000;
        for i in 0..4 {
            let t = origin + i * 1_000_000;
            s1.push(t, i as f64);
            s2.push(t, (i as f64) * 10.0);
        }

        let ids = [s1.id(), s2.id(), 999];
        let raw =
            encode_raw_query_frame(&db, origin, 7, &ids, 0, 5_000_000, 64).expect("raw query fits");
        assert_eq!(raw[0], KIND_QUERY_RAW);
        assert_eq!(raw[1], VERSION);
        assert_eq!(u16::from_le_bytes(raw[2..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(raw[4..8].try_into().unwrap()), 7);
        let n = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
        assert_eq!(n, 4);
        assert_eq!(
            u32::from_le_bytes(raw[12..16].try_into().unwrap()),
            revision_tag(&db)
        );
        let expected_len = 32 + n * 8 + ids.len() * 8 + 2 * n * 8;
        assert_eq!(raw.len(), expected_len);

        // Falls back to None when series timestamps differ.
        let s3 = db.create_series("z".to_owned(), None, None);
        s3.push(origin + 123_456, 42.0);
        assert!(
            encode_raw_query_frame(&db, origin, 8, &[s1.id(), s3.id()], 0, 5_000_000, 64).is_none()
        );

        let unchanged = encode_unchanged_frame(&db, 9);
        assert_eq!(unchanged.len(), 16);
        assert_eq!(unchanged[0], KIND_QUERY_UNCHANGED);
        assert_eq!(u32::from_le_bytes(unchanged[4..8].try_into().unwrap()), 9);
        assert_eq!(
            u32::from_le_bytes(unchanged[8..12].try_into().unwrap()),
            revision_tag(&db)
        );
    }

    #[test]
    fn raw_query_supports_up_to_24000_points() {
        let db = Tsdb::default();
        let s1 = db.create_series("a".to_owned(), None, None);
        let s2 = db.create_series("b".to_owned(), None, None);
        let origin = 1_000_000_000;
        let samples1: Vec<(i64, f64)> = (0..5_000)
            .map(|i| (origin + i * 1_000_000, i as f64))
            .collect();
        let samples2: Vec<(i64, f64)> = (0..5_000)
            .map(|i| (origin + i * 1_000_000, (i as f64) * 2.0))
            .collect();
        s1.push_all(samples1);
        s2.push_all(samples2);

        let raw = encode_raw_query_frame(
            &db,
            origin,
            11,
            &[s1.id(), s2.id()],
            0,
            5_000_000_000,
            MAX_RAW_POINTS,
        )
        .expect("5000 points fit under MAX_RAW_POINTS");
        assert_eq!(raw[0], KIND_QUERY_RAW);
        assert_eq!(u32::from_le_bytes(raw[8..12].try_into().unwrap()), 5_000);
    }

    #[test]
    fn timeline_subscribe_replace_preserves_existing_cursors_and_prunes_removed() {
        let tsdb = Arc::new(Tsdb::default());
        let s1 = tsdb.create_series("s1".to_owned(), None, None);
        let s2 = tsdb.create_series("s2".to_owned(), None, None);
        let s3 = tsdb.create_series("s3".to_owned(), None, None);
        s1.push(100, 1.0);
        s2.push(100, 2.0);
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
        let app = App::new(sampler, rtt, control);
        let subs = Subscriptions::default();

        // Initial replace subscription starts s1 and s2 at total() = 1.
        assert!(app
            .dispatch(
                "timeline.subscribe",
                &json!({"seriesIds": [s1.id(), s2.id()], "replace": true}),
                &json!(1),
                &subs,
            )
            .is_ok());
        assert_eq!(subs.lock().unwrap().series.get(&s1.id()), Some(&1));
        assert_eq!(subs.lock().unwrap().series.get(&s2.id()), Some(&1));

        // New sample arrives on s1 before next replace subscribe.
        s1.push(200, 10.0);
        s3.push(200, 30.0);
        assert!(app
            .dispatch(
                "timeline.subscribe",
                &json!({"seriesIds": [s1.id(), s3.id()], "replace": true}),
                &json!(2),
                &subs,
            )
            .is_ok());
        let guard = subs.lock().unwrap();
        assert_eq!(guard.series.get(&s1.id()), Some(&1)); // kept existing cursor
        assert_eq!(guard.series.get(&s2.id()), None); // pruned
        assert_eq!(guard.series.get(&s3.id()), Some(&1)); // initialized at total()
        drop(guard);

        // Non-replace subscribe keeps legacy cursor reset behavior.
        s1.push(300, 20.0);
        assert!(app
            .dispatch(
                "timeline.subscribe",
                &json!({"seriesIds": [s1.id()]}),
                &json!(3),
                &subs,
            )
            .is_ok());
        assert_eq!(subs.lock().unwrap().series.get(&s1.id()), Some(&3));
    }

    #[test]
    fn rtt_read_and_disconnected_eval_control_paths_behave_cleanly() {
        let tsdb = Arc::new(Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
        let app = App::new(sampler, rtt, control);
        let subs = Subscriptions::default();

        let Ok(Reply::Json(tail_reply)) = app.dispatch(
            "rtt.read",
            &json!({"ch": 0, "fromTail": true}),
            &json!(10),
            &subs,
        ) else {
            panic!("expected JSON reply from rtt.read");
        };
        assert_eq!(tail_reply["cursor"], json!(0));
        assert_eq!(tail_reply["data"], json!(""));

        assert!(app
            .dispatch(
                "eval.read",
                &json!({"target": "0x20000000"}),
                &json!(11),
                &subs
            )
            .is_err());
        assert!(app
            .dispatch("eval.readBatch", &json!({}), &json!(111), &subs)
            .is_err());
        assert!(app
            .dispatch("eval.readBatch", &json!({"items": []}), &json!(112), &subs)
            .is_err());
        let too_many: Vec<Value> = (0..257).map(|_| json!({"target": "0x20000000"})).collect();
        assert!(app
            .dispatch(
                "eval.readBatch",
                &json!({"items": too_many}),
                &json!(113),
                &subs
            )
            .is_err());
        assert!(app
            .dispatch(
                "eval.readBatch",
                &json!({"items": [{"target": 123}]}),
                &json!(114),
                &subs
            )
            .is_err());
        assert!(app
            .dispatch(
                "eval.readBatch",
                &json!({"items": [{"target": "0x20000000"}]}),
                &json!(115),
                &subs
            )
            .is_err());
        assert!(app
            .dispatch(
                "visualizers.reload",
                &json!({"files": "bad"}),
                &json!(116),
                &subs
            )
            .is_err());
        assert!(app
            .dispatch(
                "visualizers.reload",
                &json!({"files": [123]}),
                &json!(117),
                &subs
            )
            .is_err());
        assert!(app
            .dispatch("visualizers.reload", &json!({}), &json!(118), &subs)
            .is_err());
        assert!(app
            .dispatch(
                "eval.write",
                &json!({"target": "0x20000000", "value": "1"}),
                &json!(12),
                &subs,
            )
            .is_err());
        assert!(app
            .dispatch("target.reset", &json!({"halt": true}), &json!(13), &subs)
            .is_err());
        assert!(app
            .dispatch("session.fault", &json!({}), &json!(14), &subs)
            .is_err());

        // New daemon-unified RPCs validate params and report disconnected cleanly.
        let missing_expr = app
            .dispatch("eval.truthy", &json!({}), &json!(15), &subs)
            .unwrap_err();
        assert_eq!(missing_expr.code, -32602);
        let truthy_disconnected = app
            .dispatch("eval.truthy", &json!({"expr": "1"}), &json!(16), &subs)
            .unwrap_err();
        assert_eq!(
            truthy_disconnected.data.as_ref().map(|d| d.code),
            Some("E_PROBE_OPEN")
        );

        let tasks_disconnected = app
            .dispatch("target.tasks", &json!({}), &json!(17), &subs)
            .unwrap_err();
        assert_eq!(
            tasks_disconnected.data.as_ref().map(|d| d.code),
            Some("E_PROBE_OPEN")
        );

        let missing_target = app
            .dispatch("target.breakAt", &json!({}), &json!(18), &subs)
            .unwrap_err();
        assert_eq!(missing_target.code, -32602);
        let break_disconnected = app
            .dispatch(
                "target.breakAt",
                &json!({"target": "main"}),
                &json!(19),
                &subs,
            )
            .unwrap_err();
        assert_eq!(
            break_disconnected.data.as_ref().map(|d| d.code),
            Some("E_PROBE_OPEN")
        );
    }

    #[test]
    fn offline_project_paths_presets_and_record_state_broadcast_work_without_probe() {
        let dir = std::env::temp_dir().join(format!("haltd-rpc-offline-{}", std::process::id()));
        let ws1 = dir.join("ws1");
        let ws2 = dir.join("ws2");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(ws1.join(".vscode")).unwrap();
        std::fs::create_dir_all(ws2.join(".vscode")).unwrap();
        std::fs::write(
            ws1.join(".vscode/launch.json"),
            r#"{"configurations":[{"type":"haltd","device":"STM32F103C8","elf":"${workspaceFolder}/build/a.elf"}]}"#,
        )
        .unwrap();
        std::fs::write(
            ws2.join(".vscode/launch.json"),
            r#"{"configurations":[{"type":"haltd","device":"STM32G474RE","elf":"${workspaceFolder}/build/b.elf"}]}"#,
        )
        .unwrap();

        let tsdb = Arc::new(Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
        let app = App::new(sampler, rtt, control);
        let subs = Subscriptions::default();

        let Ok(Reply::Json(paths_val)) = app.dispatch("paths.info", &json!({}), &json!(1), &subs)
        else {
            panic!("paths.info must succeed");
        };
        assert!(paths_val.get("cacheRoot").is_some());

        let Ok(Reply::Json(proj1)) =
            app.dispatch("project.discover", &json!({"dir": ws1}), &json!(2), &subs)
        else {
            panic!("project.discover must succeed");
        };
        assert_eq!(proj1["device"], json!("STM32F103C8"));
        assert_eq!(proj1["family"], json!("stm32f1"));

        // Presets stay isolated across ws1 and ws2.
        assert!(app
            .dispatch(
                "timeline.presets.appendSignals",
                &json!({"workspace": ws1, "exprs": ["g_one", "g_one"]}),
                &json!(3),
                &subs,
            )
            .is_ok());
        assert!(app
            .dispatch(
                "timeline.presets.appendSignals",
                &json!({"workspace": ws2, "exprs": ["g_two"]}),
                &json!(4),
                &subs,
            )
            .is_ok());
        let Ok(Reply::Json(list1)) = app.dispatch(
            "timeline.presets.list",
            &json!({"workspace": ws1}),
            &json!(5),
            &subs,
        ) else {
            panic!("presets list ws1");
        };
        let Ok(Reply::Json(list2)) = app.dispatch(
            "timeline.presets.list",
            &json!({"workspace": ws2}),
            &json!(6),
            &subs,
        ) else {
            panic!("presets list ws2");
        };
        assert_eq!(list1["presets"][0]["signals"].as_array().unwrap().len(), 1);
        assert_eq!(list1["presets"][0]["signals"][0]["expr"], json!("g_one"));
        assert_eq!(list2["presets"][0]["signals"][0]["expr"], json!("g_two"));

        assert!(app
            .dispatch(
                "timeline.presets.removeSignal",
                &json!({"workspace": ws1, "expr": "g_one"}),
                &json!(7),
                &subs,
            )
            .is_ok());
        let Ok(Reply::Json(list1_after)) = app.dispatch(
            "timeline.presets.list",
            &json!({"workspace": ws1}),
            &json!(8),
            &subs,
        ) else {
            panic!("presets list ws1 after remove");
        };
        assert!(list1_after["presets"][0]["signals"]
            .as_array()
            .unwrap()
            .is_empty());

        // Missing ELF reports E_ELF diagnostic.
        let missing_elf_err = match app.dispatch(
            "symbols.inspect",
            &json!({"workspace": ws1, "expr": "g_one"}),
            &json!(9),
            &subs,
        ) {
            Err(err) => err,
            Ok(_) => panic!("missing ELF should fail"),
        };
        assert_eq!(missing_elf_err.data.as_ref().map(|d| d.code), Some("E_ELF"));

        // Recording state notifications broadcast on start and stop.
        let mut rx = app.subscribe_record_events();
        let rec_path = dir.join("test.hlrec");
        let Ok(Reply::Json(status_before)) =
            app.dispatch("record.status", &json!({}), &json!(10), &subs)
        else {
            panic!("record.status");
        };
        assert_eq!(status_before["active"], json!(false));

        assert!(app
            .dispatch(
                "record.start",
                &json!({"path": rec_path}),
                &json!(11),
                &subs
            )
            .is_ok());
        let started_note = rx.try_recv().expect("start notification");
        assert!(started_note.active);
        assert_eq!(
            started_note.path.as_deref(),
            Some(rec_path.to_string_lossy().as_ref())
        );

        assert!(app
            .dispatch("record.stop", &json!({}), &json!(12), &subs)
            .is_ok());
        let stopped_note = rx.try_recv().expect("stop notification");
        assert!(!stopped_note.active);
        assert_eq!(
            stopped_note.last_recording_path.as_deref(),
            Some(rec_path.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_symbols_rpcs_inspect_resolve_list_sizes_and_cache_by_elf_metadata() {
        let dir = std::env::temp_dir().join(format!("haltd-rpc-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("fw.cpp");
        let elf = dir.join("fw.elf");
        std::fs::write(
            &src,
            r#"
            struct Motor { float speed; int count; };
            namespace app { Motor g_motor = { 1.5f, 7 }; }
            int g_flag = 42;
            extern "C" void entry() {}
            "#,
        )
        .unwrap();

        let compiled = std::process::Command::new("arm-none-eabi-g++")
            .args([
                "-mcpu=cortex-m4",
                "-mthumb",
                "-std=c++20",
                "-O0",
                "-g",
                "-gdwarf-5",
                "-nostdlib",
                "-Wl,-e,entry",
                "-Wl,-Ttext=0x08000000",
                "-Wl,-Tdata=0x20000000",
            ])
            .arg(&src)
            .arg("-o")
            .arg(&elf)
            .status()
            .is_ok_and(|s| s.success());
        if !compiled {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let tsdb = Arc::new(Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
        let app = App::new(sampler, rtt, control);
        let subs = Subscriptions::default();

        let Ok(Reply::Json(insp)) = app.dispatch(
            "symbols.inspect",
            &json!({"elf": elf, "expr": "app::g_motor", "depth": 2}),
            &json!(1),
            &subs,
        ) else {
            panic!("symbols.inspect must succeed");
        };
        assert_eq!(insp["ok"], json!(true));
        assert_eq!(insp["leaves"].as_array().unwrap().len(), 2);
        assert_eq!(app.symbol_cache.lock().unwrap().len(), 1);

        // Second query hits cache without growing it.
        let Ok(Reply::Json(resolved)) = app.dispatch(
            "symbols.resolve",
            &json!({"elf": elf, "candidates": ["app::g_motor", "g_motor"]}),
            &json!(2),
            &subs,
        ) else {
            panic!("symbols.resolve must succeed");
        };
        assert_eq!(resolved["matched"], json!(true));
        assert_eq!(app.symbol_cache.lock().unwrap().len(), 1);

        let Ok(Reply::Json(listed)) = app.dispatch(
            "symbols.list",
            &json!({"elf": elf, "filter": "g_flag", "limit": 10}),
            &json!(3),
            &subs,
        ) else {
            panic!("symbols.list must succeed");
        };
        assert!(listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == json!("g_flag")));

        let Ok(Reply::Json(sizes)) = app.dispatch(
            "symbols.sizes",
            &json!({"elf": elf, "top": 5}),
            &json!(4),
            &subs,
        ) else {
            panic!("symbols.sizes must succeed");
        };
        assert_eq!(sizes["ok"], json!(true));
        assert!(sizes["ramBytes"].as_u64().unwrap() >= 8);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
