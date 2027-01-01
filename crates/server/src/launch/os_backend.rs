//! Real OS launcher and HTTP `/api/identity` handshake backend for [`LaunchCoordinator`].
//!
//! This backend NEVER terminates an existing
//! daemon process. It performs a structured `GET /api/identity` handshake over
//! localhost TCP and launches the isolated channel daemon with its own log file,
//! lockfile, and ports.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::coordinator::{LaunchBackend, LaunchCoordinator, LaunchPolicy};
use super::handshake::{
    DaemonIdentity, ExpectedDaemon, HandshakeProbe, LaunchEntry, LaunchOutcome,
    LAUNCH_PROTOCOL_VERSION,
};
use super::profile::{LaunchProfile, ResolvedExecutable};

const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
const PROBE_IO_TIMEOUT: Duration = Duration::from_millis(1_000);
const MAX_IDENTITY_RESPONSE_BYTES: usize = 64 * 1024;

/// Probe `http://127.0.0.1:<http_port>/api/identity` with stdlib TCP.
///
/// Distinguishes an unused port (`NotRunning`), a valid `haltd` daemon
/// (`Identity`), and an unrelated service occupying the port (`WrongService`).
pub fn probe_http_identity(http_port: u16, timeout: Duration) -> HandshakeProbe {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, http_port));
    let mut stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(stream) => stream,
        Err(err) if is_not_running_error(&err) => return HandshakeProbe::NotRunning,
        Err(err) => {
            return HandshakeProbe::WrongService {
                detail: format!("cannot connect to 127.0.0.1:{http_port}: {err}"),
            };
        }
    };
    let _ = stream.set_read_timeout(Some(PROBE_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_IO_TIMEOUT));

    let request = format!(
        "GET /api/identity HTTP/1.1\r\n\
         Host: 127.0.0.1:{http_port}\r\n\
         Accept: application/json\r\n\
         Connection: close\r\n\r\n"
    );
    if let Err(err) = stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
    {
        return HandshakeProbe::WrongService {
            detail: format!("failed writing handshake request to 127.0.0.1:{http_port}: {err}"),
        };
    }

    let mut raw = Vec::new();
    if let Err(err) = stream
        .take(MAX_IDENTITY_RESPONSE_BYTES as u64)
        .read_to_end(&mut raw)
    {
        return HandshakeProbe::WrongService {
            detail: format!("failed reading handshake response from 127.0.0.1:{http_port}: {err}"),
        };
    }
    parse_identity_http_response(&raw, http_port)
}

fn is_not_running_error(err: &io::Error) -> bool {
    is_not_running_error_kind(err.kind(), cfg!(windows))
}

fn is_not_running_error_kind(kind: io::ErrorKind, is_windows: bool) -> bool {
    matches!(
        kind,
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::AddrNotAvailable
            | io::ErrorKind::NotConnected
    ) || (is_windows && kind == io::ErrorKind::TimedOut)
    // On Windows, TCP loopback to an unlistened port retries SYN for ~2s before
    // raising WSAECONNREFUSED, so a short connect_timeout expires with TimedOut.
    // A listening service completes the loopback 3-way handshake in <1ms and is
    // validated by the HTTP read/parse stage below (which reports WrongService).
}

fn parse_identity_http_response(raw: &[u8], http_port: u16) -> HandshakeProbe {
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return HandshakeProbe::WrongService {
            detail: format!("non-HTTP response on 127.0.0.1:{http_port}"),
        };
    };
    let headers = String::from_utf8_lossy(&raw[..header_end]);
    let status_line = headers.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok());
    if status_code != Some(200) {
        return HandshakeProbe::WrongService {
            detail: format!(
                "unexpected HTTP status on 127.0.0.1:{http_port}/api/identity: {status_line}"
            ),
        };
    }
    let body = &raw[header_end + 4..];
    let is_chunked = headers.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    let payload = if is_chunked {
        match decode_chunked_body(body) {
            Ok(bytes) => bytes,
            Err(detail) => return HandshakeProbe::WrongService { detail },
        }
    } else {
        body.to_vec()
    };

    match serde_json::from_slice::<DaemonIdentity>(&payload) {
        Ok(identity) => HandshakeProbe::Identity(identity),
        Err(err) => HandshakeProbe::WrongService {
            detail: format!("invalid haltd identity payload on 127.0.0.1:{http_port}: {err}"),
        },
    }
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_line = String::from_utf8_lossy(&data[..pos]);
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16)
            .map_err(|_| "malformed chunked transfer encoding on /api/identity".to_owned())?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("truncated chunked transfer encoding on /api/identity".to_owned());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

