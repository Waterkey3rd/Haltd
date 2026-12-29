//! Unified plugin supervisor (`haltd-plugin.yaml` discovery, trust pinning, token gate,
//! long-lived `source`/`tool` process supervision, live `operator` attachment, and UI asset lookup).

mod live_join;
pub mod live_op;
mod process;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use haltd_operator::{
    discover_plugins, DiscoveredPlugin, OperatorInputDecl, PluginConfigField, PluginManifest,
    PluginOrigin, PluginPermission, PluginRole, PluginUiDecl, PluginUiSlot, PLUGIN_SCHEMA_VERSION,
};
use haltd_session::broker::ControlBroker;
use process::{required_permission_for_rpc, resolve_plugin_command, supervise_child_loop};
use rtt::Rtt;
use serde::Serialize;
use tsdb::Tsdb;

use crate::runtime::{ExternalSourceRegistry, SourceRole};

pub use live_op::{
    LiveAlignConfig, LiveAttachSpec, LiveOperatorHandle, LiveOperatorStatus, RunServiceProxy,
};

pub const BUILTIN_FFT_PLUGIN_ID: &str = "haltd.builtin.fft";

/// Host-owned read-only RPC allowlist for sandboxed plugin UI iframes.
/// Manifest `ui.allowedRpcs` may only narrow this set, never expand it.
pub const HOST_UI_ALLOWED_RPCS: &[&str] = &[
    "timeline.list",
    "timeline.query",
    "analysis.spectrum",
    "source.list",
    "source.derivedOverlays",
];

pub fn is_host_ui_rpc_allowed(method: &str) -> bool {
    HOST_UI_ALLOWED_RPCS.contains(&method)
}

#[derive(Clone, Debug)]
struct UiPanelEntry {
    root: PathBuf,
    allowed_rpcs: Vec<String>,
    is_builtin: bool,
    workspace_manifest: Option<PathBuf>,
}

/// Granted bearer token binding one plugin process to its declared role & permissions.
#[derive(Clone, Debug)]
pub struct PluginTokenGrant {
    pub(crate) requester_id: String,
    pub plugin_id: String,
    pub role: PluginRole,
    pub permissions: BTreeSet<PluginPermission>,
}

impl PluginTokenGrant {
    pub(crate) fn data_role(&self) -> SourceRole {
        if self.role == haltd_operator::PluginRole::Operator {
            SourceRole::Derived
        } else {
            SourceRole::Source
        }
    }

    pub(crate) fn check_owner(&self, owner: Option<&str>, role: SourceRole) -> Result<(), String> {
        if owner == Some(&self.plugin_id) && role == self.data_role() {
            Ok(())
        } else {
            Err("plugin does not own this data stream".into())
        }
    }
}

/// Lifecycle state reported by `plugin.list` / `plugin.status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PluginRunState {
    Stopped,
    Running { restarts: u32 },
    Crashed { restarts: u32, last_error: String },
}

/// Public summary of one discovered plugin.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub role: PluginRole,
    pub archs: Vec<String>,
    pub description: String,
    pub origin: PluginOrigin,
    pub dir: String,
    pub trust_digest: String,
    pub trusted: bool,
    pub permissions: Vec<PluginPermission>,
    pub inputs: Vec<OperatorInputDecl>,
    pub config_schema: Vec<PluginConfigField>,
    pub active_config: BTreeMap<String, String>,
    pub halts_target: bool,
    pub enabled: bool,
    pub run_state: PluginRunState,
    pub heartbeat_count: u64,
    pub last_heartbeat_age_ms: Option<u64>,
    pub live_operator: Option<LiveOperatorStatus>,
    pub ui_title: Option<String>,
    pub ui_url: Option<String>,
    pub ui_slot: Option<PluginUiSlot>,
    pub ui_allowed_rpcs: Vec<String>,
}

pub(super) struct HeartbeatTracker {
    pub(super) last_seen: Mutex<Instant>,
    pub(super) count: AtomicU64,
    /// Optional watchdog deadline in milliseconds (0 = disabled).
    pub(super) timeout_ms: AtomicU64,
}

