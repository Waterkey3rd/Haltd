//! Thin JSON-RPC adapters for unified plugin lifecycle & live real-time operators
//! (`plugin.list`, `plugin.enable`, `plugin.disable`, `plugin.attachLive`, `plugin.detachLive`,
//! `plugin.status`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use haltd_operator::{
    create_builtin, OperatorManifest, OperatorRuntime, PluginManifest, PluginRole,
};
use serde_json::{json, Value};

use crate::plugins::{LiveAlignConfig, LiveAttachSpec};

use super::{invalid, ok, server_error, string_param, App, RpcError, RpcResult};

impl App {
    pub(super) fn plugin_list(&self, params: &Value) -> RpcResult {
        if let Some(dir) = params["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.runtime().plugins().add_search_dir(PathBuf::from(dir));
        }
        let ws = self.resolve_workspace(params);
        let plugins = self.runtime().plugins().list_summaries(ws.as_deref());
        let live_operators = self.runtime().plugins().list_live_operators();
        ok(json!({
            "plugins": plugins,
            "liveOperators": live_operators,
        }))
    }

    pub(super) fn plugin_enable(&self, params: &Value) -> RpcResult {
        if let Some(dir) = params["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.runtime().plugins().add_search_dir(PathBuf::from(dir));
        }
        let id = string_param(params, "id")?;
        let ws = self.resolve_workspace(params);
        let plugins = self.runtime().plugins();
        let discovered = plugins
            .discover(ws.as_deref())
            .into_iter()
            .find(|p| p.manifest.id == id)
            .ok_or_else(|| invalid(&format!("unknown plugin {id:?}")))?;

        if params["trust"].as_bool() == Some(true) {
            plugins.trust_plugin(&discovered.manifest.id, &discovered.trust_digest);
        }

        match discovered.manifest.role {
            PluginRole::Source | PluginRole::Tool => {
                let port = self.runtime().profile().http_port;
                let daemon_url = params["daemonUrl"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
                let state = plugins
                    .start_process(
                        &discovered,
                        daemon_url,
                        Arc::clone(self.tsdb()),
                        Arc::clone(self.runtime().external_sources()),
                        Arc::clone(self.runtime().broker()),
                    )
                    .map_err(|e| invalid(&e))?;
                ok(json!({
                    "id": id,
                    "role": discovered.manifest.role,
                    "runState": state,
                }))
            }
            PluginRole::Operator => {
                if !plugins.is_trusted(&discovered) {
                    return Err(invalid(&format!(
                        "workspace operator plugin {id:?} is untrusted (pass trust=true to pin digest {})",
                        discovered.trust_digest
                    )));
                }
                let op_manifest = discovered
                    .manifest
                    .to_operator_manifest()
                    .map_err(|e| invalid(&e.to_string()))?;
                let status = self.attach_live_manifest(
                    id.to_owned(),
                    op_manifest,
                    Some(discovered.dir),
                    params,
                )?;
                ok(json!({
                    "id": id,
                    "role": "operator",
                    "liveOperator": status,
                }))
            }
            PluginRole::Pack => ok(json!({
                "id": id,
                "role": "pack",
                "trusted": true,
                "note": "pack plugins are passive data and require no runtime process",
            })),
        }
    }

    pub(super) fn plugin_disable(&self, params: &Value) -> RpcResult {
        let id = string_param(params, "id")?;
        let plugins = self.runtime().plugins();
        let stopped_proc = plugins.stop_process(id, self.tsdb(), self.runtime().external_sources());
        let stopped_op =
            plugins.detach_live_operator(id, self.tsdb(), self.runtime().external_sources());
        ok(json!({
            "id": id,
            "stoppedProcess": stopped_proc,
            "detachedLiveOperator": stopped_op,
        }))
    }

    /// Attach a built-in Rust or trusted local manifest read-only operator to live streams.
    pub(super) fn plugin_attach_live(&self, params: &Value) -> RpcResult {
        let config = params
            .get("config")
            .cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| json!({}));

        let (op_id, manifest, manifest_dir) = if let Some(builtin_name) = params["builtin"].as_str()
        {
            let op = create_builtin(builtin_name, &config).map_err(|e| invalid(&e.to_string()))?;
            let m = op.manifest();
            let id = params["operatorId"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| m.id.clone());
            (id, m, None)
        } else if let Some(path_str) = params["manifestPath"]
            .as_str()
            .or_else(|| params["pythonManifestPath"].as_str())
        {
            let path = PathBuf::from(path_str);
            let mut manifest = load_operator_or_plugin_manifest(&path)?;
            if let OperatorRuntime::PythonSubprocess { python, .. } = &mut manifest.runtime {
                // HTTP/WS RPC callers never select an arbitrary host interpreter binary.
                *python = None;
            }
            let id = params["operatorId"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| manifest.id.clone());
            (id, manifest, path.parent().map(PathBuf::from))
        } else {
            return Err(invalid(
                "plugin.attachLive requires builtin or manifestPath",
            ));
        };

        let status = self.attach_live_manifest(op_id, manifest, manifest_dir, params)?;
        ok(serde_json::to_value(status).map_err(server_error)?)
    }

