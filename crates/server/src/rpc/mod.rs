//! JSON-RPC methods of the data channel (DESIGN §6.2).

mod action_rpc;
mod analysis;
pub(crate) mod broker_rpc;
pub(crate) mod data_rpc;
pub(crate) mod entry_gate;
#[cfg(test)]
mod entry_gate_tests;
pub(crate) mod export;
pub(crate) mod plugin_rpc;
mod rtt;
pub(crate) mod runs_rpc;
mod session_ctl;
pub(crate) mod source_rpc;
#[cfg(test)]
mod tests;
mod timeline;
pub(crate) mod tool_rpc;
mod watch_eval;
mod wire;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ::rtt::Rtt;
use haltd_protocol::SessionDisconnectedNotification;
#[cfg(test)]
use haltd_session::broker::ControlBroker;
use sampler::Sampler;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tsdb::Tsdb;

use crate::control::ControlBus;
use crate::diagnose::Diagnostic;
use crate::launch::LaunchProfile;
use crate::runtime::V2Runtime;
use crate::ws::Subscriptions;

use self::watch_eval::CachedSymbolDb;

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const SERVER_ERROR: i64 = -32000;

#[derive(Debug)]
pub(crate) enum Reply {
    Json(Value),
    Binary(Vec<u8>),
}

#[derive(Debug)]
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

fn probe_list(params: &Value) -> RpcResult {
    let include_lan = match params.get("includeLan") {
        Some(v) => v
            .as_bool()
            .ok_or_else(|| invalid("includeLan must be a boolean"))?,
        None => false,
    };
    let timeout_ms = params
        .get("timeoutMs")
        .map(|v| {
            v.as_u64()
                .ok_or_else(|| invalid("timeoutMs must be a non-negative integer"))
        })
        .transpose()?;
    let list = crate::probe_factory::list_probes(include_lan, timeout_ms).map_err(invalid)?;
    ok(json!(list))
}

fn string_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    params[name]
        .as_str()
        .ok_or_else(|| invalid(&format!("{name} must be a string")))
}

fn u32_param(params: &Value, name: &str) -> Result<u32, RpcError> {
    params[name]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| invalid(&format!("{name} must be a u32")))
}

fn i64_param(params: &Value, name: &str) -> Result<i64, RpcError> {
    params[name]
        .as_i64()
        .or_else(|| params[name].as_f64().map(|value| value as i64))
        .ok_or_else(|| invalid(&format!("{name} must be a number")))
}

pub(crate) fn parse_bytes_payload(params: &Value) -> Result<Vec<u8>, RpcError> {
    use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
    if let Some(b64) = params["bytesBase64"].as_str() {
        return BASE64
            .decode(b64)
            .map_err(|e| invalid(&format!("invalid bytesBase64: {e}")));
    }
    if let Some(arr) = params["bytes"].as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            let b = v
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| invalid("bytes elements must be integers in 0..=255"))?;
            out.push(b);
        }
        return Ok(out);
    }
    Err(invalid("missing bytesBase64 or bytes array"))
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

pub struct App {
    sampler: Arc<Sampler>,
    rtt: Arc<Rtt>,
    control: Arc<ControlBus>,
    preview: Arc<V2Runtime>,
    symbol_cache: Mutex<Vec<CachedSymbolDb>>,
    origin_ns: i64,
    clients: Arc<AtomicUsize>,
    change_notify: Arc<Notify>,
    disconnect_events: broadcast::Sender<SessionDisconnectedNotification>,
}

pub(crate) struct CsvExportRequest {
    pub series_ids: Vec<u32>,
    pub t0: i64,
    pub t1: i64,
    pub zoh: bool,
    pub relative_time: bool,
    pub run_dir: Option<PathBuf>,
    pub series_names: Option<Vec<String>>,
}

