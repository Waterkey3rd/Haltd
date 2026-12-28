//! JSON-RPC methods of the data channel (DESIGN §6.2).

mod analysis;
pub(crate) mod entry_gate;
#[cfg(test)]
mod entry_gate_tests;
pub(crate) mod export;
pub(crate) mod preview_data;
pub(crate) mod preview_rpc;
pub(crate) mod preview_runs;
pub(crate) mod preview_tool;
mod recording;
mod rtt;
mod session_ctl;
#[cfg(test)]
mod tests;
mod timeline;
mod watch_eval;
mod wire;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use ::rtt::Rtt;
use haltd_protocol::{RecordingStateNotification, SessionDisconnectedNotification};
#[cfg(test)]
use haltd_session::broker::ControlBroker;
use sampler::Sampler;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tsdb::{Recorder, RollingRecorder, Tsdb};

use crate::control::{Control, ControlBus};
use crate::diagnose::Diagnostic;
#[cfg(test)]
use crate::launch::{Channel, LaunchProfile};
use crate::preview::PreviewRuntime;
use crate::ws::Subscriptions;

use self::recording::PlaybackSession;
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
    preview: Option<Arc<PreviewRuntime>>,
    recorder: Mutex<Option<Recorder>>,
    rolling: Mutex<Option<RollingRecorder>>,
    playback: Mutex<Option<PlaybackSession>>,
    last_recording: Mutex<Option<PathBuf>>,
    symbol_cache: Mutex<Vec<CachedSymbolDb>>,
    origin_ns: i64,
    clients: Arc<AtomicUsize>,
    change_notify: Arc<Notify>,
    record_events: broadcast::Sender<RecordingStateNotification>,
    disconnect_events: broadcast::Sender<SessionDisconnectedNotification>,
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

impl App {
    pub fn new(sampler: Arc<Sampler>, rtt: Arc<Rtt>, control: Arc<ControlBus>) -> Arc<Self> {
        Self::build(sampler, rtt, control, None)
    }

    /// Construct an `App` with preview arbitration enabled, blocking all
    /// unbrokered legacy target read/write/control RPCs from bypassing the
    /// [`ControlBroker`].
    #[cfg(test)]
    pub fn with_preview_broker(
        sampler: Arc<Sampler>,
        rtt: Arc<Rtt>,
        control: Arc<ControlBus>,
        broker: Arc<ControlBroker>,
    ) -> Arc<Self> {
        let profile = LaunchProfile::for_channel(
            Channel::Preview,
            &std::env::temp_dir().join("haltd-preview-broker"),
        );
        Self::build(
            sampler,
            rtt,
            control,
            Some(PreviewRuntime::new(profile, broker)),
        )
    }

    pub(crate) fn build(
        sampler: Arc<Sampler>,
        rtt: Arc<Rtt>,
        control: Arc<ControlBus>,
        preview: Option<Arc<PreviewRuntime>>,
    ) -> Arc<Self> {
        let origin_ns = sampler.tsdb().now_ns();
        let change_notify = Arc::new(Notify::new());
        let notify = Arc::clone(&change_notify);
        sampler.tsdb().on_change(Arc::new(move || {
            notify.notify_waiters();
        }));
        let (record_events, _) = broadcast::channel(16);
        let (disconnect_events, _) = broadcast::channel(16);
        Arc::new(Self {
            sampler,
            rtt,
            control,
            preview,
            recorder: Mutex::new(None),
            rolling: Mutex::new(None),
            playback: Mutex::new(None),
            last_recording: Mutex::new(None),
            symbol_cache: Mutex::new(Vec::new()),
            origin_ns,
            clients: Arc::default(),
            change_notify,
            record_events,
            disconnect_events,
        })
    }

