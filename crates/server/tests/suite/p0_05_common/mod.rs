//! Shared localhost HTTP JSON-RPC, DAP framing, and scratch-dir helpers for P0-05 tests.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(1);
static RPC_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let id = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("haltd-p005-{}-{label}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Send one JSON-RPC call over real localhost HTTP `POST /api/rpc`.
pub fn http_rpc(http_port: u16, method: &str, params: Value) -> Value {
    let id = RPC_SEQ.fetch_add(1, Ordering::Relaxed);
    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .expect("serialize rpc body");

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, http_port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect rpc");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .expect("write timeout");

    let req = format!(
        "POST /api/rpc HTTP/1.1\r\n\
         Host: 127.0.0.1:{http_port}\r\n\
         Content-Type: application/json\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes()).expect("write header");
    stream.write_all(&body).expect("write body");
    stream.flush().expect("flush rpc");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read rpc response");
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response separator");
    let headers = String::from_utf8_lossy(&raw[..sep]);
    let payload = &raw[sep + 4..];
    let bytes = if headers
        .lines()
        .any(|l| l.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(payload)
    } else {
        payload.to_vec()
    };
    serde_json::from_slice(&bytes).expect("parse rpc json")
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let len_str = String::from_utf8_lossy(&data[..pos]);
        let size = usize::from_str_radix(len_str.split(';').next().unwrap_or("").trim(), 16)
            .expect("chunk size");
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

/// Minimal synchronous DAP TCP test client speaking `Content-Length` framed JSON.
pub struct DapTestClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    seq: u64,
    pub events: Vec<Value>,
}

impl DapTestClient {
    pub fn connect(dap_port: u16) -> Self {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, dap_port));
        let stream =
            TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect dap");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("dap read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("dap write timeout");
        let reader = BufReader::new(stream.try_clone().expect("clone dap stream"));
        Self {
            writer: stream,
            reader,
            seq: 1,
            events: Vec::new(),
        }
    }

    pub fn request(&mut self, command: &str, arguments: Value) -> Value {
        let seq = self.seq;
        self.seq += 1;
        let payload = serde_json::to_vec(&json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        }))
        .expect("serialize dap request");
        let frame = format!("Content-Length: {}\r\n\r\n", payload.len());
        self.writer
            .write_all(frame.as_bytes())
            .expect("write dap header");
        self.writer.write_all(&payload).expect("write dap payload");
        self.writer.flush().expect("flush dap");

        loop {
            let msg = self.read_message();
            if msg["type"] == "event" {
                self.events.push(msg);
                continue;
            }
            if msg["type"] == "response" && msg["request_seq"] == json!(seq) {
                return msg;
            }
        }
    }

    fn read_message(&mut self) -> Value {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.reader.read_line(&mut line).expect("read dap header");
            assert!(n > 0, "unexpected EOF on DAP stream");
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, val)) = trimmed.split_once(':') {
                if name.eq_ignore_ascii_case("Content-Length") {
                    content_length = val.trim().parse().ok();
                }
            }
        }
        let len = content_length.expect("DAP Content-Length header");
        let mut body = vec![0u8; len];
        self.reader.read_exact(&mut body).expect("read dap body");
        serde_json::from_slice(&body).expect("parse dap json")
    }
}