/// Counts a connected data client for as long as it lives.
pub(crate) struct ClientGuard(Arc<AtomicUsize>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl App {
    pub fn new(sampler: Arc<Sampler>, rtt: Arc<Rtt>, control: Arc<ControlBus>) -> Arc<Self> {
        let root = symbols::paths::cache_root().unwrap_or_else(std::env::temp_dir);
        let profile = LaunchProfile::for_cache_root(&root);
        let runtime = V2Runtime::default_for_profile(profile, None).expect("initialize v2 broker");
        Self::build(sampler, rtt, control, runtime)
    }

    /// Construct an `App` with preview arbitration enabled, blocking all
    /// unbrokered legacy target read/write/control RPCs from bypassing the
    /// [`ControlBroker`].
    #[cfg(test)]
    pub fn with_broker(
        sampler: Arc<Sampler>,
        rtt: Arc<Rtt>,
        control: Arc<ControlBus>,
        broker: Arc<ControlBroker>,
    ) -> Arc<Self> {
        let profile = LaunchProfile::for_cache_root(&std::env::temp_dir().join("haltd-v2-broker"));
        Self::build(sampler, rtt, control, V2Runtime::new(profile, broker))
    }

    pub(crate) fn build(
        sampler: Arc<Sampler>,
        rtt: Arc<Rtt>,
        control: Arc<ControlBus>,
        preview: Arc<V2Runtime>,
    ) -> Arc<Self> {
        let origin_ns = sampler.tsdb().now_ns();
        let change_notify = Arc::new(Notify::new());
        let notify = Arc::clone(&change_notify);
        sampler.tsdb().on_change(Arc::new(move || {
            notify.notify_waiters();
        }));
        let (disconnect_events, _) = broadcast::channel(16);
        Arc::new(Self {
            sampler,
            rtt,
            control,
            preview,
            symbol_cache: Mutex::new(Vec::new()),
            origin_ns,
            clients: Arc::default(),
            change_notify,
            disconnect_events,
        })
    }

    pub(crate) fn subscribe_disconnect_events(
        &self,
    ) -> broadcast::Receiver<SessionDisconnectedNotification> {
        self.disconnect_events.subscribe()
    }

    fn resolve_workspace(&self, params: &Value) -> Option<PathBuf> {
        params["workspace"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.sampler.workspace())
    }

    pub(crate) fn change_notify(&self) -> &Arc<Notify> {
        &self.change_notify
    }

    pub(crate) fn client_count(&self) -> usize {
        self.clients.load(Ordering::SeqCst)
    }

    pub(crate) fn runtime(&self) -> &Arc<V2Runtime> {
        &self.preview
    }

    fn live_view(&self) -> (Arc<dyn tsdb::TimelineView>, i64) {
        (self.tsdb().clone(), self.origin_ns)
    }

    pub(super) fn resolve_timeline_view(
        &self,
        params: &Value,
    ) -> Result<(Arc<dyn tsdb::TimelineView>, i64), RpcError> {
        if let Some(raw) = params.get("viewId").filter(|v| !v.is_null()) {
            let id = raw
                .as_u64()
                .ok_or_else(|| invalid("viewId must be a non-negative integer"))?;
            let view = self
                .runtime()
                .runs()
                .offline_timeline_view(haltd_run::ViewId(id))
                .map_err(server_error)?;
            let origin = view.origin_ns();
            return Ok((view as Arc<dyn tsdb::TimelineView>, origin));
        }
        Ok(self.live_view())
    }

    pub(crate) fn daemon_activity(&self) -> crate::launch::DaemonActivity {
        self.preview.activity(self.control.has_controller())
    }

    pub(crate) fn client_connected(&self) -> ClientGuard {
        self.clients.fetch_add(1, Ordering::SeqCst);
        ClientGuard(self.clients.clone())
    }

    pub(crate) fn control_bus(&self) -> &Arc<ControlBus> {
        &self.control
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
}

/// Unified caller identity resolved before any JSON-RPC or WS binary dispatch.
pub(crate) enum CallerIdentity {
    Client,
    Plugin(crate::plugins::PluginTokenGrant),
    PluginUi,
}

impl App {
    pub(crate) fn resolve_caller_identity(
        &self,
        method: &str,
        params: &Value,
        subscriptions: &Subscriptions,
    ) -> Result<CallerIdentity, RpcError> {
        let ui_plugin = params
            .get("_uiPluginId")
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("invalid _uiPluginId"))
            })
            .transpose()?;
        let provided = params
            .get("_pluginToken")
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("invalid plugin token"))
            })
            .transpose()?;

        // HTTP creates fresh subscriptions per call. WS retains its authenticated
        // identity, including for later requests that omit the token.
        let mut sub = subscriptions.lock().unwrap_or_else(|e| e.into_inner());
        let bound = sub.plugin_token.as_deref();
        if ui_plugin.is_some() && (provided.is_some() || bound.is_some()) {
            return Err(invalid("plugin UI requests cannot carry a plugin token"));
        }
        if let Some(ui_id) = ui_plugin {
            self.runtime()
                .plugins()
                .authorize_ui_rpc(ui_id, method)
                .map_err(|e| invalid(&e))?;
            return Ok(CallerIdentity::PluginUi);
        }
        if provided.is_some() && bound.is_some() && provided != bound {
            return Err(invalid("cannot change plugin identity on this connection"));
        }
        let Some(token) = provided.or(bound) else {
            return Ok(CallerIdentity::Client);
        };
        let grant = self
            .runtime()
            .plugins()
            .authorize_rpc(token, method)
            .map_err(|e| invalid(&e))?;
        if let Some(token) = provided {
            sub.plugin_token = Some(token.to_owned());
        }
        Ok(CallerIdentity::Plugin(grant))
    }

    pub(crate) fn dispatch(
        &self,
        method: &str,
        params: &Value,
        id: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        let caller = self.resolve_caller_identity(method, params, subscriptions)?;
        if matches!(
            method,
            "operator.pair"
                | "workbench.add"
                | "disassembly.window"
                | "debug.status"
                | "debug.locals"
                | "debug.setLocal"
                | "debug.watchpoint"
                | "debug.step"
                | "stream.send"
                | "param.tune"
                | "symbols.write"
                | "control.execute"
                | "approval.decideControl"
                | "approval.grantParam"
                | "approval.decideTool"
                | "approval.decideAction"
                | "svd.list"
                | "svd.read"
        ) {
            {
                let socket = subscriptions.lock().expect("subscription lock");
                let allowed = match method {
                    "workbench.add" => !socket.live_socket, // controller checks a separate ticket
                    "operator.pair" => socket.live_socket,
                    _ => socket.live_socket && socket.operator.upgrade().is_some(),
                };
                if !matches!(caller, CallerIdentity::Client) || !allowed {
                    return Err(invalid(if method == "workbench.add" {
                        "requires a local workbench client"
                    } else {
                        "requires a paired WebSocket client"
                    }));
                }
            }
            if self.runtime().broker().phase() != haltd_session::broker::BrokerPhase::Idle {
                return Err(invalid("controller busy"));
            }
            return self
                .control_bus()
                .operator(method, params, subscriptions)
                .map(Reply::Json)
                .map_err(RpcError::from_diagnostic);
        }
        let grant = match caller {
            CallerIdentity::Plugin(g) => Some(g),
            CallerIdentity::Client | CallerIdentity::PluginUi => None,
        };
        let scoped;
        let params = if let Some(grant) = grant.as_ref() {
            scoped = self.scope_plugin_params(method, params, grant)?;
            &scoped
        } else {
            params
        };
        match method {
            "session.status" => self.session_status(),
            "session.stats" if params["includeCalls"] != true => ok(self.sampler.stats_json()),
            "project.discover" => self.project_discover(params),
            "svd.resolve" => self.svd_resolve(params),
            "paths.info" => self.paths_info(),
            "probe.list" => probe_list(params),
            "devices.list" => self.devices_list(params),
            "target.describe" => self.target_describe(params),
            "target.confirmFlashAlgorithm" => self.target_confirm_flash_algorithm(params),
            "symbols.complete" => self.symbols_complete(params),
            "symbols.inspect" => self.symbols_inspect(params, id),
            "symbols.resolve" => self.symbols_resolve(params),
            "symbols.list" => self.symbols_list(params),
            "symbols.sizes" => self.symbols_sizes(params),
            "symbols.memoryMap" => self.symbols_memory_map(params),
            "timeline.presets.list" => self.timeline_presets_list(params),
            "timeline.list" => self.timeline_list(),
            "timeline.rate" => ok(json!(self.sampler.rate())),
            "timeline.query" => self.query(params, id),
            "timeline.stats" => self.timeline_stats(params),
            "timeline.search" => self.timeline_search(params),
            "analysis.spectrum" => self.analysis_spectrum(params, id),
            "timeline.subscribe" => self.timeline_subscribe(params, subscriptions),
            "timeline.unsubscribe" => self.timeline_unsubscribe(params, subscriptions),
            "events.query" => self.events(params),
            "rtt.status" => ok(json!(self.rtt.status())),
            "rtt.channels" => ok(json!({"channels": self.rtt.channels()})),
            "rtt.signals" => ok(json!({"signals": self.rtt.signals()})),
            "rtt.subscribe" => self.rtt_subscribe(params, subscriptions),
            "rtt.unsubscribe" => self.rtt_unsubscribe(params, subscriptions),
            "rtt.read" => self.rtt_read(params),
            "export.csv" => self.record_export(params),
            "project.patch" => self.project_patch(params),
            "svd.fetch" => self.svd_fetch(params),
            "probe.select" => self.probe_select(params),
            "timeline.presets.save" => self.timeline_presets_save(params),
            "timeline.presets.delete" => self.timeline_presets_delete(params),
            "timeline.presets.rename" => self.timeline_presets_rename(params),
            "timeline.presets.setActive" => self.timeline_presets_set_active(params),
            "timeline.presets.appendSignals" => self.timeline_presets_append_signals(params),
            "timeline.presets.removeSignal" => self.timeline_presets_remove_signal(params),
            "visualizers.reload" => self.visualizers_reload(params),
            "timeline.update" => self.timeline_update(params),
            "timeline.push" => self.timeline_push(params),
            "source.register" => self.source_register(params),
            "source.unregister" => self.source_unregister(params, grant.as_ref()),
            "source.list" => self.source_list(),
            "source.pushBytes" => self.source_push_bytes(params, grant.as_ref()),
            "source.readBytes" => self.source_read_bytes(params),
            "source.subscribeBytes" => self.source_subscribe_bytes(params, subscriptions),
            "source.unsubscribeBytes" => self.source_unsubscribe_bytes(params, subscriptions),
            "source.derivedOverlays" => self.source_derived_overlays(params),
            "plugin.list" => self.plugin_list(params),
            "plugin.enable" => self.plugin_enable(params),
            "plugin.disable" => self.plugin_disable(params),
            "plugin.attachLive" => self.plugin_attach_live(params),
            "plugin.detachLive" => self.plugin_detach_live(params),
            "plugin.heartbeat" => self.plugin_heartbeat(params, grant.as_ref()),
            "plugin.status" => self.plugin_status(params),
            "rtt.plot" => self.rtt_plot(params),
            "rtt.unplot" => self.rtt_unplot(params),
            "broker.status" => self.preview_status(),
            "broker.messages" => self.preview_messages(params),
            "control.claim" => self.preview_control_claim(params, id),
            "control.handoff" => self.preview_control_handoff(params, id),
            "control.release" => self.preview_control_release(params, id),
            "control.request" => self.preview_control_request(params, id),
            "control.decide" => self.preview_control_decide(params),
            "param.request" => self.preview_param_request(params),
            "param.grant" => self.preview_param_grant(params, id),
            "param.write" => self.preview_param_write(params, id),
            "read.published" => self.preview_read_published(params, id),
            "read.truthy" => self.preview_read_truthy(params, id),
            "read.ram" => self.preview_read_ram(params, id),
            "read.fault" => self.preview_read_fault(params, id),
            "read.tasks" => self.preview_read_tasks(params, id),
            "read.stackDump" => self.preview_read_stack_dump(),
            "action.request" => self.preview_action_request(params),
            "action.status" => self.preview_action_status(params),
            "run.start" => self.preview_run_start(params),
            "run.append" => self.preview_run_append(params),
            "run.pin" => self.preview_run_pin(params),
            "run.stop" => self.preview_run_stop(params, params["stopSampling"] == true),
            "run.status" => self.preview_run_status(),
            "run.list" => self.preview_run_list(params),
            "run.summary" => self.preview_run_summary(params),
            "view.open" => self.preview_view_open(params),
            "view.snapshot" => self.preview_view_snapshot(params),
            "view.close" => self.preview_view_close(params),
            "plan.admit" => self.preview_plan_admit(params),
            "plan.apply" => self.preview_plan_apply(params),
            "run.appendRtt" => self.preview_run_append_rtt(params),
            "run.reanchorClock" => self.preview_run_reanchor_clock(params),
            "run.recordFault" => self.preview_run_record_fault(params),
            "bundle.export" => self.preview_bundle_export(params),
            "bundle.inspect" => self.preview_bundle_inspect(params),
            "analyze.operator" => self.preview_analyze_operator(params),
            "analyze.diff" => self.preview_analyze_diff(params),
            "tool.manifest" => self.preview_tool_manifest(params),
            "tool.request" => self.preview_tool_request(params, id),
            "tool.decide" => self.preview_tool_decide(params),
            "tool.step" => self.preview_tool_step(params, id),
            "tool.cancel" => self.preview_tool_cancel(params, id),
            "tool.finish" => self.preview_tool_finish(params, id),
            "tool.processExit" => self.preview_tool_process_exit(params, id),
            "pack.matrix" => self.preview_pack_matrix(),
            "pack.validate" => self.preview_pack_validate(params),
            _ => self.reject_unknown_method(method, params, id),
        }
    }
}