/// Real OS process launcher and `/api/identity` handshake implementation.
#[derive(Clone, Copy, Debug)]
pub struct OsLaunchBackend {
    pub probe_timeout: Duration,
    pub idle_exit_secs: Option<u64>,
}

impl Default for OsLaunchBackend {
    fn default() -> Self {
        Self {
            probe_timeout: PROBE_CONNECT_TIMEOUT,
            idle_exit_secs: None,
        }
    }
}

impl LaunchBackend for OsLaunchBackend {
    fn probe(&self, profile: &LaunchProfile) -> HandshakeProbe {
        probe_http_identity(profile.http_port, self.probe_timeout)
    }

    fn spawn(&self, profile: &LaunchProfile, executable: &ResolvedExecutable) -> io::Result<()> {
        if let Some(parent) = profile.log_file.parent() {
            fs::create_dir_all(parent)?;
        }
        let (stdout, stderr) = match File::options()
            .create(true)
            .append(true)
            .open(&profile.log_file)
        {
            Ok(file) => (Stdio::from(file.try_clone()?), Stdio::from(file)),
            Err(_) => (Stdio::null(), Stdio::null()),
        };

        let mut args = vec![
            "--log".to_owned(),
            "info".to_owned(),
            "--port".to_owned(),
            profile.http_port.to_string(),
            "serve".to_owned(),
            "--dap-port".to_owned(),
            profile.dap_port.to_string(),
        ];

        if let Some(secs) = self.idle_exit_secs {
            args.push("--idle-exit-secs".to_owned());
            args.push(secs.to_string());
        }

        let mut command = Command::new(&executable.path);
        command
            .args(&args)
            .env("HALTD_MANAGED_DAEMON", "1")
            .env("HALTD_LAUNCH_ROOT", &profile.cache_dir)
            .env("HALTD_CACHE_DIR", &profile.cache_dir)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        spawn_detached(&mut command)
    }
}

#[cfg(not(windows))]
fn spawn_detached(command: &mut Command) -> io::Result<()> {
    command.spawn().map(|_| ())
}

#[cfg(windows)]
fn spawn_detached(command: &mut Command) -> io::Result<()> {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB);
    if command.spawn().is_ok() {
        return Ok(());
    }
    command.creation_flags(flags).spawn().map(|_| ())
}

/// Build the default [`ExpectedDaemon`] for this crate build and profile.
pub fn expected_daemon_for_profile(profile: &LaunchProfile) -> ExpectedDaemon {
    ExpectedDaemon {
        channel: profile.channel.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: LAUNCH_PROTOCOL_VERSION,
        build_id: Some(crate::BUILD_ID.to_owned()),
        http_port: profile.http_port,
        dap_port: profile.dap_port,
    }
}

/// Ensure a channel-isolated daemon is launched and verified via `/api/identity`.
pub fn ensure_channel_daemon(
    entry: LaunchEntry,
    profile: &LaunchProfile,
    executable: &ResolvedExecutable,
    policy: LaunchPolicy,
) -> LaunchOutcome {
    let expected = expected_daemon_for_profile(profile);
    let coordinator = LaunchCoordinator::new(OsLaunchBackend::default(), policy);
    coordinator.ensure_launched(entry, profile, &expected, executable)
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use super::*;

    #[test]
    fn not_running_classification_treats_windows_loopback_connect_timeout_as_not_running() {
        for kind in [
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::AddrNotAvailable,
            io::ErrorKind::NotConnected,
        ] {
            assert!(is_not_running_error_kind(kind, false));
            assert!(is_not_running_error_kind(kind, true));
        }
        assert!(is_not_running_error_kind(io::ErrorKind::TimedOut, true));
        assert!(!is_not_running_error_kind(io::ErrorKind::TimedOut, false));
        assert!(!is_not_running_error_kind(
            io::ErrorKind::PermissionDenied,
            true
        ));
    }

    #[test]
    fn probe_http_identity_reports_not_running_on_unused_loopback_port() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        assert_eq!(
            probe_http_identity(port, PROBE_CONNECT_TIMEOUT),
            HandshakeProbe::NotRunning
        );
    }
}
