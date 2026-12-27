//! Channel isolation profiles and deterministic Linux/Windows backend path resolution.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{DAP_PORT_OFFSET, DEFAULT_PORT};

pub const STABLE_HTTP_PORT: u16 = DEFAULT_PORT;
pub const PREVIEW_HTTP_PORT: u16 = 47210;

pub const STABLE_EXTENSION_ID: &str = "WaterKeyqwq.haltd-embedded";
pub const PREVIEW_EXTENSION_ID: &str = "WaterKeyqwq.haltd-preview";

/// Release channel; Preview never shares endpoints, locks, caches, or project dirs with Stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Channel {
    Stable,
    Preview,
}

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

/// Complete isolation footprint of one daemon channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchProfile {
    pub channel: Channel,
    pub extension_id: String,
    pub http_port: u16,
    pub dap_port: u16,
    pub cache_dir: PathBuf,
    pub log_file: PathBuf,
    pub lock_file: PathBuf,
    pub project_write_dir: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IsolationConflict {
    ExtensionId,
    HttpPort,
    DapPort,
    PortCrossCollision,
    CacheDir,
    LogFile,
    LockFile,
    ProjectWriteDir,
}

impl LaunchProfile {
    pub fn for_channel(channel: Channel, cache_root: &Path) -> Self {
        let (extension_id, http_port, subdir, project_write_dir) = match channel {
            Channel::Stable => (STABLE_EXTENSION_ID, STABLE_HTTP_PORT, "stable", ".haltd"),
            Channel::Preview => (
                PREVIEW_EXTENSION_ID,
                PREVIEW_HTTP_PORT,
                "preview",
                ".haltd-preview",
            ),
        };
        let cache_dir = cache_root.join(subdir);
        let log_file = cache_dir.join("serve.log");
        let lock_file = cache_dir.join("daemon.lock");
        Self {
            channel,
            extension_id: extension_id.to_owned(),
            http_port,
            dap_port: http_port.saturating_add(DAP_PORT_OFFSET),
            cache_dir,
            log_file,
            lock_file,
            project_write_dir: project_write_dir.to_owned(),
        }
    }

    /// Return every shared resource between two profiles; an empty list proves full isolation.
    pub fn conflicts_with(&self, other: &Self) -> Vec<IsolationConflict> {
        let mut conflicts = Vec::new();
        if self.extension_id == other.extension_id {
            conflicts.push(IsolationConflict::ExtensionId);
        }
        if self.http_port == other.http_port {
            conflicts.push(IsolationConflict::HttpPort);
        }
        if self.dap_port == other.dap_port {
            conflicts.push(IsolationConflict::DapPort);
        }
        if self.http_port == other.dap_port || self.dap_port == other.http_port {
            conflicts.push(IsolationConflict::PortCrossCollision);
        }
        if self.cache_dir == other.cache_dir {
            conflicts.push(IsolationConflict::CacheDir);
        }
        if self.log_file == other.log_file {
            conflicts.push(IsolationConflict::LogFile);
        }
        if self.lock_file == other.lock_file {
            conflicts.push(IsolationConflict::LockFile);
        }
        if self.project_write_dir == other.project_write_dir {
            conflicts.push(IsolationConflict::ProjectWriteDir);
        }
        conflicts
    }
}
