//! Unified M1b preview runtime integrating launch isolation (P0-05a),
//! single-authority arbitration (P0-05b), and explicit Runs + isolated Views (P0-04).
//!
//! Required for every daemon and DAP connection.

mod actions;
pub mod derived_overlays;
pub mod external_sources;
pub mod hardware;
mod live_ingest;
pub(crate) mod reads;
mod recording;
pub use recording::RecordingStatus;
pub mod run_view;
pub mod runs;
pub(crate) mod streams;
mod tuning;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use haltd_contracts::{Clock, SessionStamp};
use haltd_session::broker::{
    BrokerPhase, ClientRole, ControlBroker, ControlFeedback, RamRange, ReadBudget, RequestId,
    Requester, TargetIdentity,
};
use haltd_session::compat::OperationId;

use crate::launch::{DaemonActivity, LaunchProfile};
use crate::plugins::PluginSupervisor;

pub use actions::PendingActionKind;
pub use external_sources::{
    ExternalByteChannelInfo, ExternalSeriesInfo, ExternalSourceRegistry, LiveDerivedOverlay,
    PushBytesResult, PushSamplesResult, RegisterByteChannelSpec, RegisterSeriesSpec, SourceRole,
    StoredByteChunk,
};
pub use hardware::{
    backend_supported, encode_param_bytes, opened_probe_supported, HardwareExecutor,
    NoHardwareExecutor, ProbeHandleExecutor, ENABLED_BACKENDS,
};
pub use runs::{ExplicitRunStart, RunService, StartedRun};

/// Composed preview-channel runtime owned by a preview daemon and its RPC app.
pub struct V2Runtime {
    profile: LaunchProfile,
    broker: Arc<ControlBroker>,
    runs: RunService,
    external_sources: Arc<ExternalSourceRegistry>,
    plugins: Arc<PluginSupervisor>,
    run_transition: Mutex<()>,
    proposals: tuning::Proposals,
    actions: actions::Actions,
    inspect: Mutex<Option<reads::InspectCache>>,
    hardware: RwLock<Arc<dyn HardwareExecutor>>,
    dap_owner: Mutex<Option<Requester>>,
    internal_req_seq: AtomicU64,
    debug_stop: AtomicU64,
}

impl V2Runtime {
    pub fn new(profile: LaunchProfile, broker: Arc<ControlBroker>) -> Arc<Self> {
        Self::with_hardware(profile, broker, Arc::new(NoHardwareExecutor))
    }

    pub fn with_hardware(
        profile: LaunchProfile,
        broker: Arc<ControlBroker>,
        hardware: Arc<dyn HardwareExecutor>,
    ) -> Arc<Self> {
        Arc::new(Self {
            profile,
            broker,
            runs: RunService::new(),
            external_sources: Arc::new(ExternalSourceRegistry::new()),
            plugins: Arc::new(PluginSupervisor::new()),
            run_transition: Mutex::new(()),
            proposals: tuning::Proposals::default(),
            actions: actions::Actions::default(),
            inspect: Mutex::default(),
            hardware: RwLock::new(hardware),
            dap_owner: Mutex::new(None),
            internal_req_seq: AtomicU64::new(10_000),
            debug_stop: AtomicU64::new(0),
        })
    }

    /// Construct a preview runtime with a default placeholder target identity
    /// (ready for offline history viewing or later session attach).
    pub fn default_for_profile(
        profile: LaunchProfile,
        clock: Option<Arc<dyn Clock>>,
    ) -> Result<Arc<Self>, haltd_session::SessionError> {
        let target = TargetIdentity::new("unattached", "none");
        let ram = vec![RamRange::new(0x2000_0000, 512 * 1024)];
        let budget = ReadBudget::default();
        let broker = match clock {
            Some(c) => ControlBroker::with_clock(target, ram, budget, c)?,
            None => ControlBroker::new(target, ram, budget)?,
        };
        Ok(Self::new(profile, Arc::new(broker)))
    }

