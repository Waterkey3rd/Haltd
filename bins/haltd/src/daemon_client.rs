//! Minimal stdlib-only HTTP JSON-RPC client for coexisting with `haltd serve`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::connect::Connection;
use haltd_protocol::DiagnosticDto;
use probe_api::{ProbeInfo, ProbeKind};
use serde_json::{json, Value};

use crate::cli_error::CliError;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct DaemonClient {
    port: u16,
    status: Value,
}

impl DaemonClient {
    /// Probe `127.0.0.1:<port>` for a running `haltd serve` instance.
    pub fn probe(port: u16) -> Result<Option<Self>, CliError> {
        use server::launch::{
            probe_http_identity, HandshakeProbe, DAEMON_CHANNEL, LAUNCH_PROTOCOL_VERSION,
        };
        match probe_http_identity(port, Duration::from_millis(200)) {
            HandshakeProbe::NotRunning => return Ok(None),
            HandshakeProbe::Identity(i)
                if i.product == "haltd"
                    && i.channel == DAEMON_CHANNEL
                    && i.protocol_version == LAUNCH_PROTOCOL_VERSION
                    && i.http_port == port
                    && i.ready => {}
            _ => {
                return Err(CliError::probe_busy(format!(
                    "port {port} is not a ready v2 daemon"
                )))
            }
        }
        let mut client = Self {
            port,
            status: Value::Null,
        };
        client.status = client.call("session.status", json!({}), Duration::from_secs(2))?;
        if !client.status["broker"].is_object() {
            return Err(CliError::target("missing v2 session binding"));
        }
        Ok(Some(client))
    }

    pub fn is_target_connected(&self) -> bool {
        self.status["connected"].as_bool().unwrap_or(false)
    }

    pub fn has_controller(&self) -> bool {
        self.status["controller"] == true
    }

    pub fn busy_hint(&self, dap_action: &str) -> String {
        if self.has_controller() {
            dap_action.to_owned()
        } else {
            "daemon holds the probe without an active DAP controller (stop the active Run or disconnect first)".to_owned()
        }
    }

    pub fn status(&self) -> &Value {
        &self.status
    }

