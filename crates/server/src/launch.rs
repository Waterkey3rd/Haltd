//! Single-channel v2 daemon launch, platform path resolution, single-instance
//! locking, and readiness handshake.
//!
//! Never terminates an active daemon of another build or version.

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
    resolve_backend_path, LaunchProfile, PathOrigin, PlatformKind, ResolvedExecutable,
    DAEMON_CHANNEL, DEFAULT_HTTP_PORT, EXTENSION_ID, PROJECT_WRITE_DIR,
};
