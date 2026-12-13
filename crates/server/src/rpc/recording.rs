use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine::project::{ensure_haltd_gitignore, ProjectConfig, RecordingOptions};
use haltd_protocol::{
    PlaybackMetaDto, RecordingItemDto, RecordingStateNotification, RollingStatusDto,
};
use serde_json::{json, Value};
use tsdb::{
    file_modified_ms, is_safe_filename, read_manifest, read_recording_tolerant, read_rolling_dir,
    recording_summary, Recorder, RecordingEntry, RecordingStore, RollingManifest, RollingStatus,
    SessionMeta, Tsdb,
};

use super::{invalid, ok, server_error, string_param, App, RpcError, RpcResult};

#[derive(Clone)]
pub(super) struct PlaybackSession {
    pub(super) tsdb: Arc<Tsdb>,
    pub(super) origin_ns: i64,
    pub(super) meta: PlaybackMetaDto,
}

impl App {
    pub(super) fn recordings_root(&self, workspace: Option<&Path>) -> Result<PathBuf, RpcError> {
        if let Some(ws) = workspace {
            if let Err(err) = ensure_haltd_gitignore(ws) {
                tracing::warn!("cannot update {}/.haltd/.gitignore: {err}", ws.display());
            }
            return Ok(ws.join(".haltd").join("recordings"));
        }
        let cache = symbols::paths::cache_root().ok_or_else(|| {
            server_error("no cache directory: set HALTD_CACHE_DIR or give a path")
        })?;
        Ok(cache.join("recordings").join("_global"))
    }

    pub(super) fn load_recording_options(workspace: Option<&Path>) -> RecordingOptions {
        let Some(ws) = workspace else {
            return RecordingOptions::default();
        };
        let path = ws.join(".haltd").join("project.yaml");
        if !path.is_file() {
            return RecordingOptions::default();
        }
        ProjectConfig::load(&path)
            .map(|cfg| cfg.recording)
            .unwrap_or_else(|err| {
                tracing::warn!("cannot load {}: {err}", path.display());
                RecordingOptions::default()
            })
    }

    pub(super) fn active_view(&self) -> (Arc<Tsdb>, i64, Option<PlaybackMetaDto>) {
        if let Some(pb) = self.playback.lock().expect("playback lock").clone() {
            (pb.tsdb, pb.origin_ns, Some(pb.meta))
        } else {
            (self.tsdb().clone(), self.origin_ns, None)
        }
    }

    pub(super) fn seal_rolling(&self, status: &str) -> Option<RollingStatusDto> {
        let rolling = self.rolling.lock().expect("rolling lock").take()?;
        let dir = rolling.dir().to_path_buf();
        match rolling.flush_and_seal(status) {
            Ok(mf) => Some(rolling_dto_from_manifest(&dir, &mf, false)),
            Err(err) => {
                tracing::warn!("cannot seal rolling recording in {}: {err}", dir.display());
                None
            }
        }
    }

    pub(super) fn stop_active_recorder(&self) -> Option<String> {
        let recorder = self.recorder.lock().expect("recorder lock").take()?;
        let path = recorder.path().to_owned();
        let started_ns = recorder.started_ns() - self.origin_ns;
        match recorder.stop() {
            Ok(stats) => {
                *self.last_recording.lock().expect("last recording lock") = Some(path.clone());
                let path_str = path.to_string_lossy().into_owned();
                let _ = self.record_events.send(RecordingStateNotification {
                    active: false,
                    path: Some(path_str.clone()),
                    started_ns: Some(started_ns),
                    samples: stats.samples,
                    dropped: stats.dropped,
                    last_recording_path: Some(path_str.clone()),
                });
                Some(path_str)
            }
            Err(err) => {
                tracing::warn!("cannot stop recorder {}: {err}", path.display());
                None
            }
        }
    }

