use std::path::PathBuf;
use std::sync::Arc;

use haltd_protocol::{PathsInfo, SessionDisconnectedNotification};
use sampler::{BindListener, Binding};
use serde_json::{json, Value};

use crate::diagnose::Diagnostic;

use super::{ok, server_error, string_param, App, RpcError, RpcResult};

impl App {
    pub(super) fn session_status(&self) -> RpcResult {
        let mut status = self.sampler.status_json();
        let stamp = self.preview.broker().stamp();
        status["broker"] = json!({
            "sessionId": stamp.session_id.to_string(),
            "generation": stamp.generation.get(),
            "firmwareDigest": self.preview.broker().target().firmware_digest.as_ref(),
        });
        status["nowNs"] = json!(self.tsdb().now_ns() - self.origin_ns);
        let stop = self
            .preview
            .debug_stop()
            .filter(|_| status["connected"] == true);
        status["stopId"] = json!(stop);
        status["halted"] = json!(stop.is_some());
        status["controller"] = json!(self.control.has_controller());
        ok(status)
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
        Some(self.preview.profile().cache_dir.clone())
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
        let serve_log = Some(self.preview.profile().log_file.clone());
        let recordings_dir = Some(self.preview.runs_root(self.sampler.workspace().as_deref()));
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
        let workspace = self.resolve_workspace(params);
        let devices = crate::probe_factory::list_workspace_devices(
            dll.as_deref(),
            filter,
            source,
            workspace.as_deref(),
        )
        .map_err(|e| RpcError::from_diagnostic(Diagnostic::from(&e)))?;
        ok(json!({ "devices": devices }))
    }

    pub(super) fn target_describe(&self, params: &Value) -> RpcResult {
        let device = string_param(params, "device")?.trim();
        let family = params["family"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let workspace = self.resolve_workspace(params);
        let registry = targets::TargetRegistry::for_workspace(workspace.as_deref())
            .map_err(|e| server_error(e.to_string()))?;
        let desc = registry
            .describe(device, family)
            .map_err(|e| server_error(e.to_string()))?;
        ok(json!(desc))
    }

    pub(super) fn target_confirm_flash_algorithm(&self, params: &Value) -> RpcResult {
        let device = string_param(params, "device")?.trim();
        let expected_digest = string_param(params, "blake3Hex")?
            .trim()
            .to_ascii_lowercase();
        let workspace = self.resolve_workspace(params);
        let registry = targets::TargetRegistry::for_workspace(workspace.as_deref())
            .map_err(|e| server_error(e.to_string()))?;
        let resolved = registry
            .resolve_strict(device, None)
            .map_err(|e| server_error(e.to_string()))?;
        let Some(matched) = resolved
            .external_flash_algorithms
            .iter()
            .find(|a| a.blake3_hex.eq_ignore_ascii_case(&expected_digest))
        else {
            return Err(super::invalid(
                "external flash algorithm digest does not match target on disk",
            ));
        };
        targets::confirm_external_flash_digest(&matched.blake3_hex);
        ok(json!({
            "confirmed": true,
            "device": resolved.chip.name,
            "sourceOrigin": matched.source_origin,
            "blake3Hex": matched.blake3_hex,
        }))
    }
}

impl BindListener for App {
    fn bound(self: Arc<Self>, _: &Binding, _: &probe_api::ProbeCapabilities) {}
    fn unbound(self: Arc<Self>) {}
    fn disconnected(self: Arc<Self>, reason: &str) {
        self.preview.hardware_lost(reason);
        let _ = self
            .disconnect_events
            .send(SessionDisconnectedNotification {
                reason: reason.to_owned(),
            });
    }
}