    pub fn profile(&self) -> &LaunchProfile {
        &self.profile
    }

    pub(crate) fn publish_debug_stop(&self, stop: Option<haltd_contracts::StopId>) {
        self.debug_stop.store(
            stop.map_or(0, haltd_contracts::StopId::get),
            Ordering::Release,
        );
    }

    pub(crate) fn debug_stop(&self) -> Option<u64> {
        let stop = self.debug_stop.load(Ordering::Acquire);
        (stop != 0).then_some(stop)
    }

    pub fn broker(&self) -> &Arc<ControlBroker> {
        &self.broker
    }

    /// Serialize the multi-step sampler + recorder transition across HTTP, WS
    /// and DAP. Never queue a second request behind an in-flight transition.
    pub(crate) fn try_run_transition(&self) -> Result<std::sync::MutexGuard<'_, ()>, &'static str> {
        self.run_transition
            .try_lock()
            .map_err(|_| "preview Run transition busy")
    }

    pub fn runs(&self) -> &RunService {
        &self.runs
    }

    pub fn external_sources(&self) -> &Arc<ExternalSourceRegistry> {
        &self.external_sources
    }

    pub fn plugins(&self) -> &Arc<PluginSupervisor> {
        &self.plugins
    }

    pub fn hardware(&self) -> Arc<dyn HardwareExecutor> {
        Arc::clone(
            &self
                .hardware
                .read()
                .unwrap_or_else(|poison| poison.into_inner()),
        )
    }

    pub fn set_hardware(&self, executor: Arc<dyn HardwareExecutor>) {
        *self
            .hardware
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = executor;
    }

    pub fn clear_hardware(&self) {
        self.set_hardware(Arc::new(NoHardwareExecutor));
    }

    /// Revoke hardware authority first. In particular a late successful step
    /// or successful socket teardown cannot undo an earlier transport loss.
    pub(crate) fn hardware_lost(&self, reason: &str) {
        let first = self.broker.transport_lost(reason);
        self.retire_hardware(reason, first);
    }

    fn retire_hardware(&self, reason: &str, first: bool) {
        self.hardware().retire();
        self.clear_hardware();
        self.dap_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if first {
            self.runs.note_hardware_loss(reason);
        }
    }

    /// Update verified target identity and plain-RAM bounds when a real session binds.
    pub fn bind_target(&self, target: TargetIdentity, ram_ranges: Vec<RamRange>) {
        self.broker.bind_target(target, ram_ranges);
    }

    /// Enter exclusive stepping transaction (`BrokerPhase::Stepping`) owned by the active DAP client.
    pub fn begin_stepping(&self) -> Result<OperationId, haltd_session::SessionError> {
        let owner = self
            .dap_owner()
            .ok_or(haltd_session::SessionError::NotOwner)?;
        self.broker.begin_stepping(&owner)
    }

    /// Leave `BrokerPhase::Stepping` when the active step or `DetachedRun` finishes or cancels.
    pub fn end_stepping(&self, op_id: OperationId) -> Result<(), haltd_session::SessionError> {
        let owner = self
            .dap_owner()
            .ok_or(haltd_session::SessionError::NotOwner)?;
        self.broker.end_stepping(&owner, op_id)
    }

    /// Enter exclusive Reload (`BrokerPhase::Reloading { flash_blocked: true }`),
    /// revoking all parameter grants/approvals and clearing cached RAM before flashing.
    pub fn begin_reload(&self) -> Result<OperationId, haltd_session::SessionError> {
        let owner = self
            .dap_owner()
            .ok_or(haltd_session::SessionError::NotOwner)?;
        self.broker.begin_reload(&owner)
    }