impl HeartbeatTracker {
    pub(super) fn new(timeout_ms: Option<u64>) -> Self {
        Self {
            last_seen: Mutex::new(Instant::now()),
            count: AtomicU64::new(0),
            timeout_ms: AtomicU64::new(timeout_ms.unwrap_or(0)),
        }
    }

    pub(super) fn touch(&self, explicit: bool, timeout_override_ms: Option<u64>) -> u64 {
        *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        if let Some(ms) = timeout_override_ms {
            self.timeout_ms.store(ms, Ordering::Relaxed);
        }
        if explicit {
            self.count.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            self.count.load(Ordering::Relaxed)
        }
    }

    pub(super) fn reset_clock(&self) {
        *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    pub(super) fn is_timed_out(&self) -> Option<u64> {
        let limit = self.timeout_ms.load(Ordering::Relaxed);
        if limit == 0 {
            return None;
        }
        let elapsed = self
            .last_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            .as_millis() as u64;
        (elapsed > limit).then_some(limit)
    }

    pub(super) fn snapshot(&self) -> (u64, Option<u64>) {
        let count = self.count.load(Ordering::Relaxed);
        let age_ms = (count > 0).then(|| {
            self.last_seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .elapsed()
                .as_millis() as u64
        });
        (count, age_ms)
    }
}

struct ManagedProcess {
    config: BTreeMap<String, String>,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<PluginRunState>>,
    heartbeat: Arc<HeartbeatTracker>,
    thread: Option<JoinHandle<()>>,
}

impl ManagedProcess {
    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

type TokenRegistry = Arc<RwLock<BTreeMap<String, PluginTokenGrant>>>;

/// Explicit search paths or direct manifest paths can point inside a workspace.
pub(crate) fn is_workspace_path(path: &Path, workspace: Option<&Path>) -> bool {
    fn under_plugins(p: &Path) -> bool {
        p.ancestors().any(|dir| dir.ends_with(".haltd/plugins"))
    }
    if under_plugins(path) || path.canonicalize().is_ok_and(|p| under_plugins(&p)) {
        return true;
    }
    let Some(ws) = workspace else {
        return false;
    };
    if path.starts_with(ws) {
        return true;
    }
    match (path.canonicalize(), ws.canonicalize()) {
        (Ok(cp), Ok(cw)) => cp.starts_with(cw),
        _ => false,
    }
}

/// Central plugin lifecycle manager owned by [`crate::runtime::V2Runtime`].
pub struct PluginSupervisor {
    extra_roots: Mutex<Vec<PathBuf>>,
    /// Maps `plugin_id -> pinned blake3 trust_digest` for workspace plugins confirmed by the user.
    trusted_digests: Mutex<BTreeMap<String, String>>,
    /// Built-in plugins explicitly disabled by the user (e.g. replacing default FFT).
    disabled_builtins: Mutex<BTreeSet<String>>,
    tokens: TokenRegistry,
    processes: Mutex<BTreeMap<String, ManagedProcess>>,
    live_operators: Mutex<BTreeMap<String, LiveOperatorHandle>>,
    /// Cached UI roots for `/plugins/<id>/ui/*` serving and server-side UI RPC checks.
    ui_roots: RwLock<BTreeMap<String, UiPanelEntry>>,
}

impl Default for PluginSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginSupervisor {
    pub fn new() -> Self {
        let mut ui_roots = BTreeMap::new();
        for b in builtin_plugins() {
            if let Some(panel) = &b.manifest.ui {
                let allowed_rpcs = panel
                    .allowed_rpcs
                    .iter()
                    .filter(|m| is_host_ui_rpc_allowed(m))
                    .cloned()
                    .collect();
                ui_roots.insert(
                    b.manifest.id.clone(),
                    UiPanelEntry {
                        root: PathBuf::from(&panel.entry),
                        allowed_rpcs,
                        is_builtin: true,
                        workspace_manifest: None,
                    },
                );
            }
        }
        Self {
            extra_roots: Mutex::new(Vec::new()),
            trusted_digests: Mutex::new(BTreeMap::new()),
            disabled_builtins: Mutex::new(BTreeSet::new()),
            tokens: TokenRegistry::default(),
            processes: Mutex::new(BTreeMap::new()),
            live_operators: Mutex::new(BTreeMap::new()),
            ui_roots: RwLock::new(ui_roots),
        }
    }

