//! Single-instance lockfile and concurrent launch coalescing coordinator.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::handshake::{
    evaluate_handshake, ExpectedDaemon, HandshakeProbe, HandshakeVerdict, LaunchEntry,
    LaunchOutcome,
};
use super::profile::{LaunchProfile, PathOrigin, ResolvedExecutable};

/// Cross-platform atomic lockfile guard (`O_CREAT | O_EXCL` / `CREATE_NEW`).
pub struct LockGuard {
    path: PathBuf,
}

impl LockGuard {
    pub fn try_acquire(path: &Path, metadata: &str) -> io::Result<Option<Self>> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut file) => {
                let _ = writeln!(file, "{metadata}");
                let _ = file.sync_data();
                Ok(Some(Self {
                    path: path.to_path_buf(),
                }))
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Abstract process launcher and handshake probe so tests run without real daemons or kills.
pub trait LaunchBackend: Send + Sync {
    fn probe(&self, profile: &LaunchProfile) -> HandshakeProbe;
    fn spawn(&self, profile: &LaunchProfile, executable: &ResolvedExecutable) -> io::Result<()>;
}

impl<B: LaunchBackend> LaunchBackend for Arc<B> {
    fn probe(&self, profile: &LaunchProfile) -> HandshakeProbe {
        (**self).probe(profile)
    }

    fn spawn(&self, profile: &LaunchProfile, executable: &ResolvedExecutable) -> io::Result<()> {
        (**self).spawn(profile, executable)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LaunchPolicy {
    /// Allow an idle predecessor to exit on its own before taking the launch lock.
    pub upgrade_timeout: Duration,
    pub lock_timeout: Duration,
    pub ready_timeout: Duration,
    pub poll_interval: Duration,
}

impl Default for LaunchPolicy {
    fn default() -> Self {
        Self {
            upgrade_timeout: Duration::from_secs(crate::daemon::DEFAULT_IDLE_SECS + 2),
            lock_timeout: Duration::from_secs(5),
            ready_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(10),
        }
    }
}

/// Coordinates concurrent F5 / Timeline / CLI launches on one [`LaunchProfile`].
pub struct LaunchCoordinator<B> {
    backend: B,
    policy: LaunchPolicy,
}

impl<B: LaunchBackend> LaunchCoordinator<B> {
    pub fn new(backend: B, policy: LaunchPolicy) -> Self {
        Self { backend, policy }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Ensure a compatible, ready daemon is running for `profile`, coalescing concurrent
    /// launches behind a single-instance file lock and never terminating an existing process.
    pub fn ensure_launched(
        &self,
        entry: LaunchEntry,
        profile: &LaunchProfile,
        expected: &ExpectedDaemon,
        executable: &ResolvedExecutable,
    ) -> LaunchOutcome {
        // HTTP identity probes don't keep the daemon alive. Never hold the launch
        // lock or connect a WebSocket while waiting for its normal idle exit.
        let probe = || evaluate_handshake(expected, &self.backend.probe(profile));
        let mut initial = probe();
        if let HandshakeVerdict::VersionIncompatible { identity, .. } = &initial {
            let timeout = self.policy.upgrade_timeout;
            if !timeout.is_zero()
                && identity.http_port == expected.http_port
                && identity.dap_port == expected.dap_port
            {
                // Advisory only. Older daemons simply use their idle timer.
                let pid = identity.pid;
                let _request = LockGuard::try_acquire(&profile.idle_exit_request(pid), "");
                let started = Instant::now();
                while started.elapsed() < timeout {
                    thread::sleep(Duration::from_millis(250).min(timeout));
                    initial = probe();
                    if !matches!(&initial, HandshakeVerdict::VersionIncompatible { identity, .. }
                        if identity.pid == pid)
                    {
                        break;
                    }
                }
            }
        }
        if let Some(outcome) = terminal_verdict(entry, profile, executable, initial) {
            return outcome;
        }

        // Acquire single-instance lock so concurrent callers coalesce instead of double-spawning.
        let guard = match self.acquire_lock(profile) {
            Ok(guard) => guard,
            Err(detail) => {
                // While waiting for the lock another caller may have finished launching.
                let after = evaluate_handshake(expected, &self.backend.probe(profile));
                if let Some(outcome) = terminal_verdict(entry, profile, executable, after) {
                    return outcome;
                }
                return LaunchOutcome::TimedOut {
                    entry,
                    executable: executable.clone(),
                    detail,
                };
            }
        };

        // Re-check under the lock (double-checked locking): coalesce onto the first spawner.
        let locked_verdict = evaluate_handshake(expected, &self.backend.probe(profile));
        if let Some(outcome) = terminal_verdict(entry, profile, executable, locked_verdict.clone())
        {
            drop(guard);
            return outcome;
        }

        if matches!(locked_verdict, HandshakeVerdict::StartNew) {
            if !executable.exists && executable.origin != PathOrigin::PathLookup {
                drop(guard);
                return LaunchOutcome::MissingExecutable {
                    entry,
                    executable: executable.clone(),
                };
            }
            if let Err(err) = self.backend.spawn(profile, executable) {
                drop(guard);
                return LaunchOutcome::SpawnFailed {
                    entry,
                    executable: executable.clone(),
                    detail: err.to_string(),
                };
            }
        }

        let outcome = self.wait_until_ready(
            entry,
            profile,
            expected,
            executable,
            matches!(locked_verdict, HandshakeVerdict::StartNew),
        );
        drop(guard);
        outcome
    }

    fn acquire_lock(&self, profile: &LaunchProfile) -> Result<LockGuard, String> {
        let started = Instant::now();
        let meta = format!("pid={} channel={:?}", std::process::id(), profile.channel);
        let stale_after = self
            .policy
            .lock_timeout
            .max(self.policy.ready_timeout)
            .saturating_mul(2)
            .saturating_add(Duration::from_secs(5));
        loop {
            match LockGuard::try_acquire(&profile.lock_file, &meta) {
                Ok(Some(guard)) => return Ok(guard),
                Ok(None) => {
                    if reclaim_stale_lock(&profile.lock_file, stale_after) {
                        continue;
                    }
                    if started.elapsed() >= self.policy.lock_timeout {
                        return Err(format!(
                            "timed out waiting for launch lock {}",
                            profile.lock_file.display()
                        ));
                    }
                    thread::sleep(self.policy.poll_interval);
                }
                Err(err) if is_transient_windows_lock_error(&err) => {
                    if started.elapsed() >= self.policy.lock_timeout {
                        return Err(format!("cannot create launch lock: {err}"));
                    }
                    thread::sleep(self.policy.poll_interval);
                }
                Err(err) => return Err(format!("cannot create launch lock: {err}")),
            }
        }
    }

    fn wait_until_ready(
        &self,
        entry: LaunchEntry,
        profile: &LaunchProfile,
        expected: &ExpectedDaemon,
        executable: &ResolvedExecutable,
        did_spawn: bool,
    ) -> LaunchOutcome {
        let started = Instant::now();
        loop {
            let verdict = evaluate_handshake(expected, &self.backend.probe(profile));
            match verdict {
                HandshakeVerdict::Reuse(identity) => {
                    return if did_spawn {
                        LaunchOutcome::Started {
                            entry,
                            executable: executable.clone(),
                            identity,
                        }
                    } else {
                        LaunchOutcome::Reused {
                            entry,
                            executable: executable.clone(),
                            identity,
                        }
                    };
                }
                HandshakeVerdict::StartNew | HandshakeVerdict::WaitReady(_) => {
                    if started.elapsed() >= self.policy.ready_timeout {
                        return LaunchOutcome::TimedOut {
                            entry,
                            executable: executable.clone(),
                            detail: format!(
                                "daemon did not complete handshake on 127.0.0.1:{}",
                                profile.http_port
                            ),
                        };
                    }
                    thread::sleep(self.policy.poll_interval);
                }
                other => {
                    if let Some(outcome) = terminal_verdict(entry, profile, executable, other) {
                        return outcome;
                    }
                }
            }
        }
    }
}

fn terminal_verdict(
    entry: LaunchEntry,
    profile: &LaunchProfile,
    executable: &ResolvedExecutable,
    verdict: HandshakeVerdict,
) -> Option<LaunchOutcome> {
    match verdict {
        HandshakeVerdict::StartNew | HandshakeVerdict::WaitReady(_) => None,
        HandshakeVerdict::Reuse(identity) => Some(LaunchOutcome::Reused {
            entry,
            executable: executable.clone(),
            identity,
        }),
        HandshakeVerdict::ChannelMismatch {
            expected,
            actual,
            identity,
        } => Some(LaunchOutcome::ChannelConflict {
            entry,
            expected,
            actual,
            identity,
        }),
        HandshakeVerdict::BusyConflict { reasons, identity } => Some(LaunchOutcome::BusyConflict {
            entry,
            executable: executable.clone(),
            reasons,
            identity,
        }),
        HandshakeVerdict::VersionIncompatible {
            expected_version,
            expected_protocol,
            expected_build_id,
            identity,
        } => Some(LaunchOutcome::VersionIncompatible {
            entry,
            executable: executable.clone(),
            expected_version,
            expected_protocol,
            expected_build_id,
            identity,
        }),
        HandshakeVerdict::WrongService { detail } => Some(LaunchOutcome::WrongService {
            entry,
            http_port: profile.http_port,
            detail,
        }),
    }
}

/// Remove a leftover lockfile if its recorded PID is dead or its mtime is far
/// past any legitimate launch duration (e.g. after `SIGKILL` / power loss).
fn reclaim_stale_lock(path: &Path, max_age: Duration) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let expired = meta
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > max_age);
    let dead_pid = fs::read_to_string(path)
        .ok()
        .and_then(|text| parse_lock_pid(&text))
        .is_some_and(|pid| !is_process_alive(pid));
    if expired || dead_pid {
        let _ = fs::remove_file(path);
        return true;
    }
    false
}

fn parse_lock_pid(text: &str) -> Option<u32> {
    text.split_whitespace()
        .find_map(|tok| tok.strip_prefix("pid=")?.parse::<u32>().ok())
}

fn is_transient_windows_lock_error(err: &io::Error) -> bool {
    is_transient_windows_lock_error_parts(err.kind(), err.raw_os_error(), cfg!(windows))
}

fn is_transient_windows_lock_error_parts(
    kind: io::ErrorKind,
    raw_os_error: Option<i32>,
    is_windows: bool,
) -> bool {
    // On Windows NTFS, `CREATE_NEW` on a lockfile in `STATUS_DELETE_PENDING` or
    // briefly opened by a concurrent reader/scanner fails with ERROR_ACCESS_DENIED (5)
    // or ERROR_SHARING_VIOLATION (32) rather than ERROR_FILE_EXISTS.
    is_windows && (kind == io::ErrorKind::PermissionDenied || raw_os_error == Some(32))
}

#[cfg(target_os = "linux")]
fn is_process_alive(pid: u32) -> bool {
    pid > 0 && Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` takes plain integer arguments and returns either null
    // or an owned process handle closed unconditionally before this function returns.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // SAFETY: `GetLastError` reads thread-local Win32 error state from `OpenProcess`.
        return unsafe { GetLastError() == ERROR_ACCESS_DENIED };
    }
    let mut exit_code: u32 = 0;
    // SAFETY: `handle` is a valid non-null process handle and `exit_code` is writable.
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    // SAFETY: `handle` is uniquely owned by this function and closed exactly once.
    unsafe {
        CloseHandle(handle);
    }
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

#[cfg(not(any(target_os = "linux", windows)))]
fn is_process_alive(_pid: u32) -> bool {
    // Other platforms rely on the `max_age` stale lock check above.
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_liveness_detects_self_and_dead_pids() {
        assert!(is_process_alive(std::process::id()));
        assert!(!is_process_alive(0));
        assert!(!is_process_alive(999_999_999));
    }

    #[test]
    fn transient_windows_lock_error_matches_only_windows_sharing_and_delete_pending() {
        assert!(is_transient_windows_lock_error_parts(
            io::ErrorKind::PermissionDenied,
            Some(5),
            true
        ));
        assert!(is_transient_windows_lock_error_parts(
            io::ErrorKind::Other,
            Some(32),
            true
        ));
        assert!(!is_transient_windows_lock_error_parts(
            io::ErrorKind::PermissionDenied,
            Some(13),
            false
        ));
        assert!(!is_transient_windows_lock_error_parts(
            io::ErrorKind::NotFound,
            Some(2),
            true
        ));
    }
}