    pub fn find_cli_grant<'a>(&self, status: &'a Value, symbol: &str) -> Option<&'a Value> {
        status["activeGrants"].as_array()?.iter().rev().find(|g| {
            g["symbol"] == symbol
                && g["grantee"]["role"] == "cli"
                && g["grantee"]["id"] == "haltd-cli"
        })
    }

    fn checked_broker_status(&self) -> Result<Value, CliError> {
        let status = self.call("broker.status", json!({}), Duration::from_secs(3))?;
        let bound = &self.status["broker"];
        if status["sessionId"] != bound["sessionId"] || status["generation"] != bound["generation"]
        {
            return Err(CliError::target("session changed while awaiting approval"));
        }
        Ok(status)
    }

    /// Poll `broker.status` until `approval_id` is executed or rejected/expired.
    pub fn wait_for_control_approval(
        &self,
        approval_id: u64,
        timeout: Duration,
    ) -> Result<bool, CliError> {
        let started = Instant::now();
        loop {
            let status = self.checked_broker_status()?;
            let synced = status["syncNotifications"]
                .as_array()
                .is_some_and(|items| items.iter().any(|n| n["approvalId"] == approval_id));
            if synced {
                return Ok(true);
            }
            let pending = status["pendingApprovals"]
                .as_array()
                .is_some_and(|items| items.iter().any(|a| a["approvalId"] == approval_id));
            if !pending {
                return Ok(false);
            }
            if started.elapsed() >= timeout {
                return Err(CliError::assertion(
                    "APPROVAL_TIMEOUT",
                    format!("timed out waiting for controller approval #{approval_id}"),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Poll `broker.status` until a parameter grant for `ticket` is approved or cleared.
    pub fn wait_for_param_grant(
        &self,
        symbol: &str,
        ticket: u64,
        timeout: Duration,
    ) -> Result<Value, CliError> {
        let started = Instant::now();
        loop {
            let status = self.checked_broker_status()?;
            if let Some(grant) = self.find_cli_grant(&status, symbol) {
                return Ok(grant.clone());
            }
            let pending = status["pendingParams"]
                .as_array()
                .is_some_and(|items| items.iter().any(|p| p["ticket"] == ticket));
            if !pending {
                return Err(CliError::target(format!(
                    "parameter request #{ticket} was denied or cleared"
                )));
            }
            if started.elapsed() >= timeout {
                return Err(CliError::assertion(
                    "APPROVAL_TIMEOUT",
                    format!("timed out waiting for parameter approval #{ticket}"),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Submit an approval-gated `flash` or `break_at` action and optionally wait for its outcome.
    pub fn submit_action(
        &self,
        mut params: Value,
        wait: Option<Duration>,
        json_out: bool,
    ) -> Result<Option<Value>, CliError> {
        let mut bound = self.binding();
        if let (Some(dst), Some(src)) = (bound.as_object_mut(), params.as_object_mut()) {
            dst.append(src);
        }
        let mut reply = self.call("action.request", bound, Duration::from_secs(5))?;
        let ticket = reply["ticket"]
            .as_u64()
            .ok_or_else(|| CliError::target("missing action ticket"))?;
        let Some(timeout) = wait else {
            if json_out {
                reply["ok"] = json!(true);
                reply["viaDaemon"] = json!(true);
                reply["executed"] = json!(false);
                println!("{reply}");
            } else {
                println!(
                    "awaiting controller approval #{ticket} in WebUI Approvals panel (pass --wait to block)"
                );
            }
            return Ok(None);
        };
        let started = Instant::now();
        loop {
            let status = self.call(
                "action.status",
                json!({"ticket": ticket}),
                Duration::from_secs(3),
            )?;
            match status["status"].as_str() {
                Some("executed") => return Ok(Some(status)),
                Some("denied") => {
                    return Err(CliError::target(format!(
                        "action #{ticket} denied: {}",
                        status["error"].as_str().unwrap_or("operator denied")
                    )));
                }
                Some("failed") => {
                    return Err(CliError::target(format!(
                        "action #{ticket} failed: {}",
                        status["error"].as_str().unwrap_or("unknown error")
                    )));
                }
                Some("not_found") => {
                    return Err(CliError::target(format!(
                        "action #{ticket} expired or session changed"
                    )));
                }
                _ => {}
            }
            if started.elapsed() >= timeout {
                return Err(CliError::assertion(
                    "APPROVAL_TIMEOUT",
                    format!("timed out waiting for action approval #{ticket}"),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    /// claim DAP authority, retry a rejected write, or switch to direct I/O.
    pub fn binding(&self) -> Value {
        let mut binding = self.status["broker"].clone();
        binding["_clientRole"] = json!("cli");
        binding["_clientId"] = json!("haltd-cli");
        binding
    }

    pub fn condition(&self, expr: &str) -> Result<(bool, String), CliError> {
        let mut params = self.binding();
        params["expr"] = json!(expr);
        let result = self.call("read.truthy", params, Duration::from_secs(5))?;
        Ok((
            result["truthy"] == true,
            result["value"].as_str().unwrap_or_default().to_owned(),
        ))
    }

    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, CliError> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let stream =
            TcpStream::connect_timeout(&addr, Duration::from_millis(250)).map_err(|e| {
                CliError::no_probe(format!("cannot reach daemon on port {}: {e}", self.port))
            })?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        rpc_over_stream(stream, self.port, method, params)
    }
}

// A local daemon must not silently redirect an explicitly targeted flash, reset or read.
#[cfg(test)]
#[test]
fn forwarding_checks_explicit_target_backend_and_usb_identity() {
    use crate::cli::{Cli, Command};
    use clap::Parser;
    let probe = ProbeInfo {
        kind: ProbeKind::ProbeRs,
        vid: Some(0x0483),
        pid: Some(0x3748),
        serial: Some("aB42".into()),
        ..Default::default()
    };
    let status = json!({"device":"STM32G474RE", "probe":probe});
    let accepts = |args: &[&str]| {
        let Command::Info { connection, .. } =
            Cli::parse_from(["haltd", "info"].into_iter().chain(args.iter().copied())).command
        else {
            unreachable!()
        };
        check_binding(&connection, &status).is_ok()
    };
    assert!(accepts(&[
        "--probe",
        "probe-rs",
        "--serial",
        "0483:3748:aB42",
        "--device",
        "stm32g474re"
    ]));
    assert!(!accepts(&["--selector", "0483:3749:aB42"]));
    assert!(!accepts(&["--probe", "jlink"]));
    assert!(!accepts(&["--serial", "ab42"]));
    assert!(!accepts(&["--device", "STM32G474"]));
}

#[cfg(test)]
#[test]
fn xr_forwarding_checks_the_selected_endpoint_separately_from_serial() {
    use crate::cli::{Cli, Command};
    use clap::Parser;
    for endpoint in ["usb:SN", "mdns:SN", "tcp:192.0.2.1", "serial:COM7"] {
        let probe = ProbeInfo {
            kind: ProbeKind::XrDap,
            selector: Some(endpoint.into()),
            serial: Some("SN".into()),
            ..Default::default()
        };
        let status = json!({"device":"STM32F103C8","probe":probe});
        for (raw, ok) in [
            (endpoint, true),
            ("SN", true),
            ("usb:other", false),
            ("tcp:192.0.2.2", false),
        ] {
            let Command::Info { connection, .. } =
                Cli::parse_from(["haltd", "info", "--probe", "xrdap", "--selector", raw]).command
            else {
                unreachable!()
            };
            assert_eq!(check_binding(&connection, &status).is_ok(), ok);
        }
    }
}

fn check_binding(request: &Connection, status: &Value) -> Result<(), CliError> {
    let kind = status["probe"]["kind"].as_str();
    let device = status["device"].as_str();
    let wrong_device = request
        .device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|s| !device.is_some_and(|d| s.eq_ignore_ascii_case(d)));
    let wrong_kind = request
        .probe
        .is_some_and(|k| k != ProbeKind::Auto && Some(k.as_str()) != kind)
        || (request.dll.is_some() && kind != Some("jlink"));
    let wrong_selector = request
        .serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|selector| {
            !serde_json::from_value::<ProbeInfo>(status["probe"].clone()).is_ok_and(|info| {
                server::probe_factory::matches_selector(
                    &server::probe_factory::descriptor_from_info(&info),
                    selector,
                )
            })
        });
    if wrong_device || wrong_kind || wrong_selector {
        return Err(CliError::probe_busy(format!(
            "requested device or probe does not match daemon session: device={} backend={} serial={}",
            device.unwrap_or("unknown"), kind.unwrap_or("unknown"),
            status["probe"]["serial"].as_str().unwrap_or("unknown"))));
    }
    Ok(())
}

/// Detect whether a running daemon currently owns the probe.
/// Returns `Ok(Some(client))` when forwarding should be used, `Ok(None)` when
/// standalone probe access is safe, or `Err(PROBE_BUSY)` when `--no-daemon`
/// was set while a daemon is connected.
pub fn resolve_daemon(
    port: u16,
    no_daemon: bool,
    request: &Connection,
) -> Result<Option<DaemonClient>, CliError> {
    let Some(daemon) = DaemonClient::probe(port)? else {
        return Ok(None);
    };
    if !daemon.is_target_connected() {
        if daemon.status["controller"] == true {
            return Err(CliError::probe_busy(
                "debug controller is binding or recovering",
            ));
        }
        return Ok(None);
    }
    if no_daemon {
        return Err(CliError::probe_busy(format!(
            "probe is currently held by a running haltd daemon on port {port} (omit --no-daemon to forward via RPC)"
        )));
    }
    check_binding(request, daemon.status())?;
    Ok(Some(daemon))
}

fn rpc_over_stream(
    mut stream: TcpStream,
    port: u16,
    method: &str,
    params: Value,
) -> Result<Value, CliError> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .map_err(|e| CliError::usage(e.to_string()))?;

    let req = format!(
        "POST /api/rpc HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.write_all(&body))
        .and_then(|()| stream.flush())
        .map_err(|e| CliError::target(format!("daemon RPC write failed: {e}")))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| CliError::target(format!("daemon RPC read failed: {e}")))?;

    let body_bytes = extract_http_body(&raw)?;
    let reply: Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| CliError::target(format!("invalid JSON from daemon: {e}")))?;

    if let Some(error) = reply.get("error").filter(|v| !v.is_null()) {
        let message = error["message"]
            .as_str()
            .unwrap_or("daemon RPC error")
            .to_owned();
        return Err(decode_rpc_error(error, &message));
    }
    Ok(reply["result"].clone())
}

fn decode_rpc_error(error: &Value, message: &str) -> CliError {
    let rpc_code = error["code"].as_i64();
    if let Some(data) = error.get("data").filter(|v| !v.is_null()) {
        if let Ok(diag) = serde_json::from_value::<DiagnosticDto>(data.clone()) {
            if !(rpc_code == Some(-32602) && diag.code == "E_INTERNAL") {
                return CliError::from_diagnostic(&diag);
            }
        }
    }
    if rpc_code == Some(-32602) {
        return CliError::usage(message);
    }
    classify_rpc_error(message)
}

fn extract_http_body(raw: &[u8]) -> Result<Vec<u8>, CliError> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| CliError::target("malformed HTTP response from daemon"))?;
    let header_str = String::from_utf8_lossy(&raw[..sep]);
    let body = &raw[sep + 4..];

    let is_chunked = header_str.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    if is_chunked {
        decode_chunked(body)
    } else {
        Ok(body.to_vec())
    }
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, CliError> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = String::from_utf8_lossy(&data[..pos]);
        let hex_part = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| CliError::target("invalid chunked response from daemon"))?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err(CliError::target("truncated chunked response from daemon"));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

fn classify_rpc_error(message: &str) -> CliError {
    let lower = message.to_ascii_lowercase();
    if lower.contains("no symbol") || lower.contains("not found") || lower.contains("ambiguous") {
        if lower.contains("ambiguous") {
            return CliError::symbol("SYMBOL_AMBIGUOUS", message);
        }
        return CliError::symbol("SYMBOL_NOT_FOUND", message);
    }
    if lower.contains("no target is connected") {
        return CliError::no_probe(message);
    }
    if lower.contains("busy") {
        return CliError::probe_busy(message);
    }
    CliError::target(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_plain_and_chunked_http_bodies() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        assert_eq!(extract_http_body(plain).unwrap(), b"{\"ok\":true}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(extract_http_body(chunked).unwrap(), b"{\"a\":1}");
    }

    #[test]
    fn decodes_structured_diagnostic_errors_without_substring_guessing() {
        use crate::cli_error::exit_code;

        let open_err = decode_rpc_error(
            &json!({
                "code": -32000,
                "message": "opaque text",
                "data": { "id": 1002, "code": "E_PROBE_OPEN", "message": "opaque text" }
            }),
            "opaque text",
        );
        assert_eq!(open_err.exit_code, exit_code::NO_PROBE);
        assert_eq!(open_err.code, "PROBE_CONNECTION_FAILED");

        let busy_err = decode_rpc_error(
            &json!({
                "code": -32000,
                "message": "locked",
                "data": { "id": 1008, "code": "E_SESSION_BUSY", "message": "locked" }
            }),
            "locked",
        );
        assert_eq!(busy_err.exit_code, exit_code::PROBE_BUSY);

        let sym_not_found = decode_rpc_error(
            &json!({
                "code": -32000,
                "message": "missing symbol",
                "data": { "id": 1010, "code": "E_SYMBOL", "message": "missing symbol" }
            }),
            "missing symbol",
        );
        assert_eq!(sym_not_found.exit_code, exit_code::SYMBOL_ERROR);
        assert_eq!(sym_not_found.code, "SYMBOL_NOT_FOUND");

        let sym_ambig = decode_rpc_error(
            &json!({
                "code": -32000,
                "message": "ambiguous candidate",
                "data": { "id": 1010, "code": "E_SYMBOL", "message": "ambiguous candidate" }
            }),
            "ambiguous candidate",
        );
        assert_eq!(sym_ambig.exit_code, exit_code::SYMBOL_ERROR);
        assert_eq!(sym_ambig.code, "SYMBOL_AMBIGUOUS");

        let flash_err = decode_rpc_error(
            &json!({
                "code": -32000,
                "message": "flash protect",
                "data": { "id": 1005, "code": "E_FLASH", "message": "flash protect" }
            }),
            "flash protect",
        );
        assert_eq!(flash_err.exit_code, exit_code::TARGET_ERROR);
        assert_eq!(flash_err.code, "FLASH_ERROR");

        let cfg_err = decode_rpc_error(
            &json!({
                "code": -32000,
                "message": "bad config",
                "data": { "id": 1011, "code": "E_CONFIG", "message": "bad config" }
            }),
            "bad config",
        );
        assert_eq!(cfg_err.exit_code, exit_code::USAGE);

        let invalid_params = decode_rpc_error(
            &json!({
                "code": -32602,
                "message": "expr must be a string",
                "data": { "id": 1099, "code": "E_INTERNAL", "message": "expr must be a string" }
            }),
            "expr must be a string",
        );
        assert_eq!(invalid_params.exit_code, exit_code::USAGE);
    }
}
