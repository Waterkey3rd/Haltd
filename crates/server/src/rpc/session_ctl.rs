use std::path::PathBuf;
use std::sync::Arc;

use haltd_protocol::{PathsInfo, SessionDisconnectedNotification};
use sampler::{BindListener, Binding};
use serde_json::{json, Value};
use tsdb::{RollingConfig, RollingRecorder, SessionMeta};

use crate::control::Control;
use crate::diagnose::Diagnostic;

use super::{ok, server_error, string_param, App, RpcError, RpcResult};

impl App {
    pub(super) fn session_status(&self) -> RpcResult {
        let mut status = self.sampler.status_json();
        if let Some(runtime) = &self.preview {
            let stamp = runtime.broker().stamp();
            status["preview"] = json!({
                "sessionId": stamp.session_id.to_string(),
                "generation": stamp.generation.get(),
                "firmwareDigest": runtime.broker().target().firmware_digest.as_ref(),
            });
        }
        let (view_tsdb, view_origin, playback) = self.active_view();
        let now_ns = if let Some(ref pb) = playback {
            pb.t_max_ns
                .map_or_else(
                    || {
                        view_tsdb
                            .time_bounds()
                            .map_or(0, |(lo, hi)| hi.saturating_sub(lo))
                    },
                    |hi| hi.saturating_sub(view_origin),
                )
                .max(0)
        } else {
            self.tsdb().now_ns() - self.origin_ns
        };
        status["nowNs"] = json!(now_ns);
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
        status["rolling"] = json!(self.rolling_status_dto(None));
        status["currentSource"] = json!(if playback.is_some() {
            "playback"
        } else {
            "live"
        });
        status["playback"] = json!(playback);
        ok(status)
    }

    pub(super) fn session_stats(&self, params: &Value) -> RpcResult {
        if params["includeCalls"].as_bool().unwrap_or(false) {
            ok(self.sampler.stats_full_json())
        } else {
            ok(self.sampler.stats_json())
        }
    }

    pub(super) fn project_discover(&self, params: &Value) -> RpcResult {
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

    pub(super) fn project_patch(&self, params: &Value) -> RpcResult {
        let dir = params["dir"]
            .as_str()
            .or_else(|| params["workspace"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.sampler.workspace())
            .ok_or_else(|| super::invalid("dir or active workspace is required"))?;
        let project: Option<engine::project_edit::ProjectPatch> = params
            .get("project")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|e| super::invalid(&format!("invalid project patch: {e}")))?;
        let local: Option<engine::project_edit::LocalPatch> = params
            .get("local")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|e| super::invalid(&format!("invalid local patch: {e}")))?;
        let res = engine::project_edit::patch_workspace(&dir, project.as_ref(), local.as_ref())
            .map_err(server_error)?;
        ok(json!(res))
    }

