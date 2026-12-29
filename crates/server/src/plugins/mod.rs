//! Unified plugin supervisor (`haltd-plugin.yaml` discovery, trust pinning, token gate,
//! long-lived `source`/`tool` process supervision, live `operator` attachment, and UI asset lookup).

pub mod live_op;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use haltd_operator::{
    discover_plugins, DiscoveredPlugin, OperatorRuntime, PluginManifest, PluginOrigin,
    PluginPermission, PluginRole,
};
use haltd_session::broker::{ControlBroker, RequestId};
use rtt::Rtt;
use serde::Serialize;
use tsdb::Tsdb;

use crate::runtime::ExternalSourceRegistry;

pub use live_op::{
    LiveAlignConfig, LiveAttachSpec, LiveOperatorHandle, LiveOperatorStatus, RunServiceProxy,
};

const MAX_CRASH_RESTARTS: u32 = 3;

/// Granted bearer token binding one plugin process to its declared role & permissions.
#[derive(Clone, Debug)]
pub struct PluginTokenGrant {
    pub plugin_id: String,
    pub role: PluginRole,
    pub permissions: BTreeSet<PluginPermission>,
}

/// Lifecycle state reported by `plugin.list` / `plugin.status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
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
    pub halts_target: bool,
    pub run_state: PluginRunState,
    pub live_operator: Option<LiveOperatorStatus>,
    pub ui_title: Option<String>,
    pub ui_url: Option<String>,
    pub ui_allowed_rpcs: Vec<String>,
}

struct ManagedProcess {
    token: String,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<PluginRunState>>,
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

/// Central plugin lifecycle manager owned by [`crate::runtime::V2Runtime`].
pub struct PluginSupervisor {
    extra_roots: Mutex<Vec<PathBuf>>,
    /// Maps `plugin_id -> pinned blake3 trust_digest` for workspace plugins confirmed by the user.
    trusted_digests: Mutex<BTreeMap<String, String>>,
    tokens: RwLock<BTreeMap<String, PluginTokenGrant>>,
    processes: Mutex<BTreeMap<String, ManagedProcess>>,
    live_operators: Mutex<BTreeMap<String, LiveOperatorHandle>>,
    /// Cached UI roots for `/plugins/<id>/ui/*` serving.
    ui_roots: RwLock<BTreeMap<String, (PathBuf, Vec<String>)>>,
}

impl Default for PluginSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginSupervisor {
    pub fn new() -> Self {
        Self {
            extra_roots: Mutex::new(Vec::new()),
            trusted_digests: Mutex::new(BTreeMap::new()),
            tokens: RwLock::new(BTreeMap::new()),
            processes: Mutex::new(BTreeMap::new()),
            live_operators: Mutex::new(BTreeMap::new()),
            ui_roots: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn add_search_dir(&self, dir: PathBuf) {
        let mut roots = self.extra_roots.lock().unwrap_or_else(|e| e.into_inner());
        if !roots.contains(&dir) {
            roots.push(dir);
        }
    }

    /// Discover all valid `haltd-plugin.yaml` plugins across user, workspace, and extra dirs.
    pub fn discover(&self, workspace: Option<&Path>) -> Vec<DiscoveredPlugin> {
        let mut roots: Vec<(PathBuf, PluginOrigin)> = Vec::new();
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            roots.push((
                PathBuf::from(home)
                    .join(".config")
                    .join("haltd")
                    .join("plugins"),
                PluginOrigin::User,
            ));
        }
        if let Some(ws) = workspace {
            roots.push((ws.join(".haltd").join("plugins"), PluginOrigin::Workspace));
        }
        for dir in self
            .extra_roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            roots.push((dir.clone(), PluginOrigin::Explicit));
        }
        let discovered = discover_plugins(&roots);
        // Refresh cached UI roots for discovered plugins.
        let mut ui = self.ui_roots.write().unwrap_or_else(|e| e.into_inner());
        for d in &discovered {
            if let Some(panel) = &d.manifest.ui {
                ui.insert(
                    d.manifest.id.clone(),
                    (d.dir.join(&panel.entry), panel.allowed_rpcs.clone()),
                );
            }
        }
        discovered
    }

