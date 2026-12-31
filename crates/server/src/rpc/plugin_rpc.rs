//! Thin JSON-RPC adapters for unified plugin lifecycle & live real-time operators
//! (`plugin.list`, `plugin.enable`, `plugin.disable`, `plugin.attachLive`, `plugin.detachLive`,
//! `plugin.status`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use haltd_operator::{
    create_builtin, DiscoveredPlugin, OperatorManifest, OperatorRuntime, OperatorSessionContext,
    PluginManifest, PluginOrigin, PluginRole,
};
use serde_json::{json, Value};

use crate::plugins::{LiveAlignConfig, LiveAttachSpec};

use super::{invalid, ok, server_error, string_param, App, RpcError, RpcResult};

pub(super) struct ResolvedOperator {
    pub manifest: OperatorManifest,
    pub manifest_dir: Option<PathBuf>,
    pub config: Value,
    channel: Option<u32>,
}

impl ResolvedOperator {
    fn new(
        params: &Value,
        manifest: OperatorManifest,
        manifest_dir: Option<PathBuf>,
    ) -> Result<Self, RpcError> {
        let channel = (!params["channel"].is_null())
            .then(|| super::u32_param(params, "channel"))
            .transpose()?;
        let mut config = params
            .get("config")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if matches!(manifest.runtime, OperatorRuntime::BuiltinRust { .. }) {
            if let Some(ch) = channel {
                let obj = config
                    .as_object_mut()
                    .ok_or_else(|| invalid("builtin config must be an object"))?;
                obj.insert("channel".into(), json!(ch));
            }
        }
        Ok(Self {
            manifest,
            manifest_dir,
            config,
            channel,
        })
    }
}

impl App {
    fn discover_rpc_plugin(&self, params: &Value, id: &str) -> Result<DiscoveredPlugin, RpcError> {
        let plugins = self.runtime().plugins();
        let discovered = plugins
            .discover(self.resolve_workspace(params).as_deref())
            .into_iter()
            .find(|p| p.manifest.id == id)
            .ok_or_else(|| invalid(&format!("unknown plugin {id:?}")))?;
        self.confirm_plugin_digest(params, &discovered)?;
        plugins.refresh_ui_root(&discovered);
        Ok(discovered)
    }

    fn trusted_operator(
        &self,
        plugin: DiscoveredPlugin,
    ) -> Result<(OperatorManifest, Option<PathBuf>), RpcError> {
        if !self.runtime().plugins().is_trusted(&plugin) {
            return Err(invalid(&format!(
                "workspace operator plugin {:?} is untrusted (pass trust=true to pin digest {})",
                plugin.manifest.id, plugin.trust_digest
            )));
        }
        let manifest = plugin
            .manifest
            .to_operator_manifest()
            .map_err(|e| invalid(&e.to_string()))?;
        Ok((manifest, Some(plugin.dir)))
    }

    fn resolve_operator(
        &self,
        params: &Value,
        offline: bool,
    ) -> Result<ResolvedOperator, RpcError> {
        let (manifest, dir) = if let Some(id) = params["pluginId"].as_str() {
            self.trusted_operator(self.discover_rpc_plugin(params, id)?)?
        } else if let Some(name) = params["builtin"].as_str() {
            let op =
                create_builtin(name, &params["config"]).map_err(|e| invalid(&e.to_string()))?;
            (op.manifest(), None)
        } else {
            let path = params["manifestPath"].as_str();
            let python = params["pythonManifestPath"].as_str();
            if let Some(raw) = if offline {
                python.or(path)
            } else {
                path.or(python)
            } {
                let path = PathBuf::from(raw);
                let manifest =
                    self.load_rpc_operator(&path, self.resolve_workspace(params).as_deref())?;
                (manifest, path.parent().map(PathBuf::from))
            } else if offline {
                let manifest: OperatorManifest = serde_json::from_value(params["manifest"].clone())
                    .map_err(|e| invalid(&format!("invalid operator manifest: {e}")))?;
                if !matches!(manifest.runtime, OperatorRuntime::BuiltinRust { .. }) {
                    return Err(invalid("inline operator manifests over HTTP/WS RPC may only run built-in operators"));
                }
                (manifest, params["manifestDir"].as_str().map(PathBuf::from))
            } else {
                return Err(invalid(
                    "plugin.attachLive requires pluginId, builtin, or manifestPath",
                ));
            }
        };
        ResolvedOperator::new(params, manifest, dir)
    }

    pub(super) fn offline_operator(&self, params: &Value) -> Result<ResolvedOperator, RpcError> {
        let mut op = self.resolve_operator(params, true)?;
        if let Some(ch) = op.channel {
            op.manifest.inputs =
                vec![haltd_operator::OperatorInputDecl::ByteStream { channel: Some(ch) }];
        }
        Ok(op)
    }

