use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn rpc(addr: &str, method: &str, mut params: Value) -> Value {
    params["_pluginToken"] = json!(std::env::var("HALTD_PLUGIN_TOKEN").unwrap_or_default());
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
    let mut socket = TcpStream::connect(addr).expect("connect to haltd daemon");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set timeout");
    write!(
        socket,
        "POST /api/rpc HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .expect("write rpc");
    let mut reader = BufReader::new(socket);
    let mut header = String::new();
    while reader.read_line(&mut header).unwrap_or(0) > 0 && header != "\r\n" {
        header.clear();
    }
    serde_json::from_reader(reader.take(65536)).expect("parse rpc reply")
}

fn main() {
    // Request bounded mutations via `tool.request` and wait for controller approval
    // before invoking `tool.step`. This starter performs a read-only readiness check.
    if let Ok(url) = std::env::var("HALTD_DAEMON_URL") {
        let addr = url
            .strip_prefix("http://")
            .unwrap_or(&url)
            .trim_end_matches('/');
        let reply = rpc(addr, "session.status", json!({}));
        assert!(reply["error"].is_null(), "{}", reply["error"]);
    }
    eprintln!("Ready for an approved tool transaction");
    loop {
        std::thread::park();
    }
}