    /// Look up the static asset root and allowed RPC list for a plugin's sandboxed UI panel.
    pub fn ui_panel_root(&self, plugin_id: &str) -> Option<(PathBuf, Vec<String>)> {
        self.ui_roots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id)
            .cloned()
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
        self.trusted_digests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&plugin.manifest.id)
            .is_some_and(|pinned| pinned == &plugin.trust_digest)
    }

    /// Mint a bearer token for a plugin process and register its permission grant.
    pub fn issue_token(&self, manifest: &PluginManifest) -> String {
        let mut bytes = [0u8; 24];
        let _ = getrandom::fill(&mut bytes);
        let token = blake3::hash(&bytes).to_hex().to_string();
        let grant = PluginTokenGrant {
            plugin_id: manifest.id.clone(),
            role: manifest.role,
            permissions: manifest.permissions.iter().copied().collect(),
        };
        self.tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), grant);
        token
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
        let required = required_permission_for_rpc(method);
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
        Ok(grant)
    }

    /// Start a long-lived `source` or `tool` child process with crash backoff and cleanup hooks.
    #[allow(clippy::too_many_arguments)]
    pub fn start_process(
        &self,
        plugin: &DiscoveredPlugin,
        daemon_url: String,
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
        let mut procs = self.processes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = procs.get(&plugin.manifest.id) {
            let st = existing
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if matches!(st, PluginRunState::Running { .. }) {
                return Ok(st);
            }
        }
        if let Some(old) = procs.remove(&plugin.manifest.id) {
            self.revoke_token(&old.token);
            old.stop();
        }

        let cmd = resolve_plugin_command(&plugin.manifest, &plugin.dir)?;
        let token = self.issue_token(&plugin.manifest);
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(PluginRunState::Running { restarts: 0 }));

        let stop_flag = Arc::clone(&stop);
        let state_ref = Arc::clone(&state);
        let plugin_id = plugin.manifest.id.clone();
        let role = plugin.manifest.role;
        let dir = plugin.dir.clone();
        let tok_clone = token.clone();
        let handle = thread::Builder::new()
            .name(format!(
                "plugin-{}",
                plugin_id.chars().take(16).collect::<String>()
            ))
            .spawn(move || {
                supervise_child_loop(
                    plugin_id, role, cmd, dir, daemon_url, tok_clone, tsdb, external, broker,
                    stop_flag, state_ref,
                );
            })
            .map_err(|e| format!("failed to spawn plugin supervisor thread: {e}"))?;

        procs.insert(
            plugin.manifest.id.clone(),
            ManagedProcess {
                token,
                stop,
                state: Arc::clone(&state),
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
            self.revoke_token(&proc.token);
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
                let run_state = procs
                    .get(&id)
                    .map(|p| p.state.lock().unwrap_or_else(|e| e.into_inner()).clone())
                    .unwrap_or(PluginRunState::Stopped);
                let live_operator = live_ops.get(&id).map(LiveOperatorHandle::status);
                let ui_title = d.manifest.ui.as_ref().map(|u| u.title.clone());
                let ui_url = d.manifest.ui.as_ref().map(|_| format!("/plugins/{id}/ui/"));
                let ui_allowed_rpcs = d
                    .manifest
                    .ui
                    .as_ref()
                    .map(|u| u.allowed_rpcs.clone())
                    .unwrap_or_default();
                let trusted = self.is_trusted(&d);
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
                    halts_target: d.manifest.halts_target,
                    run_state,
                    live_operator,
                    ui_title,
                    ui_url,
                    ui_allowed_rpcs,
                }
            })
            .collect()
    }
}

