//! Preview-isolated daemon launch, platform path resolution, single-instance
//! locking, and readiness handshake (P0-05a).
//!
//! Never terminates an active daemon of another build or channel. Existing
//! `bridge::ensure_daemon` and `DEFAULT_PORT` remain untouched for rollback.

mod coordinator;
mod handshake;
mod os_backend;
mod profile;

pub use coordinator::{LaunchBackend, LaunchCoordinator, LaunchPolicy, LockGuard};
pub use handshake::{
    evaluate_handshake, BusyReason, DaemonActivity, DaemonIdentity, ExpectedDaemon, HandshakeProbe,
    HandshakeVerdict, LaunchEntry, LaunchOutcome, LAUNCH_PROTOCOL_VERSION,
};
pub use os_backend::{
    ensure_channel_daemon, expected_daemon_for_profile, probe_http_identity, OsLaunchBackend,
};
pub use profile::{
    resolve_backend_path, Channel, IsolationConflict, LaunchProfile, PathOrigin, PlatformKind,
    ResolvedExecutable, PREVIEW_EXTENSION_ID, PREVIEW_HTTP_PORT, STABLE_EXTENSION_ID,
    STABLE_HTTP_PORT,
};