    pub fn set_builtin_enabled(&self, plugin_id: &str, enabled: bool) -> bool {
        if !builtin_plugins().iter().any(|b| b.manifest.id == plugin_id) {
            return false;
        }
        let mut disabled = self
            .disabled_builtins
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if enabled {
            disabled.remove(plugin_id);
        } else {
            disabled.insert(plugin_id.to_owned());
        }
        true
    }

    pub fn is_builtin_disabled(&self, plugin_id: &str) -> bool {
        self.disabled_builtins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(plugin_id)
    }

    pub fn add_search_dir(&self, dir: PathBuf) {
        let mut roots = self.extra_roots.lock().unwrap_or_else(|e| e.into_inner());
        if !roots.contains(&dir) {
            roots.push(dir);
        }
    }

    /// Return active plugin search roots (user, bundled/installed, workspace, and explicit dirs).
    pub fn search_roots(&self, workspace: Option<&Path>) -> Vec<(PathBuf, PluginOrigin)> {
        let mut roots: Vec<(PathBuf, PluginOrigin)> = Vec::new();
        let mut push_unique = |path: PathBuf, origin: PluginOrigin| {
            if !roots.iter().any(|(existing, _)| existing == &path) {
                roots.push((path, origin));
            }
        };
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            push_unique(
                PathBuf::from(home)
                    .join(".config")
                    .join("haltd")
                    .join("plugins"),
                PluginOrigin::User,
            );
        }
        for dir in bundled_plugins_dirs() {
            push_unique(dir, PluginOrigin::User);
        }
        if let Some(ws) = workspace {
            push_unique(ws.join(".haltd").join("plugins"), PluginOrigin::Workspace);
        }
        for dir in self
            .extra_roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            push_unique(dir.clone(), PluginOrigin::Explicit);
        }
        roots
    }

    /// Discover all valid `haltd-plugin.yaml` plugins across user, bundled, workspace, and extra dirs.
    pub fn discover(&self, workspace: Option<&Path>) -> Vec<DiscoveredPlugin> {
        let roots = self.search_roots(workspace);
        let raw_discovered = discover_plugins(&roots);
        // Deduplicate by plugin id (first-seen wins: User/Bundled/Workspace/Explicit order).
        let mut seen_ids = BTreeSet::new();
        let mut discovered = Vec::with_capacity(raw_discovered.len());
        for mut item in raw_discovered {
            if is_workspace_path(&item.manifest_path, workspace) {
                item.origin = PluginOrigin::Workspace;
            }
            if let Some(panel) = &mut item.manifest.ui {
                panel
                    .allowed_rpcs
                    .retain(|method| is_host_ui_rpc_allowed(method));
            }
            if seen_ids.insert(item.manifest.id.clone()) {
                discovered.push(item);
            }
        }
        // Include built-in plugins unless shadowed by an explicit user/workspace plugin with the same id.
        for builtin in builtin_plugins() {
            if !seen_ids.contains(&builtin.manifest.id) {
                discovered.insert(0, builtin);
            }
        }
        // Refresh cached UI roots for discovered plugins.
        for d in &discovered {
            self.refresh_ui_root(d);
        }
        discovered
    }