fn required_permission_for_rpc(method: &str) -> Option<PluginPermission> {
    match method {
        "session.status"
        | "timeline.list"
        | "timeline.query"
        | "timeline.stats"
        | "timeline.search"
        | "analysis.spectrum"
        | "events.query"
        | "rtt.status"
        | "rtt.channels"
        | "rtt.signals"
        | "rtt.read"
        | "source.list"
        | "source.readBytes"
        | "source.derivedOverlays"
        | "read.published"
        | "read.ram"
        | "run.status"
        | "run.list"
        | "run.summary"
        | "view.open"
        | "view.snapshot"
        | "view.close"
        | "pack.matrix" => Some(PluginPermission::Read),
        "timeline.subscribe"
        | "timeline.unsubscribe"
        | "rtt.subscribe"
        | "rtt.unsubscribe"
        | "source.subscribeBytes"
        | "source.unsubscribeBytes" => Some(PluginPermission::Subscribe),
        "source.register" | "source.unregister" | "timeline.push" | "source.pushBytes" => {
            Some(PluginPermission::Push)
        }
        "tool.request" | "tool.step" | "tool.cancel" | "tool.finish" => {
            Some(PluginPermission::Lease)
        }
        "control.request" => Some(PluginPermission::Control),
        _ => None,
    }
}

fn resolve_plugin_command(manifest: &PluginManifest, dir: &Path) -> Result<Vec<String>, String> {
    let rt = manifest
        .resolved_runtime()
        .ok_or_else(|| format!("plugin {:?} has no runnable entry", manifest.id))?;
    match rt {
        OperatorRuntime::PythonSubprocess { script, python } => {
            let p = Path::new(&script);
            let full = if p.is_absolute() {
                p.to_path_buf()
            } else {
                dir.join(p)
            };
            Ok(vec![
                python.unwrap_or_else(|| "python3".to_owned()),
                full.to_string_lossy().into_owned(),
            ])
        }
        OperatorRuntime::CommandSubprocess { mut command } => {
            if let Some(first) = command.first_mut() {
                let p = Path::new(first.as_str());
                if !p.is_absolute()
                    && (first.contains('/') || first.contains('\\') || dir.join(p).is_file())
                {
                    *first = dir.join(p).to_string_lossy().into_owned();
                }
            }
            Ok(command)
        }
        OperatorRuntime::BuiltinRust { name } => Err(format!(
            "built-in Rust plugin {name:?} runs in-process, not as a child process"
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn supervise_child_loop(
    plugin_id: String,
    role: PluginRole,
    cmd: Vec<String>,
    dir: PathBuf,
    daemon_url: String,
    token: String,
    tsdb: Arc<Tsdb>,
    external: Arc<ExternalSourceRegistry>,
    broker: Arc<ControlBroker>,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<PluginRunState>>,
) {
    let mut restarts = 0u32;
    loop {
        if stop.load(Ordering::SeqCst) {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Stopped;
            return;
        }
        let mut command = Command::new(&cmd[0]);
        if cmd.len() > 1 {
            command.args(&cmd[1..]);
        }
        command
            .current_dir(&dir)
            .env_remove("HALTD_DLL")
            .env_remove("HALTD_ALLOW_WRITE")
            .env("HALTD_DAEMON_URL", &daemon_url)
            .env("HALTD_PLUGIN_TOKEN", &token)
            .env("HALTD_PLUGIN_ID", &plugin_id)
            .env("HALTD_PLUGIN_ROLE", role.as_str())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child: Child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Crashed {
                    restarts,
                    last_error: format!("spawn failed: {err}"),
                };
                return;
            }
        };
        *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Running { restarts };

        let exit_detail = loop {
            if stop.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                external.unregister_by_owner(&tsdb, &plugin_id);
                *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Stopped;
                return;
            }
            match child.try_wait() {
                Ok(Some(status)) => break format!("exited with status {status}"),
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(err) => break format!("wait error: {err}"),
            }
        };

        // Clean up owned external series & latch RecoveryRequired if a tool crashed mid-transaction.
        external.unregister_by_owner(&tsdb, &plugin_id);
        if role == PluginRole::Tool {
            if let Some(active) = broker.active_tool_summary() {
                let _ = broker.on_tool_process_exit(
                    RequestId(0),
                    active.op_id,
                    format!("plugin {plugin_id} crashed: {exit_detail}"),
                );
            }
        }

        if restarts >= MAX_CRASH_RESTARTS {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Crashed {
                restarts,
                last_error: exit_detail,
            };
            return;
        }
        restarts += 1;
        *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Crashed {
            restarts,
            last_error: exit_detail,
        };
        let backoff = Duration::from_millis(200 * u64::from(restarts));
        let mut waited = Duration::ZERO;
        while waited < backoff && !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(25));
            waited += Duration::from_millis(25);
        }
    }
}
