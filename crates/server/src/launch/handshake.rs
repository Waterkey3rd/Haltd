//! Daemon identity handshake, busy-activity classification, and launch outcome projections.

use serde::{Deserialize, Serialize};

use super::profile::{PathOrigin, ResolvedExecutable};

pub const LAUNCH_PROTOCOL_VERSION: u32 = 2;

/// Which user entry triggered daemon resolution (`F5` DAP vs data/Timeline).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LaunchEntry {
    Dap,
    Timeline,
    Cli,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BusyReason {
    Debugging,
    Recording,
    Flashing,
    FlushingDisk,
}

/// Live activity flags reported by a running daemon during handshake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonActivity {
    pub active_debug_session: bool,
    pub active_recording: bool,
    pub flashing: bool,
    pub flushing_disk: bool,
}

impl DaemonActivity {
    pub fn is_busy(self) -> bool {
        self.active_debug_session || self.active_recording || self.flashing || self.flushing_disk
    }

    pub fn reasons(self) -> Vec<BusyReason> {
        let mut out = Vec::new();
        if self.active_debug_session {
            out.push(BusyReason::Debugging);
        }
        if self.active_recording {
            out.push(BusyReason::Recording);
        }
        if self.flashing {
            out.push(BusyReason::Flashing);
        }
        if self.flushing_disk {
            out.push(BusyReason::FlushingDisk);
        }
        out
    }
}

/// Structured identity returned by `GET /api/identity` (not mere TCP reachability).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonIdentity {
    pub product: String,
    pub channel: String,
    pub version: String,
    pub protocol_version: u32,
    pub build_id: String,
    pub pid: u32,
    pub http_port: u16,
    pub dap_port: u16,
    pub ready: bool,
    pub activity: DaemonActivity,
}

/// Expected daemon parameters checked against [`DaemonIdentity`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedDaemon {
    pub channel: String,
    pub version: String,
    pub protocol_version: u32,
    /// When `Some`, `/api/identity`'s `build_id` must match exactly so upgraded
    /// preview builds at the same semver never silently reuse a stale daemon.
    pub build_id: Option<String>,
    pub http_port: u16,
    pub dap_port: u16,
}

/// Raw result of probing a profile's endpoint before launch decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandshakeProbe {
    NotRunning,
    Identity(DaemonIdentity),
    WrongService { detail: String },
}

/// Decision produced by [`evaluate_handshake`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandshakeVerdict {
    StartNew,
    WaitReady(DaemonIdentity),
    Reuse(DaemonIdentity),
    ChannelMismatch {
        expected: String,
        actual: String,
        identity: DaemonIdentity,
    },
    BusyConflict {
        reasons: Vec<BusyReason>,
        identity: DaemonIdentity,
    },
    VersionIncompatible {
        expected_version: String,
        expected_protocol: u32,
        expected_build_id: Option<String>,
        identity: DaemonIdentity,
    },
    WrongService {
        detail: String,
    },
}

/// Structured launch result (`LAUNCH-RESULT@1` core projection).
///
/// Notice there is intentionally no "force kill" or "rewrite haltd.path" directive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LaunchOutcome {
    Started {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
        identity: DaemonIdentity,
    },
    Reused {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
        identity: DaemonIdentity,
    },
    ChannelConflict {
        entry: LaunchEntry,
        expected: String,
        actual: String,
        identity: DaemonIdentity,
    },
    BusyConflict {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
        reasons: Vec<BusyReason>,
        identity: DaemonIdentity,
    },
    VersionIncompatible {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
        expected_version: String,
        expected_protocol: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_build_id: Option<String>,
        identity: DaemonIdentity,
    },
    WrongService {
        entry: LaunchEntry,
        http_port: u16,
        detail: String,
    },
    MissingExecutable {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
    },
    TimedOut {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
        detail: String,
    },
    SpawnFailed {
        entry: LaunchEntry,
        executable: ResolvedExecutable,
        detail: String,
    },
}

impl LaunchOutcome {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Started { .. } | Self::Reused { .. })
    }

    /// Human-facing diagnostics for stdio DAP editors and plain CLI output.
    /// Machine clients consume the original outcome via serve --ensure --json.
    pub fn failure_message(&self) -> Option<String> {
        Some(match self {
            Self::Started { .. } | Self::Reused { .. } => return None,
            Self::VersionIncompatible { identity, expected_build_id, expected_version, .. } =>
                format!("Haltd on {} (PID {}, build {}) cannot serve build {} (running DAP port {}). Use matching CLI and extension builds, reload other editor windows and close old WebUI tabs, then retry.",
                    identity.http_port, identity.pid, identity.build_id,
                    expected_build_id.as_ref().unwrap_or(expected_version), identity.dap_port),
            Self::BusyConflict { identity, reasons, .. } =>
                format!("Haltd (PID {}) is busy ({reasons:?}). Finish the active task before switching builds.", identity.pid),
            Self::ChannelConflict { expected, actual, .. } =>
                format!("Expected Haltd channel {expected}, found {actual}. Check the configured port."),
            Self::WrongService { http_port, detail, .. } =>
                format!("Port {http_port} is occupied by another service ({detail})."),
            Self::MissingExecutable { executable, .. } =>
                format!("Haltd executable not found at {}.", executable.path),
            Self::TimedOut { detail, .. } | Self::SpawnFailed { detail, .. } => detail.clone(),
        })
    }

    pub fn path_origin(&self) -> Option<PathOrigin> {
        match self {
            Self::Started { executable, .. }
            | Self::Reused { executable, .. }
            | Self::BusyConflict { executable, .. }
            | Self::VersionIncompatible { executable, .. }
            | Self::MissingExecutable { executable, .. }
            | Self::TimedOut { executable, .. }
            | Self::SpawnFailed { executable, .. } => Some(executable.origin),
            Self::ChannelConflict { .. } | Self::WrongService { .. } => None,
        }
    }
}

/// Evaluate a probed endpoint against expected version, channel, ports, and busy state.
pub fn evaluate_handshake(expected: &ExpectedDaemon, probe: &HandshakeProbe) -> HandshakeVerdict {
    match probe {
        HandshakeProbe::NotRunning => HandshakeVerdict::StartNew,
        HandshakeProbe::WrongService { detail } => HandshakeVerdict::WrongService {
            detail: detail.clone(),
        },
        HandshakeProbe::Identity(id) => {
            if id.product != "haltd" {
                return HandshakeVerdict::WrongService {
                    detail: format!("unexpected product `{}`", id.product),
                };
            }
            if id.channel != expected.channel {
                return HandshakeVerdict::ChannelMismatch {
                    expected: expected.channel.clone(),
                    actual: id.channel.clone(),
                    identity: id.clone(),
                };
            }
            let version_ok =
                id.version == expected.version && id.protocol_version == expected.protocol_version;
            let build_ok = expected
                .build_id
                .as_deref()
                .is_none_or(|want| id.build_id == want);
            let ports_ok = id.http_port == expected.http_port && id.dap_port == expected.dap_port;
            if !version_ok || !build_ok || !ports_ok {
                if id.activity.is_busy() {
                    return HandshakeVerdict::BusyConflict {
                        reasons: id.activity.reasons(),
                        identity: id.clone(),
                    };
                }
                return HandshakeVerdict::VersionIncompatible {
                    expected_version: expected.version.clone(),
                    expected_protocol: expected.protocol_version,
                    expected_build_id: expected.build_id.clone(),
                    identity: id.clone(),
                };
            }
            if id.ready {
                HandshakeVerdict::Reuse(id.clone())
            } else {
                HandshakeVerdict::WaitReady(id.clone())
            }
        }
    }
}