    pub(super) fn plugin_detach_live(&self, params: &Value) -> RpcResult {
        let id = string_param(params, "operatorId")?;
        let detached = self.runtime().plugins().detach_live_operator(
            id,
            self.tsdb(),
            self.runtime().external_sources(),
        );
        ok(json!({ "operatorId": id, "detached": detached }))
    }

    pub(super) fn plugin_status(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        let plugins = self.runtime().plugins();
        ok(json!({
            "plugins": plugins.list_summaries(ws.as_deref()),
            "liveOperators": plugins.list_live_operators(),
            "overlayRevision": self.runtime().external_sources().overlay_revision(),
        }))
    }

    fn attach_live_manifest(
        &self,
        operator_id: String,
        manifest: OperatorManifest,
        manifest_dir: Option<PathBuf>,
        params: &Value,
    ) -> Result<crate::plugins::LiveOperatorStatus, RpcError> {
        let config = params
            .get("config")
            .cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| json!({}));
        let timeout_ms = params["timeoutMs"]
            .as_u64()
            .unwrap_or(5_000)
            .clamp(50, 30_000);
        let from_start = params["fromStart"].as_bool().unwrap_or(false);
        let align = params["alignSignal"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|ref_sig| LiveAlignConfig {
                decoded_waveform_id: params["decodedWaveform"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("can.torque_nm")
                    .to_owned(),
                reference_signal: ref_sig.to_owned(),
                tolerance_ns: params["toleranceNs"].as_i64().unwrap_or(2_000_000),
                watermark_ns: params["watermarkNs"].as_i64().unwrap_or(20_000_000),
                anomaly_threshold: params["threshold"].as_f64().unwrap_or(10.0),
            });
        self.runtime()
            .plugins()
            .attach_live_operator(
                LiveAttachSpec {
                    operator_id,
                    manifest,
                    manifest_dir,
                    config,
                    align,
                    batch_timeout: Duration::from_millis(timeout_ms),
                    from_start,
                },
                Arc::clone(self.tsdb()),
                Arc::clone(self.rtt()),
                Arc::clone(self.runtime().external_sources()),
            )
            .map_err(|e| invalid(&e))
    }
}

/// Shared loader accepting both unified `haltd-plugin.yaml` and legacy `*.manifest.json`.
pub(crate) fn load_operator_or_plugin_manifest(
    path: &std::path::Path,
) -> Result<OperatorManifest, RpcError> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"))
    {
        let pm = PluginManifest::load(path).map_err(|e| invalid(&e.to_string()))?;
        pm.to_operator_manifest()
            .map_err(|e| invalid(&e.to_string()))
    } else {
        OperatorManifest::load(path).map_err(|e| invalid(&e.to_string()))
    }
}