    fn register_requested_plugin_dir(
        &self,
        params: &Value,
        ws: Option<&std::path::Path>,
    ) -> Result<(), RpcError> {
        let Some(raw) = params["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let resolved = resolve_plugin_search_dir(raw, ws)?;
        self.runtime().plugins().add_search_dir(resolved);
        Ok(())
    }

    pub(super) fn plugin_list(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        self.register_requested_plugin_dir(params, ws.as_deref())?;
        let plugins_mgr = self.runtime().plugins();
        let plugins = plugins_mgr.list_summaries(ws.as_deref());
        let live_operators = plugins_mgr.list_live_operators();
        let search_dirs: Vec<String> = plugins_mgr
            .search_roots(ws.as_deref())
            .into_iter()
            .map(|(p, _)| p.to_string_lossy().into_owned())
            .collect();
        ok(json!({
            "plugins": plugins,
            "liveOperators": live_operators,
            "searchDirs": search_dirs,
        }))
    }

    pub(super) fn plugin_enable(&self, params: &Value) -> RpcResult {
        let ws = self.resolve_workspace(params);
        self.register_requested_plugin_dir(params, ws.as_deref())?;
        let id = string_param(params, "id")?;
        let plugins = self.runtime().plugins();
        let discovered = self.discover_rpc_plugin(params, id)?;
        match discovered.manifest.role {
            PluginRole::Source | PluginRole::Tool => {
                let port = self.runtime().profile().http_port;
                let daemon_url = params["daemonUrl"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
                let mut config_map = BTreeMap::new();
                if let Some(obj) = params["config"].as_object() {
                    for (k, v) in obj {
                        let s = match v {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            Value::Bool(b) => b.to_string(),
                            _ => continue,
                        };
                        config_map.insert(k.clone(), s);
                    }
                }
                let state = plugins
                    .start_process(
                        &discovered,
                        daemon_url,
                        config_map,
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
                let (manifest, dir) = self.trusted_operator(discovered)?;
                let status = self
                    .attach_live_manifest(ResolvedOperator::new(params, manifest, dir)?, params)?;
                ok(json!({
                    "id": id,
                    "role": "operator",
                    "liveOperator": status,
                }))
            }
            PluginRole::Decoder => {
                if !plugins.is_trusted(&discovered) {
                    return Err(invalid("workspace decoder requires explicit trust"));
                }
                *plugins.decoder.lock().unwrap() = Some(Arc::new(discovered));
                ok(json!({"id":id,"role":"decoder","enabled":true}))
            }
            PluginRole::Pack => {
                if !plugins.is_trusted(&discovered) {
                    return Err(invalid("workspace pack requires explicit trust"));
                }
                if discovered.origin == PluginOrigin::Builtin {
                    plugins.set_builtin_enabled(id, true);
                }
                ok(json!({
                    "id": id,
                    "role": "pack",
                    "trusted": true,
                    "enabled": true,
                    "note": "pack plugins are passive data and require no runtime process",
                }))
            }
        }
    }

    pub(super) fn plugin_disable(&self, params: &Value) -> RpcResult {
        let id = string_param(params, "id")?;
        let plugins = self.runtime().plugins();
        let disabled_decoder = plugins
            .decoder
            .lock()
            .unwrap()
            .take_if(|d| d.manifest.id == id)
            .is_some();
        let disabled_builtin = plugins.set_builtin_enabled(id, false);
        let stopped_proc = plugins.stop_process(id, self.tsdb(), self.runtime().external_sources());
        let stopped_op =
            plugins.detach_live_operator(id, self.tsdb(), self.runtime().external_sources());
        ok(json!({
            "id": id,
            "disabledBuiltin": disabled_builtin,"disabledDecoder":disabled_decoder,
            "stoppedProcess": stopped_proc,
            "detachedLiveOperator": stopped_op,
        }))
    }

    /// Attach a built-in Rust or trusted local manifest read-only operator to live streams.
    pub(super) fn plugin_attach_live(&self, params: &Value) -> RpcResult {
        let status = self.attach_live_manifest(self.resolve_operator(params, false)?, params)?;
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

    pub(super) fn plugin_heartbeat(
        &self,
        params: &Value,
        grant: Option<&crate::plugins::PluginTokenGrant>,
    ) -> RpcResult {
        let Some(grant) = grant else {
            return Err(invalid(
                "plugin.heartbeat requires an authenticated _pluginToken",
            ));
        };
        let timeout_ms = params["timeoutMs"]
            .as_u64()
            .filter(|&ms| ms > 0)
            .map(|ms| ms.clamp(50, 300_000));
        let count = self
            .runtime()
            .plugins()
            .record_heartbeat(&grant.plugin_id, true, timeout_ms);
        ok(json!({
            "ok": true,
            "pluginId": grant.plugin_id,
            "heartbeatCount": count,
        }))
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

    pub(crate) fn build_operator_session_context(&self, params: &Value) -> OperatorSessionContext {
        let bound = self.sampler.capture_target();
        let elf_path = params["elfPath"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                bound
                    .as_ref()
                    .map(|t| t.elf.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
            });
        let firmware_digest = bound
            .as_ref()
            .map(|t| t.symbols.hash().to_owned())
            .or_else(|| {
                let d = self.runtime().broker().target().firmware_digest;
                (!d.is_empty() && d.as_ref() != "unknown").then(|| d.to_string())
            });
        let workspace = self
            .resolve_workspace(params)
            .map(|p| p.to_string_lossy().into_owned());
        OperatorSessionContext {
            elf_path,
            firmware_digest,
            workspace,
        }
    }

    fn attach_live_manifest(
        &self,
        op: ResolvedOperator,
        params: &Value,
    ) -> Result<crate::plugins::LiveOperatorStatus, RpcError> {
        let ResolvedOperator {
            manifest,
            manifest_dir,
            config,
            channel: channel_override,
        } = op;
        let plugin_id = manifest.id.clone();
        let operator_id = params["operatorId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| match channel_override {
                Some(ch) => format!("{plugin_id}@ch{ch}"),
                None => plugin_id.clone(),
            });
        let timeout_ms = params["timeoutMs"]
            .as_u64()
            .unwrap_or(5_000)
            .clamp(50, 30_000);
        let from_start = params["fromStart"].as_bool().unwrap_or(false);
        let session_context = self.build_operator_session_context(params);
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
                    plugin_id,
                    manifest,
                    manifest_dir,
                    config,
                    session_context,
                    channel_override,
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

/// Resolve a user-supplied plugin search directory (`~` expansion, workspace/cwd fallback)
/// and fail fast with an actionable message if the directory does not exist.
fn resolve_plugin_search_dir(
    raw: &str,
    workspace: Option<&std::path::Path>,
) -> Result<PathBuf, RpcError> {
    let expanded = if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .ok_or_else(|| invalid("cannot expand '~': HOME is not set"))?;
        let rest = raw.trim_start_matches('~').trim_start_matches(['/', '\\']);
        if rest.is_empty() {
            PathBuf::from(home)
        } else {
            PathBuf::from(home).join(rest)
        }
    } else {
        PathBuf::from(raw)
    };
    let resolved = if expanded.is_absolute() {
        expanded
    } else if let Some(ws) = workspace {
        ws.join(&expanded)
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(&expanded)
    };
    if !resolved.is_dir() {
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| ".".to_owned());
        return Err(invalid(&format!(
            "plugin directory {:?} does not exist (daemon cwd: {:?}; pass an absolute path or ~/...)",
            resolved.display().to_string(),
            cwd
        )));
    }
    Ok(std::fs::canonicalize(&resolved).unwrap_or(resolved))
}

impl App {
    /// Direct paths and discovery must agree on the workspace execution policy.
    pub(super) fn load_rpc_operator(
        &self,
        path: &std::path::Path,
        workspace: Option<&std::path::Path>,
    ) -> Result<OperatorManifest, RpcError> {
        let plugin = PluginManifest::load(path).map_err(|e| invalid(&e.to_string()))?;
        if crate::plugins::is_workspace_path(path, workspace) {
            let digest = plugin
                .trust_digest(path)
                .map_err(|e| invalid(&e.to_string()))?;
            if !self
                .runtime()
                .plugins()
                .digest_is_trusted(&plugin.id, &digest)
            {
                return Err(invalid(
                    "enable the workspace plugin and confirm its digest first",
                ));
            }
        }
        let mut manifest = plugin
            .to_operator_manifest()
            .map_err(|e| invalid(&e.to_string()))?;
        match &mut manifest.runtime {
            OperatorRuntime::PythonSubprocess { python, .. } => *python = None,
            OperatorRuntime::CommandSubprocess { .. } => {
                return Err(invalid(
                    "arbitrary command subprocess operators require a discovered trusted pluginId",
                ))
            }
            OperatorRuntime::BuiltinRust { .. } => {}
        }
        Ok(manifest)
    }

    pub(super) fn confirm_plugin_digest(
        &self,
        params: &Value,
        plugin: &haltd_operator::DiscoveredPlugin,
    ) -> Result<(), RpcError> {
        if params["trust"].as_bool() == Some(true) {
            if params
                .get("trustDigest")
                .is_some_and(|v| v.as_str() != Some(&plugin.trust_digest))
            {
                return Err(invalid(
                    "plugin changed since discovery, review the new digest",
                ));
            }
            self.runtime()
                .plugins()
                .trust_plugin(&plugin.manifest.id, &plugin.trust_digest);
        }
        Ok(())
    }
}
