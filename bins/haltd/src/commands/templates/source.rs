use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn rpc(addr: &str, method: &str, mut params: Value) -> Value {
    params["_pluginToken"] = json!(std::env::var("HALTD_PLUGIN_TOKEN").unwrap());
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(socket, "POST /api/rpc HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut reader = BufReader::new(socket);
    let mut header = String::new();
    while reader.read_line(&mut header).unwrap() > 0 && header != "\r\n" {
        header.clear();
    }
    let reply: Value = serde_json::from_reader(reader.take(65536)).unwrap();
    assert!(reply["error"].is_null(), "{}", reply["error"]);
    reply["result"].clone()
}

fn main() {
    let url = std::env::var("HALTD_DAEMON_URL").unwrap();
    let addr = url
        .strip_prefix("http://")
        .expect("local HTTP daemon")
        .trim_end_matches('/');
    let group = std::env::var("HALTD_PLUGIN_ID").unwrap();
    let series = rpc(
        addr,
        "source.register",
        json!({"name":"signal","sourceGroup":group,"unit":"V"}),
    );
    let start = Instant::now();
    loop {
        let value = (start.elapsed().as_secs_f64() * std::f64::consts::TAU).sin();
        rpc(
            addr,
            "timeline.push",
            json!({"seriesId":series["seriesId"],"timeMode":"serverNow","values":[value]}),
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
