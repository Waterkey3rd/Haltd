//! Plugin UI allowlist, workspace path detection, heartbeat tracking, and built-in/bundled discovery.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use haltd_operator::{
    DiscoveredPlugin, PluginManifest, PluginOrigin, PluginRole, PluginUiDecl, PluginUiSlot,
    PLUGIN_SCHEMA_VERSION,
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
pub(super) struct UiPanelEntry {
    pub(super) root: PathBuf,
    pub(super) allowed_rpcs: Vec<String>,
    pub(super) is_builtin: bool,
    pub(super) workspace_manifest: Option<PathBuf>,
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

pub(super) fn bundled_plugins_dirs() -> Vec<PathBuf> {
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
            // Cargo dev/release checkout (`<repo>/target/{debug,release,dist}/haltd` -> `<repo>/{plugins,optional-plugins}`).
            if let Some(target_dir) = exe_dir.parent() {
                if target_dir.file_name().and_then(|n| n.to_str()) == Some("target") {
                    if let Some(repo_root) = target_dir.parent() {
                        for name in ["plugins", "optional-plugins"] {
                            let repo_plugins = repo_root.join(name);
                            if repo_plugins.is_dir() {
                                dirs.push(repo_plugins);
                            }
                        }
                    }
                }
            }
        }
    }
    dirs
}

pub(super) fn builtin_plugins() -> Vec<DiscoveredPlugin> {
    let manifest = PluginManifest {
        schema_version: PLUGIN_SCHEMA_VERSION,
        contract: None,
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
            extension: None,
            styles: Vec::new(),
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