    /// Synchronize one plugin's cached UI entry after discovery or trust confirmation.
    pub fn refresh_ui_root(&self, d: &DiscoveredPlugin) {
        let mut ui = self.ui_roots.write().unwrap_or_else(|e| e.into_inner());
        ui.remove(&d.manifest.id);
        if !self.is_trusted(d) {
            return;
        }
        if let Some(panel) = &d.manifest.ui {
            let root = if panel.entry.starts_with("builtin://") {
                PathBuf::from(&panel.entry)
            } else {
                d.dir.join(&panel.entry)
            };
            let allowed_rpcs = panel
                .allowed_rpcs
                .iter()
                .filter(|m| is_host_ui_rpc_allowed(m))
                .cloned()
                .collect();
            ui.insert(
                d.manifest.id.clone(),
                UiPanelEntry {
                    root,
                    allowed_rpcs,
                    is_builtin: d.origin == PluginOrigin::Builtin,
                    workspace_manifest: (d.origin == PluginOrigin::Workspace)
                        .then(|| d.manifest_path.clone()),
                },
            );
        }
    }

    /// Look up the static asset root and allowed RPC list for a plugin's sandboxed UI panel.
    ///
    /// Re-verifies built-in enabled state and workspace on-disk digest before granting access.
    pub fn ui_panel_root(&self, plugin_id: &str) -> Option<(PathBuf, Vec<String>)> {
        let entry = self
            .ui_roots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id)
            .cloned()?;
        if entry.is_builtin && self.is_builtin_disabled(plugin_id) {
            return None;
        }
        if let Some(manifest_path) = &entry.workspace_manifest {
            let manifest = PluginManifest::load(manifest_path).ok()?;
            let digest = manifest.trust_digest(manifest_path).ok()?;
            if !self.digest_is_trusted(plugin_id, &digest) {
                return None;
            }
        }
        Some((entry.root, entry.allowed_rpcs))
    }

    /// Independently authorize an RPC request forwarded on behalf of a plugin UI iframe.
    pub fn authorize_ui_rpc(&self, plugin_id: &str, method: &str) -> Result<(), String> {
        let (_, allowed) = self
            .ui_panel_root(plugin_id)
            .ok_or_else(|| format!("plugin UI {plugin_id:?} is disabled, unknown, or untrusted"))?;
        if !is_host_ui_rpc_allowed(method) || !allowed.iter().any(|m| m == method) {
            return Err(format!(
                "plugin UI {plugin_id:?} is not permitted to invoke RPC {method:?}"
            ));
        }
        Ok(())
    }

    /// Record explicit human trust pinned to the plugin's current `blake3` digest.
    pub fn trust_plugin(&self, plugin_id: &str, trust_digest: &str) {
        self.trusted_digests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(plugin_id.to_owned(), trust_digest.to_owned());
    }

    /// True if plugin is eligible to execute (user/explicit plugins or digest-pinned workspace plugins).
    pub fn is_trusted(&self, plugin: &DiscoveredPlugin) -> bool {
        if plugin.origin != PluginOrigin::Workspace {
            return true;
        }
        self.digest_is_trusted(&plugin.manifest.id, &plugin.trust_digest)
    }

    pub(crate) fn digest_is_trusted(&self, plugin_id: &str, digest: &str) -> bool {
        self.trusted_digests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id)
            .is_some_and(|pinned| pinned == digest)
    }

    /// Mint a bearer token for a plugin process and register its permission grant.
    pub fn issue_token(&self, manifest: &PluginManifest) -> String {
        Self::mint_grant(&self.tokens, manifest).0
    }

    fn mint_grant(tokens: &TokenRegistry, manifest: &PluginManifest) -> (String, String) {
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).expect("plugin token requires system randomness");
        let token = blake3::hash(&bytes).to_hex().to_string();
        let requester_id = format!(
            "plugin:{}:{}",
            manifest.id,
            blake3::hash(token.as_bytes()).to_hex()
        );
        let grant = PluginTokenGrant {
            requester_id: requester_id.clone(),
            plugin_id: manifest.id.clone(),
            role: manifest.role,
            permissions: manifest.permissions.iter().copied().collect(),
        };
        tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), grant);
        (token, requester_id)
    }

    pub fn revoke_token(&self, token: &str) {
        self.tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }

    /// Enforce per-plugin token permissions for RPC methods (guardrail against privilege overreach).
    pub fn authorize_rpc(&self, token: &str, method: &str) -> Result<PluginTokenGrant, String> {
        let grant = self
            .tokens
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(token)
            .cloned()
            .ok_or_else(|| "invalid or revoked plugin token".to_owned())?;
        if method == "plugin.heartbeat" {
            self.record_heartbeat(&grant.plugin_id, false, None);
            return Ok(grant);
        }
        let required = match required_permission_for_rpc(method) {
            Some(PluginPermission::Push) if grant.role == PluginRole::Operator => {
                Some(PluginPermission::PushDerived)
            }
            other => other,
        };
        let Some(perm) = required else {
            return Err(format!(
                "plugin {:?} (role {:?}) is not permitted to invoke RPC {method:?}",
                grant.plugin_id, grant.role
            ));
        };
        if !grant.permissions.contains(&perm) {
            return Err(format!(
                "plugin {:?} lacks required permission {:?} for RPC {method:?}",
                grant.plugin_id, perm
            ));
        }
        self.record_heartbeat(&grant.plugin_id, false, None);
        Ok(grant)
    }

    /// Update liveness timestamp (and optional watchdog timeout) for a supervised plugin.
    pub fn record_heartbeat(
        &self,
        plugin_id: &str,
        explicit: bool,
        timeout_ms: Option<u64>,
    ) -> u64 {
        let procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        procs
            .get(plugin_id)
            .map_or(0, |p| p.heartbeat.touch(explicit, timeout_ms))
    }

    /// Start (or restart when config changes) a long-lived `source` or `tool` child process.
    #[allow(clippy::too_many_arguments)]
    pub fn start_process(
        &self,
        plugin: &DiscoveredPlugin,
        daemon_url: String,
        config: BTreeMap<String, String>,
        tsdb: Arc<Tsdb>,
        external: Arc<ExternalSourceRegistry>,
        broker: Arc<ControlBroker>,
    ) -> Result<PluginRunState, String> {
        if !self.is_trusted(plugin) {
            return Err(format!(
                "workspace plugin {:?} is untrusted (pass trust=true to pin digest {})",
                plugin.manifest.id, plugin.trust_digest
            ));
        }
        if !matches!(plugin.manifest.role, PluginRole::Source | PluginRole::Tool) {
            return Err(format!(
                "plugin {:?} has role {:?}; use plugin.attachLive for operator plugins",
                plugin.manifest.id, plugin.manifest.role
            ));
        }
        let mut effective_cfg = BTreeMap::new();
        for field in &plugin.manifest.config_schema {
            if !field.default.is_empty() {
                effective_cfg.insert(field.key.clone(), field.default.clone());
            }
        }
        for (k, v) in config {
            effective_cfg.insert(k, v);
        }
        let mut extra_env = BTreeMap::new();
        for field in &plugin.manifest.config_schema {
            if let Some(env_key) = &field.env {
                if let Some(val) = effective_cfg.get(&field.key) {
                    extra_env.insert(env_key.clone(), val.clone());
                }
            }
        }
        let cfg_json = serde_json::to_string(&effective_cfg).unwrap_or_else(|_| "{}".to_owned());

        let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = procs.get(&plugin.manifest.id) {
            let st = existing
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if matches!(st, PluginRunState::Running { .. }) && existing.config == effective_cfg {
                return Ok(st);
            }
        }
        if let Some(old) = procs.remove(&plugin.manifest.id) {
            old.stop();
            external.unregister_by_owner(&tsdb, &plugin.manifest.id);
        }

        let cmd = resolve_plugin_command(&plugin.manifest, &plugin.dir)?;
        let heartbeat_timeout_ms = effective_cfg
            .get("heartbeatTimeoutMs")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&ms| ms > 0);
        let tokens = Arc::clone(&self.tokens);
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(PluginRunState::Running { restarts: 0 }));
        let heartbeat = Arc::new(HeartbeatTracker::new(heartbeat_timeout_ms));

        let stop_flag = Arc::clone(&stop);
        let state_ref = Arc::clone(&state);
        let heartbeat_ref = Arc::clone(&heartbeat);
        let plugin_id = plugin.manifest.id.clone();
        let manifest = plugin.manifest.clone();
        let dir = plugin.dir.clone();
        let handle = thread::Builder::new()
            .name(format!(
                "plugin-{}",
                plugin_id.chars().take(16).collect::<String>()
            ))
            .spawn(move || {
                supervise_child_loop(
                    manifest,
                    cmd,
                    dir,
                    daemon_url,
                    tokens,
                    extra_env,
                    cfg_json,
                    tsdb,
                    external,
                    broker,
                    stop_flag,
                    state_ref,
                    heartbeat_ref,
                );
            })
            .map_err(|e| format!("failed to spawn plugin supervisor thread: {e}"))?;

        procs.insert(
            plugin.manifest.id.clone(),
            ManagedProcess {
                config: effective_cfg,
                stop,
                state: Arc::clone(&state),
                heartbeat,
                thread: Some(handle),
            },
        );
        Ok(PluginRunState::Running { restarts: 0 })
    }

    pub fn stop_process(
        &self,
        plugin_id: &str,
        tsdb: &Tsdb,
        external: &ExternalSourceRegistry,
    ) -> bool {
        let removed = self
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(plugin_id);
        if let Some(proc) = removed {
            proc.stop();
            external.unregister_by_owner(tsdb, plugin_id);
            true
        } else {
            false
        }
    }

    /// Attach a read-only operator (built-in Rust or manifest) to live `Tsdb`/`Rtt`/external streams.
    pub fn attach_live_operator(
        &self,
        spec: LiveAttachSpec,
        tsdb: Arc<Tsdb>,
        rtt: Arc<Rtt>,
        external: Arc<ExternalSourceRegistry>,
    ) -> Result<LiveOperatorStatus, String> {
        let op_id = spec.operator_id.clone();
        let mut ops = self
            .live_operators
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(old) = ops.remove(&op_id) {
            old.stop();
            external.unregister_by_owner(&tsdb, &op_id);
        }
        let handle =
            LiveOperatorHandle::spawn(spec, tsdb, rtt, external, RunServiceProxy::derived_only())?;
        let status = handle.status();
        ops.insert(op_id, handle);
        Ok(status)
    }

    pub fn detach_live_operator(
        &self,
        operator_id: &str,
        tsdb: &Tsdb,
        external: &ExternalSourceRegistry,
    ) -> bool {
        let removed = self
            .live_operators
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(operator_id);
        if let Some(handle) = removed {
            handle.stop();
            external.unregister_by_owner(tsdb, operator_id);
            true
        } else {
            false
        }
    }

    pub fn list_live_operators(&self) -> Vec<LiveOperatorStatus> {
        self.live_operators
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(LiveOperatorHandle::status)
            .collect()
    }

    pub fn list_summaries(&self, workspace: Option<&Path>) -> Vec<PluginSummary> {
        let discovered = self.discover(workspace);
        let procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        let live_ops = self
            .live_operators
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        discovered
            .into_iter()
            .map(|d| {
                let id = d.manifest.id.clone();
                let (run_state, active_config, heartbeat_count, last_heartbeat_age_ms) = procs
                    .get(&id)
                    .map(|p| {
                        let (count, age_ms) = p.heartbeat.snapshot();
                        (
                            p.state.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                            p.config.clone(),
                            count,
                            age_ms,
                        )
                    })
                    .unwrap_or_else(|| (PluginRunState::Stopped, BTreeMap::new(), 0, None));
                let live_operator = live_ops.get(&id).map(LiveOperatorHandle::status);
                let enabled = if d.origin == PluginOrigin::Builtin {
                    !self.is_builtin_disabled(&id)
                } else {
                    matches!(run_state, PluginRunState::Running { .. }) || live_operator.is_some()
                };
                let trusted = self.is_trusted(&d);
                let ui_title = d.manifest.ui.as_ref().map(|u| u.title.clone());
                let ui_url = d
                    .manifest
                    .ui
                    .as_ref()
                    .filter(|_| trusted && (d.origin != PluginOrigin::Builtin || enabled))
                    .map(|_| format!("/plugins/{id}/ui/"));
                let ui_slot = d.manifest.ui.as_ref().map(|u| u.slot);
                let ui_allowed_rpcs = d
                    .manifest
                    .ui
                    .as_ref()
                    .map(|u| u.allowed_rpcs.clone())
                    .unwrap_or_default();
                PluginSummary {
                    id,
                    name: if d.manifest.name.is_empty() {
                        d.manifest.id.clone()
                    } else {
                        d.manifest.name.clone()
                    },
                    version: d.manifest.version,
                    role: d.manifest.role,
                    archs: d.manifest.archs,
                    description: d.manifest.description,
                    origin: d.origin,
                    dir: d.dir.to_string_lossy().into_owned(),
                    trust_digest: d.trust_digest,
                    trusted,
                    permissions: d.manifest.permissions,
                    inputs: d.manifest.inputs,
                    config_schema: d.manifest.config_schema,
                    active_config,
                    halts_target: d.manifest.halts_target,
                    enabled,
                    run_state,
                    heartbeat_count,
                    last_heartbeat_age_ms,
                    live_operator,
                    ui_title,
                    ui_url,
                    ui_slot,
                    ui_allowed_rpcs,
                }
            })
            .collect()
    }
}

