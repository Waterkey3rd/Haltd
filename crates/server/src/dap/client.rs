use std::io::{BufWriter, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::diagnose::Diagnostic;
use crate::protocol::write_message;

pub type Handled = Result<Value, Diagnostic>;

/// Sends messages back to the client from any thread.
#[derive(Clone)]
pub struct Client {
    writer: Arc<Mutex<(BufWriter<TcpStream>, i64)>>,
}

impl Client {
    pub fn new(stream: TcpStream) -> Self {
        Self {
            writer: Arc::new(Mutex::new((BufWriter::new(stream), 1))),
        }
    }

    fn send(&self, mut message: Value) {
        let mut guard = self.writer.lock().expect("writer lock");
        let (writer, seq) = &mut *guard;
        message["seq"] = json!(*seq);
        *seq += 1;
        if let Err(error) = write_message(writer, &message).and_then(|()| writer.flush()) {
            tracing::debug!("client write failed: {error}");
        }
    }

    pub fn event(&self, name: &str, body: Value) {
        self.send(json!({"type": "event", "event": name, "body": body}));
    }

    pub fn respond(&self, request: &Value, result: Handled) {
        let mut response = json!({
            "type": "response",
            "request_seq": request["seq"],
            "command": request["command"],
            "success": result.is_ok(),
        });
        match result {
            Ok(body) => response["body"] = body,
            Err(diag) => {
                response["message"] = json!(diag.message);
                response["body"] = json!({
                    "error": {
                        "id": diag.id,
                        "format": "{message}",
                        "variables": {
                            "message": diag.user_summary(),
                            "code": diag.code,
                        },
                        "showUser": diag.show_user,
                    },
                    "haltd": diag,
                });
            }
        }
        self.send(response);
    }

    pub fn console(&self, text: &str) {
        self.event(
            "output",
            json!({"category": "console", "output": format!("{text}\n")}),
        );
    }
}