    pub(super) fn rolling_status_dto(&self, workspace: Option<&Path>) -> Option<RollingStatusDto> {
        let ws = workspace
            .map(Path::to_path_buf)
            .or_else(|| self.sampler.workspace());
        if let Some(active) = self.rolling.lock().expect("rolling lock").as_ref() {
            let st = active.status();
            let matches_ws = ws
                .as_deref()
                .and_then(|w| self.recordings_root(Some(w)).ok())
                .is_none_or(|root| root.join("rolling") == active.dir());
            if matches_ws {
                return Some(rolling_dto_from_status(&st));
            }
        }
        let rolling_dir = self.recordings_root(ws.as_deref()).ok()?.join("rolling");
        let mf = read_manifest(&rolling_dir)?;
        if mf.segments.is_empty() {
            return None;
        }
        Some(rolling_dto_from_manifest(&rolling_dir, &mf, false))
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

    pub(super) fn record_status(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        let mut val = json!(self.recording_state());
        let (_, _, playback) = self.active_view();
        val["rolling"] = json!(self.rolling_status_dto(ws.as_deref()));
        val["currentSource"] = json!(if playback.is_some() {
            "playback"
        } else {
            "live"
        });
        val["playback"] = json!(playback);
        ok(val)
    }

    pub(super) fn record_stop(&self) -> RpcResult {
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

    pub(super) fn record_start(&self, params: &Value) -> RpcResult {
        let mut slot = self.recorder.lock().expect("recorder lock");
        if slot.is_some() {
            return Err(server_error("already recording"));
        }
        let ws = self.resolve_workspace(params);
        let path = match params["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(path) => PathBuf::from(path),
            None => RecordingStore::new(self.recordings_root(ws.as_deref())?)
                .default_saved_path("rec")
                .map_err(server_error)?,
        };
        let pre_roll_secs = params["preRollSecs"].as_f64().filter(|v| *v > 0.0);
        let pre_roll = if let Some(secs) = pre_roll_secs {
            if let Ok(root) = self.recordings_root(ws.as_deref()) {
                let rolling_dir = root.join("rolling");
                if rolling_dir.is_dir() {
                    let window_ns = (secs * 1e9) as i64;
                    let t0 = self.tsdb().now_ns().saturating_sub(window_ns);
                    read_rolling_dir(&rolling_dir, Some(t0), None)
                        .ok()
                        .map(|(rec, _, _)| rec)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let session_meta = self.current_session_meta(ws.as_deref(), "active");
        let recorder =
            Recorder::start_with_options(self.tsdb().clone(), &path, Some(session_meta), pre_roll)
                .map_err(server_error)?;
        *self.last_recording.lock().expect("last recording lock") = Some(path.clone());
        *slot = Some(recorder);
        drop(slot);
        let _ = self.record_events.send(self.recording_state());
        ok(json!({"path": path}))
    }

    fn current_session_meta(&self, workspace: Option<&Path>, status: &str) -> SessionMeta {
        let bound = self.sampler.bound_symbols();
        SessionMeta {
            version: 1,
            workspace: workspace
                .map(|w| w.to_string_lossy().into_owned())
                .or_else(|| {
                    bound
                        .as_ref()
                        .and_then(|(_, _, w)| w.as_ref().map(|p| p.to_string_lossy().into_owned()))
                }),
            device: self.sampler.status_json()["device"]
                .as_str()
                .map(str::to_owned),
            elf: bound
                .as_ref()
                .map(|(elf, _, _)| elf.to_string_lossy().into_owned()),
            origin_unix_ns: self.origin_ns,
            rate_hz: Some(self.sampler.rate().rate_hz),
            segment_seq: 0,
            status: status.to_owned(),
        }
    }

    pub(super) fn record_list(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        let store = RecordingStore::new(self.recordings_root(ws.as_deref())?);
        let mut items: Vec<RecordingItemDto> = Vec::new();

        if let Some(status) = self.rolling_status_dto(ws.as_deref()) {
            let rolling_dir = store.rolling_dir();
            let mf = read_manifest(&rolling_dir);
            let modified = file_modified_ms(&rolling_dir.join("manifest.json"));
            items.push(RecordingItemDto {
                id: "rolling".to_owned(),
                label: "Rolling Buffer (5 min)".to_owned(),
                kind: "rolling".to_owned(),
                path: rolling_dir.to_string_lossy().into_owned(),
                status: status.status,
                recovered: false,
                span_secs: status.span_secs,
                samples: status.samples,
                bytes: status.total_bytes,
                segments: status.segments,
                modified_unix_ms: modified.max(
                    mf.as_ref()
                        .and_then(|m| m.segments.last())
                        .map_or(0, |s| (s.started_unix_ns.max(0) / 1_000_000) as u64),
                ),
            });
        } else if let Some(rolling) = store.rolling_entry().map_err(server_error)? {
            if rolling.samples > 0 {
                items.push(item_dto_from_entry(rolling));
            }
        }

        for entry in store.list_saved().map_err(server_error)? {
            items.push(item_dto_from_entry(entry));
        }

        ok(json!({
            "recordings": items,
            "workspace": ws,
        }))
    }

    pub(super) fn record_open(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        let target = string_param(params, "target")?;
        let root = self.recordings_root(ws.as_deref())?;

        let (rec, meta) = if target == "rolling" {
            let rolling_dir = root.join("rolling");
            if !rolling_dir.is_dir() {
                return Err(server_error("no rolling recording found for this project"));
            }
            let (rec, recov, manifest) =
                read_rolling_dir(&rolling_dir, None, None).map_err(server_error)?;
            let (samples, t_min_ns, t_max_ns) = recording_summary(&rec);
            let bytes = manifest
                .as_ref()
                .map_or(0, |m| m.segments.iter().map(|s| s.bytes).sum());
            let segments = manifest.as_ref().map_or(1, |m| m.segments.len().max(1));
            let status = manifest
                .as_ref()
                .map(|m| m.status.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "sealed".to_owned());
            let meta = PlaybackMetaDto {
                id: "rolling".to_owned(),
                label: "Rolling Buffer".to_owned(),
                kind: "rolling".to_owned(),
                path: rolling_dir.to_string_lossy().into_owned(),
                status,
                recovered: recov.recovered,
                dropped_tail_bytes: recov.dropped_tail_bytes,
                t_min_ns,
                t_max_ns,
                samples,
                bytes,
                segments,
            };
            (rec, meta)
        } else {
            let target_path = Path::new(target);
            let path = if target_path.is_absolute() {
                target_path.to_path_buf()
            } else {
                if !is_safe_filename(target) {
                    return Err(invalid("invalid recording filename"));
                }
                root.join("saved").join(target)
            };
            let (rec, recov) = read_recording_tolerant(&path).map_err(server_error)?;
            let (samples, t_min_ns, t_max_ns) = recording_summary(&rec);
            let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
            let status = rec
                .meta
                .as_ref()
                .map(|m| m.status.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "sealed".to_owned());
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(target)
                .to_owned();
            let meta = PlaybackMetaDto {
                id: name.clone(),
                label: name,
                kind: "saved".to_owned(),
                path: path.to_string_lossy().into_owned(),
                status,
                recovered: recov.recovered,
                dropped_tail_bytes: recov.dropped_tail_bytes,
                t_min_ns,
                t_max_ns,
                samples,
                bytes,
                segments: 1,
            };
            (rec, meta)
        };

        let series_count = rec.series.len();
        let pb_tsdb = Arc::new(Tsdb::from_recording(rec));
        let bounds = pb_tsdb.time_bounds();
        let pb_origin = bounds.map_or(0, |(lo, _)| lo);
        let span_secs = match bounds {
            Some((lo, hi)) if hi >= lo => (hi - lo) as f64 / 1e9,
            _ => 0.0,
        };
        let meta = PlaybackMetaDto {
            t_min_ns: bounds.map(|(lo, _)| lo).or(meta.t_min_ns),
            t_max_ns: bounds.map(|(_, hi)| hi).or(meta.t_max_ns),
            ..meta
        };
        *self.playback.lock().expect("playback lock") = Some(PlaybackSession {
            tsdb: pb_tsdb,
            origin_ns: pb_origin,
            meta: meta.clone(),
        });
        ok(json!({
            "ok": true,
            "playback": meta,
            "seriesCount": series_count,
            "spanSecs": span_secs,
        }))
    }

    pub(super) fn record_close(&self) -> RpcResult {
        *self.playback.lock().expect("playback lock") = None;
        ok(json!({ "ok": true }))
    }

    pub(super) fn record_save_rolling(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        let store = RecordingStore::new(self.recordings_root(ws.as_deref())?);
        let slice_origin = {
            let pb = self.playback.lock().expect("playback lock");
            if let Some(ref p) = *pb {
                if p.meta.kind == "rolling" {
                    p.origin_ns
                } else {
                    self.origin_ns
                }
            } else {
                self.origin_ns
            }
        };
        let last_ns = params["lastSecs"]
            .as_f64()
            .filter(|v| *v > 0.0)
            .map(|secs| (secs * 1e9) as i64);
        let (t0_abs, t1_abs) = if last_ns.is_some() {
            (None, None)
        } else {
            (
                params["t0"].as_i64().map(|t| t + slice_origin),
                params["t1"].as_i64().map(|t| t + slice_origin),
            )
        };
        let out = params["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Path::new);
        let fallback_meta = self.current_session_meta(ws.as_deref(), "sealed");
        let saved = store
            .save_rolling(t0_abs, t1_abs, last_ns, out, Some(fallback_meta))
            .map_err(server_error)?;
        *self.last_recording.lock().expect("last recording lock") = Some(saved.path.clone());
        ok(json!({
            "ok": true,
            "path": saved.path,
            "samples": saved.samples,
            "bytes": saved.bytes,
            "recovered": saved.recovered,
        }))
    }

    pub(super) fn record_delete(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        let id = string_param(params, "id")?;
        let store = RecordingStore::new(self.recordings_root(ws.as_deref())?);
        if id == "rolling" {
            let rolling_dir = store.rolling_dir();
            let is_active_same = self
                .rolling
                .lock()
                .expect("rolling lock")
                .as_ref()
                .is_some_and(|r| r.dir() == rolling_dir);
            if is_active_same {
                let _ = self.seal_rolling("sealed");
            }
            store.delete_rolling().map_err(server_error)?;
        } else {
            if !is_safe_filename(id) {
                return Err(invalid("invalid recording filename"));
            }
            store.delete_saved(id).map_err(server_error)?;
        }
        if self
            .playback
            .lock()
            .expect("playback lock")
            .as_ref()
            .is_some_and(|pb| pb.meta.id == id)
        {
            *self.playback.lock().expect("playback lock") = None;
        }
        ok(json!({ "ok": true, "deleted": id }))
    }
}

fn item_dto_from_entry(e: RecordingEntry) -> RecordingItemDto {
    RecordingItemDto {
        id: e.id,
        label: e.label,
        kind: e.kind,
        path: e.path,
        status: e.status,
        recovered: e.recovered,
        span_secs: e.span_secs,
        samples: e.samples,
        bytes: e.bytes,
        segments: e.segments,
        modified_unix_ms: e.modified_unix_ms,
    }
}

fn rolling_dto_from_status(st: &RollingStatus) -> RollingStatusDto {
    RollingStatusDto {
        active: st.active,
        dir: st.dir.clone(),
        segments: st.segments,
        span_secs: st.span_secs,
        total_bytes: st.total_bytes,
        retention_secs: st.retention_secs,
        samples: st.samples,
        status: st.status.clone(),
    }
}

fn rolling_dto_from_manifest(dir: &Path, mf: &RollingManifest, active: bool) -> RollingStatusDto {
    let t_min = mf.segments.iter().filter_map(|s| s.t_min_ns).min();
    let t_max = mf.segments.iter().filter_map(|s| s.t_max_ns).max();
    let span_secs = match (t_min, t_max) {
        (Some(lo), Some(hi)) if hi >= lo => (hi - lo) as f64 / 1e9,
        _ => 0.0,
    };
    RollingStatusDto {
        active,
        dir: dir.to_string_lossy().into_owned(),
        segments: mf.segments.len(),
        span_secs,
        total_bytes: mf.segments.iter().map(|s| s.bytes).sum(),
        retention_secs: mf.retention_secs,
        samples: mf.segments.iter().map(|s| s.samples).sum(),
        status: mf.status.clone(),
    }
}