fn bundled_plugins_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(env_dir) = std::env::var_os("HALTD_PLUGINS_DIR") {
        let p = PathBuf::from(env_dir);
        if p.is_dir() {
            dirs.push(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let canon = std::fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(exe_dir) = canon.parent() {
            let sibling = exe_dir.join("plugins");
            if sibling.is_dir() {
                dirs.push(sibling);
            }
            // Cargo dev/release checkout (`<repo>/target/{debug,release}/haltd` -> `<repo>/plugins`).
            if let Some(target_dir) = exe_dir.parent() {
                if target_dir.file_name().and_then(|n| n.to_str()) == Some("target") {
                    if let Some(repo_root) = target_dir.parent() {
                        let repo_plugins = repo_root.join("plugins");
                        if repo_plugins.is_dir() {
                            dirs.push(repo_plugins);
                        }
                    }
                }
            }
        }
    }
    dirs
}

fn builtin_plugins() -> Vec<DiscoveredPlugin> {
    let manifest = PluginManifest {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: BUILTIN_FFT_PLUGIN_ID.to_owned(),
        name: "FFT Spectrum".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        role: PluginRole::Pack,
        archs: vec!["any".to_owned()],
        description: "Built-in sandboxed FFT spectrum analyzer docked in the Timeline drawer"
            .to_owned(),
        entry: None,
        runtime: None,
        permissions: Vec::new(),
        halts_target: false,
        inputs: Vec::new(),
        outputs: Vec::new(),
        config_schema: Vec::new(),
        knowledge_version: "v1".to_owned(),
        ui: Some(PluginUiDecl {
            title: "FFT".to_owned(),
            entry: "builtin://fft".to_owned(),
            slot: PluginUiSlot::Drawer,
            allowed_rpcs: vec!["analysis.spectrum".to_owned(), "timeline.query".to_owned()],
        }),
    };
    let digest =
        blake3::hash(format!("builtin:{BUILTIN_FFT_PLUGIN_ID}:{}", manifest.version).as_bytes())
            .to_hex()
            .to_string();
    vec![DiscoveredPlugin {
        manifest,
        manifest_path: PathBuf::from("builtin://fft/haltd-plugin.yaml"),
        dir: PathBuf::from("builtin://fft"),
        origin: PluginOrigin::Builtin,
        trust_digest: digest,
    }]
}