    pub(crate) fn subscribe_record_events(
        &self,
    ) -> broadcast::Receiver<RecordingStateNotification> {
        self.record_events.subscribe()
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

    pub(crate) fn preview(&self) -> Option<&Arc<PreviewRuntime>> {
        self.preview.as_ref()
    }

    pub(crate) fn daemon_activity(&self) -> crate::launch::DaemonActivity {
        let legacy_recording = self.recorder.lock().ok().is_some_and(|g| g.is_some())
            || self.rolling.lock().ok().is_some_and(|g| g.is_some());
        if let Some(preview) = &self.preview {
            return preview.activity(self.control.has_controller(), legacy_recording);
        }
        crate::launch::DaemonActivity {
            active_debug_session: self.control.has_controller(),
            active_recording: legacy_recording,
            flashing: false,
            flushing_disk: false,
        }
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

    fn control(&self, command: Control) -> RpcResult {
        let (reply, result) = mpsc::channel();
        self.control.send(command, reply);
        match result.recv() {
            Ok(Ok(value)) => ok(value),
            Ok(Err(diag)) => Err(RpcError::from_diagnostic(diag)),
            Err(_) => Err(server_error("the debug session ended")),
        }
    }
}

use entry_gate::RpcAccessClass::*;
use haltd_session::broker::UnprotectedEntry::*;

// Keep the access policy next to the handler. The match and audit inventory
// are generated from the same rows; no second string lookup on the hot path.
macro_rules! rpc_routes {
    ($app:ident, $method:ident, $params:ident, $id:ident, $subscriptions:ident;
        $( $class:expr => { $( $name:literal => $handler:expr, )+ } )+
    ) => {
        #[cfg(test)]
        const ALL_RPC_METHODS: &[(&str, entry_gate::RpcAccessClass)] = &[
            $($( ($name, $class), )+)+
        ];

        impl App {
            pub(crate) fn dispatch(
                &$app, $method: &str, $params: &Value, $id: &Value, $subscriptions: &Subscriptions,
            ) -> RpcResult {
                match $method {
                    $($( $name => {
                        $app.check_preview_entry_gate($class, $method, $params, $id)?;
                        $handler
                    }, )+)+
                    other => Err(RpcError::method_not_found(format!("unknown method {other:?}"))),
                }
            }
        }
    };
}

rpc_routes! {
    self, method, params, id, subscriptions;
    ReadOnlyLocal => {
        "session.status" => self.session_status(),
        "session.stats" => self.session_stats(params),
        "project.discover" => self.project_discover(params),
        "svd.resolve" => self.svd_resolve(params),
        "paths.info" => self.paths_info(),
        "probe.list" => probe_list(params),
        "devices.list" => self.devices_list(params),
        "target.describe" => self.target_describe(params),
        "symbols.complete" => self.symbols_complete(params),
        "symbols.inspect" => self.symbols_inspect(params),
        "symbols.resolve" => self.symbols_resolve(params),
        "symbols.list" => self.symbols_list(params),
        "symbols.sizes" => self.symbols_sizes(params),
        "symbols.memoryMap" => self.symbols_memory_map(params),
        "watch.list" => ok(json!(self.sampler.watch_list())),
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
        "record.saveHlrec" => self.record_save_hlrec(params),
        "record.export" => self.record_export(params),
    }
    StableRecording => {
        "record.status" => self.record_status(params),
        "record.list" => self.record_list(params),
        "record.open" => self.record_open(params),
        "record.close" => self.record_close(),
        "record.saveRolling" => self.record_save_rolling(params),
        "record.delete" => self.record_delete(params),
        "record.start" => self.record_start(params),
        "record.stop" => self.record_stop(),
    }
    WorkspaceConfigWrite => {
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
    }
    DirectTargetRead(UnbrokeredSamplingPlan) => {
        "watch.add" => self.watch_add(params),
        "watch.modify" => self.watch_modify(params),
        "watch.expand" => self.watch_expand(params),
    }
    LocalViewOrRecordControl => {
        "watch.remove" => self.watch_remove(params),
        "watch.collapse" => self.watch_collapse(params),
        "watch.setRate" => self.watch_set_rate(params),
        "timeline.update" => self.timeline_update(params),
        "rtt.plot" => self.rtt_plot(params),
        "rtt.unplot" => self.rtt_unplot(params),
    }
    DirectTargetWrite(UnbrokeredWatchWrite) => {
        "watch.write" => self.watch_write(params),
    }
    DirectRunControl(UnbrokeredSamplingPlan) => {
        "timeline.add" => self.timeline_add(params),
        "timeline.remove" => self.timeline_remove(params),
        "timeline.clear" => self.timeline_clear(),
        "timeline.applyBatch" => self.timeline_apply_batch(params),
        "timeline.setRate" => self.timeline_set_rate(params),
    }
    DirectTargetWrite(RttDownlinkWrite) => {
        "rtt.write" => self.rtt_write(params),
    }
    DirectTargetRead(UnbrokeredEvalRead) => {
        "eval.read" => self.eval_read(params),
        "eval.readBatch" => self.eval_read_batch(params),
        "eval.truthy" => self.eval_truthy(params),
    }
    DirectTargetWrite(UnbrokeredEvalWrite) => {
        "eval.write" => self.eval_write(params),
    }
    DirectRunControl(UnbrokeredControl) => {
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
        "target.breakAt" => self.target_break_at(params),
    }
    DirectRunControl(UnbrokeredReload) => {
        "flash.reload" => self.control(Control::Reload {
            elf: params["elf"].as_str().map(PathBuf::from),
            halt: params["halt"].as_bool().unwrap_or(false),
        }),
    }
    BrokeredPreview => {
        "preview.status" => self.preview_status(),
        "preview.control.claim" => self.preview_control_claim(params, id),
        "preview.control.handoff" => self.preview_control_handoff(params, id),
        "preview.control.release" => self.preview_control_release(params, id),
        "preview.control.request" => self.preview_control_request(params, id),
        "preview.control.decide" => self.preview_control_decide(params),
        "preview.param.request" => self.preview_param_request(params),
        "preview.param.grant" => self.preview_param_grant(params, id),
        "preview.param.write" => self.preview_param_write(params, id),
        "preview.read.published" => self.preview_read_published(params, id),
        "preview.read.ram" => self.preview_read_ram(params, id),
        "preview.run.start" => self.preview_run_start(params),
        "preview.run.append" => self.preview_run_append(params),
        "preview.run.pin" => self.preview_run_pin(params),
        "preview.run.stop" => self.preview_run_stop(params, false),
        "preview.run.status" => self.preview_run_status(),
        "preview.run.list" => self.preview_run_list(params),
        "preview.run.summary" => self.preview_run_summary(params),
        "preview.view.open" => self.preview_view_open(params),
        "preview.view.snapshot" => self.preview_view_snapshot(params),
        "preview.view.close" => self.preview_view_close(params),
        "preview.plan.admit" => self.preview_plan_admit(params),
        "preview.plan.apply" => self.preview_plan_apply(params),
        "preview.run.appendRtt" => self.preview_run_append_rtt(params),
        "preview.run.reanchorClock" => self.preview_run_reanchor_clock(params),
        "preview.run.recordFault" => self.preview_run_record_fault(params),
        "preview.bundle.export" => self.preview_bundle_export(params),
        "preview.bundle.inspect" => self.preview_bundle_inspect(params),
        "preview.analyze.operator" => self.preview_analyze_operator(params),
        "preview.analyze.diff" => self.preview_analyze_diff(params),
        "preview.tool.manifest" => self.preview_tool_manifest(params),
        "preview.tool.request" => self.preview_tool_request(params, id),
        "preview.tool.decide" => self.preview_tool_decide(params),
        "preview.tool.step" => self.preview_tool_step(params, id),
        "preview.tool.cancel" => self.preview_tool_cancel(params, id),
        "preview.tool.finish" => self.preview_tool_finish(params, id),
        "preview.tool.processExit" => self.preview_tool_process_exit(params, id),
        "preview.pack.matrix" => self.preview_pack_matrix(),
        "preview.pack.validate" => self.preview_pack_validate(params),
    }
}