    pub(super) fn probe_select(&self, params: &Value) -> RpcResult {
        let dir = params["dir"]
            .as_str()
            .or_else(|| params["workspace"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.sampler.workspace())
            .ok_or_else(|| super::invalid("dir or active workspace is required"))?;
        let opts: engine::project_edit::ProbeSelectOptions = serde_json::from_value(params.clone())
            .map_err(|e| super::invalid(&format!("invalid probe.select params: {e}")))?;
        let res = engine::project_edit::select_probe(&dir, &opts).map_err(server_error)?;
        ok(json!(res))
    }

    fn effective_cache_root(&self) -> Option<PathBuf> {
        self.preview
            .as_ref()
            .map(|p| p.profile().cache_dir.clone())
            .or_else(symbols::paths::cache_root)
    }

    pub(super) fn svd_resolve(&self, params: &Value) -> RpcResult {
        let device = string_param(params, "device")?.trim();
        let configured = params["configured"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let manufacturer = params["manufacturer"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mirror = params["mirrorPrefix"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let cache_root = self.effective_cache_root();
        let res = svd::resolve::resolve_svd(
            device,
            configured.as_deref(),
            manufacturer,
            mirror,
            cache_root.as_deref(),
        );
        ok(json!(res))
    }

    pub(super) fn svd_fetch(&self, params: &Value) -> RpcResult {
        let device = string_param(params, "device")?.trim();
        let manufacturer = params["manufacturer"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mirror = params["mirrorPrefix"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let force = params["forceRefresh"].as_bool().unwrap_or(false);
        let cache_root = self
            .effective_cache_root()
            .ok_or_else(|| server_error("cannot determine haltd cache directory"))?;
        let fetched =
            svd::resolve::fetch_with_options(device, manufacturer, mirror, force, &cache_root);
        ok(json!({
            "ok": fetched.is_some(),
            "device": device,
            "path": fetched.map(|p| p.to_string_lossy().into_owned()),
        }))
    }

    pub(super) fn paths_info(&self) -> RpcResult {
        let cache_root = self.effective_cache_root();
        let serve_log = self
            .preview
            .as_ref()
            .map(|p| p.profile().log_file.clone())
            .or_else(|| cache_root.as_ref().map(|r| r.join("serve.log")));
        let recordings_dir = cache_root.as_ref().map(|r| r.join("recordings"));
        let info = PathsInfo {
            cache_root: cache_root.map(|p| p.to_string_lossy().into_owned()),
            serve_log: serve_log.map(|p| p.to_string_lossy().into_owned()),
            recordings_dir: recordings_dir.map(|p| p.to_string_lossy().into_owned()),
        };
        ok(json!(info))
    }

    pub(super) fn devices_list(&self, params: &Value) -> RpcResult {
        let filter = params["filter"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let dll = params["dll"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let source = if params.get("source").is_some() {
            string_param(params, "source")?
                .parse()
                .map_err(super::invalid)?
        } else {
            Default::default()
        };
        let devices = crate::probe_factory::list_device_catalog(dll.as_deref(), filter, source)
            .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
        ok(json!({ "devices": devices }))
    }

    pub(super) fn target_describe(&self, params: &Value) -> RpcResult {
        let device = string_param(params, "device")?.trim();
        let family = params["family"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let desc = targets::TargetRegistry::builtin()
            .describe(device, family)
            .map_err(|e| server_error(e.to_string()))?;
        ok(json!(desc))
    }

    pub(super) fn target_break_at(&self, params: &Value) -> RpcResult {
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
}

impl BindListener for App {
    fn bound(self: Arc<Self>, binding: &Binding, _caps: &probe_api::ProbeCapabilities) {
        *self.playback.lock().expect("playback lock") = None;
        let _ = self.seal_rolling("sealed");

        // Preview channel uses explicit HLREC v3 Runs only; never auto-start
        // legacy HLREC v2 rolling recordings or mark idle sessions as recording.
        if self.preview.is_some() {
            return;
        }
        let opts = Self::load_recording_options(binding.workspace.as_deref());
        if !opts.auto_rolling {
            return;
        }
        let Ok(root) = self.recordings_root(binding.workspace.as_deref()) else {
            return;
        };
        let rolling_dir = root.join("rolling");
        let cfg = RollingConfig {
            dir: rolling_dir.clone(),
            retention_secs: opts.retention_secs,
            max_size_bytes: opts.max_size_mb.saturating_mul(1024 * 1024),
            segment_secs: opts.segment_secs,
            segment_max_bytes: opts.segment_max_mb.saturating_mul(1024 * 1024),
            segment_max_samples: tsdb::DEFAULT_SEGMENT_MAX_SAMPLES,
            flush_interval_ms: opts.flush_interval_ms,
            sync_interval_ms: opts.sync_interval_ms,
            session_meta: SessionMeta {
                version: 2,
                workspace: binding
                    .workspace
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                device: Some(binding.device.clone()),
                elf: Some(binding.elf.to_string_lossy().into_owned()),
                origin_unix_ns: self.origin_ns,
                rate_hz: Some(self.sampler.rate().rate_hz),
                segment_seq: 0,
                status: "active".to_owned(),
            },
        };
        match RollingRecorder::start(self.sampler.tsdb().clone(), cfg) {
            Ok(rolling) => {
                *self.rolling.lock().expect("rolling lock") = Some(rolling);
            }
            Err(err) => {
                tracing::warn!(
                    "cannot start rolling recorder in {}: {err}",
                    rolling_dir.display()
                );
            }
        }
    }

    fn unbound(self: Arc<Self>) {
        let _ = self.seal_rolling("sealed");
        let _ = self.stop_active_recorder();
    }

    fn disconnected(self: Arc<Self>, reason: &str) {
        if let Some(preview) = &self.preview {
            preview.hardware_lost(reason);
        }
        let rolling = self
            .seal_rolling("interrupted")
            .or_else(|| self.rolling_status_dto(None));
        let saved_path = self.stop_active_recorder();
        let _ = self
            .disconnect_events
            .send(SessionDisconnectedNotification {
                reason: reason.to_owned(),
                rolling,
                saved_path,
            });
    }
}
