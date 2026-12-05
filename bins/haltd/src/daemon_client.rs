//! Minimal stdlib-only HTTP JSON-RPC client for coexisting with `haltd serve`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use crate::cli_error::CliError;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct DaemonClient {
    port: u16,
    status: Value,
}

impl DaemonClient {
    /// Probe `127.0.0.1:<port>` for a running `haltd serve` instance.
    pub fn probe(port: u16) -> Option<Self> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(150)).ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
        let status = rpc_over_stream(stream, port, "session.status", json!({})).ok()?;
        Some(Self { port, status })
    }

    pub fn is_target_connected(&self) -> bool {
        self.status["connected"].as_bool().unwrap_or(false)
    }

    pub fn status(&self) -> &Value {
        &self.status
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

/// Detect whether a running daemon currently owns the probe.
/// Returns `Ok(Some(client))` when forwarding should be used, `Ok(None)` when
/// standalone probe access is safe, or `Err(PROBE_BUSY)` when `--no-daemon`
/// was set while a daemon is connected.
pub fn resolve_daemon(port: u16, no_daemon: bool) -> Result<Option<DaemonClient>, CliError> {
    let Some(daemon) = DaemonClient::probe(port) else {
        return Ok(None);
    };
    if !daemon.is_target_connected() {
        return Ok(None);
    }
    if no_daemon {
        return Err(CliError::probe_busy(format!(
            "probe is currently held by a running haltd daemon on port {port} (omit --no-daemon to forward via RPC)"
        )));
    }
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
        return Err(classify_rpc_error(&message));
    }
    Ok(reply["result"].clone())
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
}