    /// Finish Reload after flash + reset + rebind succeed, advancing `generation`
    /// and updating verified target identity and RAM bounds.
    pub fn complete_reload(
        &self,
        op: OperationId,
        new_target: TargetIdentity,
        new_ram_ranges: Vec<RamRange>,
    ) -> Result<SessionStamp, haltd_session::SessionError> {
        let owner = self
            .dap_owner()
            .ok_or(haltd_session::SessionError::NotOwner)?;
        let ranges = (!new_ram_ranges.is_empty()).then_some(new_ram_ranges);
        self.broker.complete_reload(&owner, op, new_target, ranges)
    }

    /// Fail closed into `BrokerPhase::RecoveryRequired` when an exclusive Reload fails
    /// after side effects started (preserving `flash_blocked` and revoked grants).
    pub fn fail_reload(&self, op: OperationId, reason: &str) -> bool {
        if !self.broker.fail_reload(op, reason) {
            return false;
        }
        self.retire_hardware(reason, true);
        true
    }

    pub fn is_reloading(&self) -> bool {
        matches!(self.broker.phase(), BrokerPhase::Reloading { .. })
    }

    pub fn is_flashing(&self) -> bool {
        // A late completion must not clear an independent activity bit.
        self.is_reloading()
    }

    /// True ONLY when an explicit independent Run requires keeping the probe alive.
    pub fn has_explicit_run_keepalive(&self) -> bool {
        self.runs.has_active_explicit_run()
    }

    /// Default root directory where preview runs and recordings are stored.
    /// Never writes into stable `.haltd/`.
    pub fn runs_root(&self, workspace: Option<&Path>) -> PathBuf {
        match workspace {
            Some(ws) => ws.join(&self.profile.project_write_dir).join("runs"),
            None => self.profile.cache_dir.join("runs"),
        }
    }

    /// Combine debug-session, explicit-Run, flashing, and flush activity for `/api/identity`.
    pub fn activity(&self, has_controller: bool) -> DaemonActivity {
        DaemonActivity {
            active_debug_session: has_controller || self.broker.owner().is_some(),
            active_recording: self.runs.has_active_explicit_run(),
            flashing: self.is_flashing(),
            flushing_disk: self.runs.is_flushing(),
        }
    }

    /// Claim authentic `ClientRole::Dap` control when a DAP client connects.
    pub fn on_dap_connected(&self, client_id: impl Into<Arc<str>>) -> ControlFeedback {
        let requester = Requester::new(client_id, ClientRole::Dap);
        let req_id = self.next_internal_request_id();
        let fb = self
            .broker
            .claim_control(req_id, requester.clone(), "dap client connected");
        if matches!(
            fb.outcome,
            haltd_session::broker::FeedbackOutcome::ControlClaimed
        ) {
            *self.dap_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some(requester);
        }
        fb
    }

    /// Release `ClientRole::Dap` control when the DAP client disconnects.
    ///
    /// Revokes all DAP-owned parameter grants and pending approvals and advances
    /// `generation`, then returns whether an explicit Run keepalive requires the
    /// probe and active Run to stay alive after DAP exits.
    pub fn on_dap_disconnected(
        &self,
        reason: impl Into<Arc<str>>,
    ) -> (Option<ControlFeedback>, bool) {
        self.disconnect_after_cleanup(reason, None)
    }

    pub(crate) fn disconnect_after_cleanup(
        &self,
        reason: impl Into<Arc<str>>,
        cleanup: Option<OperationId>,
    ) -> (Option<ControlFeedback>, bool) {
        let owner = self
            .dap_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let feedback = owner.map(|dap| {
            let req_id = self.next_internal_request_id();
            self.broker
                .release_after_cleanup(req_id, dap, reason, cleanup)
        });
        let keep_probe_alive = self.has_explicit_run_keepalive();
        (feedback, keep_probe_alive)
    }

    /// Current authenticated DAP owner if connected.
    pub fn dap_owner(&self) -> Option<Requester> {
        self.dap_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn next_internal_request_id(&self) -> RequestId {
        RequestId(self.internal_req_seq.fetch_add(1, Ordering::Relaxed))
    }
}
