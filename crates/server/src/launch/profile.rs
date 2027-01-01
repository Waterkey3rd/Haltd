//! Unified v2 daemon launch profile and deterministic Linux/Windows backend path resolution.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{DAP_PORT_OFFSET, DEFAULT_PORT};

pub const DAEMON_CHANNEL: &str = "v2";
pub const DEFAULT_HTTP_PORT: u16 = DEFAULT_PORT;
pub const EXTENSION_ID: &str = "WaterKeyqwq.haltd-embedded";
pub const PROJECT_WRITE_DIR: &str = ".haltd";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlatformKind {
    Linux,
    Windows,
}

impl PlatformKind {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    pub fn executable_name(self) -> &'static str {
        match self {
            Self::Linux => "haltd",
            Self::Windows => "haltd.exe",
        }
    }

    fn join(self, base: &str, parts: &[&str]) -> String {
        let sep = match self {
            Self::Linux => '/',
            Self::Windows => '\\',
        };
        let mut out = base.trim_end_matches(['/', '\\']).to_owned();
        for part in parts {
            if !out.is_empty() {
                out.push(sep);
            }
            out.push_str(part.trim_matches(['/', '\\']));
        }
        out
    }
}

/// Where the selected `haltd` executable path came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PathOrigin {
    Explicit,
    Bundled,
    CargoBin,
    PathLookup,
}

/// Result of platform-aware executable path resolution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedExecutable {
    pub platform: PlatformKind,
    pub path: String,
    pub origin: PathOrigin,
    pub exists: bool,
}

/// Resolve the `haltd` executable path with strict precedence:
/// explicit `haltd.path` > bundled VSIX `bin/` > `~/.cargo/bin/` > bare PATH fallback.
///
/// Explicit user paths are never silently rewritten to another candidate.
pub fn resolve_backend_path(
    platform: PlatformKind,
    configured_path: Option<&str>,
    extension_path: &str,
    home_dir: Option<&str>,
    exists: impl Fn(&str) -> bool,
) -> ResolvedExecutable {
    let exe = platform.executable_name();
    if let Some(raw) = configured_path.map(str::trim).filter(|s| !s.is_empty()) {
        if raw != "haltd" && !raw.eq_ignore_ascii_case("haltd.exe") {
            return ResolvedExecutable {
                platform,
                path: raw.to_owned(),
                origin: PathOrigin::Explicit,
                exists: exists(raw),
            };
        }
    }

    let bundled = platform.join(extension_path, &["bin", exe]);
    if exists(&bundled) {
        return ResolvedExecutable {
            platform,
            path: bundled,
            origin: PathOrigin::Bundled,
            exists: true,
        };
    }

    if let Some(home) = home_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let cargo_bin = platform.join(home, &[".cargo", "bin", exe]);
        if exists(&cargo_bin) {
            return ResolvedExecutable {
                platform,
                path: cargo_bin,
                origin: PathOrigin::CargoBin,
                exists: true,
            };
        }
    }

    ResolvedExecutable {
        platform,
        path: exe.to_owned(),
        origin: PathOrigin::PathLookup,
        exists: false,
    }
}

/// Runtime footprint of a Haltd v2 daemon instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchProfile {
    pub channel: String,
    pub extension_id: String,
    pub http_port: u16,
    pub dap_port: u16,
    pub cache_dir: PathBuf,
    pub log_file: PathBuf,
    pub lock_file: PathBuf,
    pub project_write_dir: String,
}

impl LaunchProfile {
    pub(crate) fn idle_exit_request(&self, pid: u32) -> PathBuf {
        self.cache_dir
            .join(format!("idle-exit-{}-{pid}", self.http_port))
    }

    pub fn for_cache_root(cache_root: &Path) -> Self {
        let cache_dir = cache_root.to_path_buf();
        let log_file = cache_dir.join("serve.log");
        let lock_file = cache_dir.join("daemon.lock");
        Self {
            channel: DAEMON_CHANNEL.to_owned(),
            extension_id: EXTENSION_ID.to_owned(),
            http_port: DEFAULT_HTTP_PORT,
            dap_port: DEFAULT_HTTP_PORT.saturating_add(DAP_PORT_OFFSET),
            cache_dir,
            log_file,
            lock_file,
            project_write_dir: PROJECT_WRITE_DIR.to_owned(),
        }
    }
}
