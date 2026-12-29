//! Persistent streaming read-only operator session (`StreamingOperatorSession`).
//!
//! Runs the exact same built-in Rust or Python/command `ReadOnlyOperator` incrementally
//! on live real-time streams (`Tsdb`/`Rtt`/external bytes) while enforcing identical
//! read-only, env-scrubbing, timeout, output-amplification, and forbidden-action guardrails
//! as offline [`crate::host::run_operator`].

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use serde_json::Value;

use crate::builtin::{create_builtin, ReadOnlyOperator};
use crate::host::{
    apply_child_message, resolve_path, terminate_child, wait_child_with_deadline,
    write_ndjson_line, ExecutionLimits, HostToChild,
};
use crate::schema::{
    DerivedOutput, DerivedSink, OperatorError, OperatorInputEvent, OperatorManifest,
    OperatorResult, OperatorRuntime, OperatorSessionContext, OPERATOR_SCHEMA_VERSION,
};

/// Persistent streaming read-only operator session shared across live daemon streams and tests.
pub struct StreamingOperatorSession {
    manifest: OperatorManifest,
    run_id: String,
    limits: ExecutionLimits,
    inner: StreamingInner,
}

enum StreamingInner {
    Builtin(Box<dyn ReadOnlyOperator + Send>),
    Subprocess {
        child: Child,
        stdin: PipeWriter,
        rx: mpsc::Receiver<Result<Option<String>, std::io::Error>>,
        _reader: thread::JoinHandle<()>,
        _stderr_reader: thread::JoinHandle<String>,
    },
}

impl StreamingOperatorSession {
    /// Start a persistent read-only operator session (built-in Rust or long-lived subprocess).
    pub fn spawn(
        manifest: OperatorManifest,
        manifest_dir: Option<&Path>,
        config: &Value,
        run_id: impl Into<String>,
        limits: ExecutionLimits,
    ) -> OperatorResult<Self> {
        Self::spawn_with_context(
            manifest,
            manifest_dir,
            config,
            &OperatorSessionContext::default(),
            run_id,
            limits,
        )
    }

    /// Start a persistent read-only operator session with explicit read-only session context
    /// (e.g. `elfPath`, `firmwareDigest`, `workspace` for `defmt` decoders).
    pub fn spawn_with_context(
        manifest: OperatorManifest,
        manifest_dir: Option<&Path>,
        config: &Value,
        context: &OperatorSessionContext,
        run_id: impl Into<String>,
        limits: ExecutionLimits,
    ) -> OperatorResult<Self> {
        manifest.validate()?;
        let run_id = run_id.into();
        let inner = match &manifest.runtime {
            OperatorRuntime::BuiltinRust { name } => {
                StreamingInner::Builtin(create_builtin(name, config)?)
            }
            OperatorRuntime::PythonSubprocess { script, python } => {
                let script_path = resolve_path(script, manifest_dir);
                let py_bin = python.as_deref().unwrap_or("python3");
                let cmd = vec![
                    py_bin.to_owned(),
                    script_path.to_string_lossy().into_owned(),
                ];
                spawn_streaming_child(&cmd, &manifest, config, context, &run_id, &limits)?
            }
            OperatorRuntime::CommandSubprocess { command } => {
                let mut resolved = command.clone();
                if let Some(first) = resolved.first_mut() {
                    if first.contains('/') || first.contains('\\') {
                        *first = resolve_path(first, manifest_dir)
                            .to_string_lossy()
                            .into_owned();
                    }
                }
                spawn_streaming_child(&resolved, &manifest, config, context, &run_id, &limits)?
            }
        };
        Ok(Self {
            manifest,
            run_id,
            limits,
            inner,
        })
    }

    pub fn manifest(&self) -> &OperatorManifest {
        &self.manifest
    }

    /// Feed one incremental event batch and return the derived outputs emitted for this batch.
    pub fn process_batch(
        &mut self,
        events: &[OperatorInputEvent],
    ) -> OperatorResult<DerivedOutput> {
        let mut sink = DerivedSink::default();
        self.feed(events, &mut sink)?;
        Ok(sink.into_output(
            &self.manifest,
            self.run_id.clone(),
            "live".to_owned(),
            String::new(),
        ))
    }

    fn feed(
        &mut self,
        events: &[OperatorInputEvent],
        sink: &mut DerivedSink,
    ) -> OperatorResult<()> {
        match &mut self.inner {
            StreamingInner::Builtin(op) => {
                op.process_batch(events, sink)?;
            }
            StreamingInner::Subprocess {
                child, stdin, rx, ..
            } => {
                let mut line_buf = Vec::new();
                write_ndjson_line(&mut line_buf, &HostToChild::Batch { events })?;
                if line_buf.len() > self.limits.max_input_bytes {
                    return Err(OperatorError::InputLimitExceeded {
                        bytes: line_buf.len(),
                        limit_bytes: self.limits.max_input_bytes,
                    });
                }
                let input_floor = line_buf.len().max(4096) as f64;
                let deadline = stdin.send(child, line_buf, &self.manifest.id, &self.limits)?;
                read_until_barrier(
                    child,
                    rx,
                    &self.manifest.id,
                    &self.limits,
                    deadline,
                    input_floor,
                    true,
                    sink,
                )?;
            }
        }
        Ok(())
    }

    /// Collect a fixture through the live protocol with one sink, including finish output.
    pub fn collect_batches(
        mut self,
        batches: &[&[OperatorInputEvent]],
    ) -> OperatorResult<DerivedOutput> {
        let mut sink = DerivedSink::default();
        for batch in batches {
            self.feed(batch, &mut sink)?;
        }
        self.finish_into(sink)
    }

    /// Flush final outputs and terminate the operator cleanly.
    pub fn finish(self) -> OperatorResult<DerivedOutput> {
        self.finish_into(DerivedSink::default())
    }

    fn finish_into(mut self, mut sink: DerivedSink) -> OperatorResult<DerivedOutput> {
        match &mut self.inner {
            StreamingInner::Builtin(op) => {
                op.finish(&mut sink)?;
            }
            StreamingInner::Subprocess {
                child, stdin, rx, ..
            } => {
                let mut line_buf = Vec::new();
                write_ndjson_line(&mut line_buf, &HostToChild::Finish)?;
                let deadline = stdin.send(child, line_buf, &self.manifest.id, &self.limits)?;
                let res = read_until_barrier(
                    child,
                    rx,
                    &self.manifest.id,
                    &self.limits,
                    deadline,
                    4096.0,
                    false,
                    &mut sink,
                );
                res?;
                wait_child_with_deadline(child, deadline, &self.manifest.id, self.limits.timeout)?;
            }
        }
        Ok(sink.into_output(
            &self.manifest,
            self.run_id.clone(),
            "live".to_owned(),
            String::new(),
        ))
    }
}

impl Drop for StreamingOperatorSession {
    fn drop(&mut self) {
        if let StreamingInner::Subprocess { child, .. } = &mut self.inner {
            terminate_child(child);
        }
    }
}

// A blocked OS pipe write must not prevent the session owner from killing
// the child. Only one request can be outstanding, including initialization.
struct PipeWriter {
    requests: mpsc::SyncSender<Vec<u8>>,
    replies: mpsc::Receiver<std::io::Result<()>>,
}

impl PipeWriter {
    fn new(mut pipe: std::process::ChildStdin) -> Self {
        let (requests, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (tx, replies) = mpsc::sync_channel(1);
        thread::spawn(move || {
            while let Ok(buf) = rx.recv() {
                let result = pipe.write_all(&buf).and_then(|_| pipe.flush());
                if tx.send(result).is_err() {
                    break;
                }
            }
        });
        Self { requests, replies }
    }

    fn send(
        &self,
        child: &mut Child,
        buf: Vec<u8>,
        id: &str,
        limits: &ExecutionLimits,
    ) -> OperatorResult<Instant> {
        let deadline = Instant::now() + limits.timeout;
        if self.requests.try_send(buf).is_ok() {
            if let Ok(result) = self
                .replies
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                if let Err(err) = result {
                    terminate_child(child);
                    return Err(OperatorError::Io(err));
                }
                return Ok(deadline);
            }
        }
        terminate_child(child);
        Err(OperatorError::TimeoutExceeded {
            operator_id: id.to_owned(),
            timeout_ms: limits.timeout.as_millis() as u64,
        })
    }
}

fn spawn_streaming_child(
    cmd: &[String],
    manifest: &OperatorManifest,
    config: &Value,
    context: &OperatorSessionContext,
    run_id: &str,
    limits: &ExecutionLimits,
) -> OperatorResult<StreamingInner> {
    let mut command = Command::new(&cmd[0]);
    if cmd.len() > 1 {
        command.args(&cmd[1..]);
    }
    command
        .env_remove("HALTD_DLL")
        .env_remove("HALTD_PORT")
        .env_remove("HALTD_ALLOW_WRITE")
        .env("HALTD_OPERATOR_READ_ONLY", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut init_buf = Vec::new();
    write_ndjson_line(
        &mut init_buf,
        &HostToChild::Init {
            schema_version: OPERATOR_SCHEMA_VERSION,
            run_id,
            operator_id: &manifest.id,
            config,
            read_only: true,
            streaming: true,
            context,
        },
    )?;
    if init_buf.len() > limits.max_input_bytes {
        return Err(OperatorError::InputLimitExceeded {
            bytes: init_buf.len(),
            limit_bytes: limits.max_input_bytes,
        });
    }
    let mut child = command.spawn()?;
    let stdin = PipeWriter::new(child.stdin.take().expect("piped stdin"));
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stderr_reader = thread::spawn(move || {
        let mut buf = String::new();
        if let Some(err) = stderr {
            let _ = err.take(64 * 1024).read_to_string(&mut buf);
        }
        buf
    });
    let (tx, rx) = mpsc::sync_channel::<Result<Option<String>, std::io::Error>>(1);
    let max_line_len = limits.max_output_bytes.saturating_add(1) as u64;
    let reader = thread::spawn(move || {
        let Some(out) = stdout else {
            let _ = tx.send(Ok(None));
            return;
        };
        let mut br = BufReader::new(out);
        loop {
            let mut line = String::new();
            match (&mut br).take(max_line_len).read_line(&mut line) {
                Ok(0) => {
                    let _ = tx.send(Ok(None));
                    break;
                }
                Ok(_) => {
                    if tx.send(Ok(Some(line))).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });
    stdin.send(&mut child, init_buf, &manifest.id, limits)?;
    Ok(StreamingInner::Subprocess {
        child,
        stdin,
        rx,
        _reader: reader,
        _stderr_reader: stderr_reader,
    })
}

#[allow(clippy::too_many_arguments)]
fn read_until_barrier(
    child: &mut Child,
    rx: &mpsc::Receiver<Result<Option<String>, std::io::Error>>,
    operator_id: &str,
    limits: &ExecutionLimits,
    deadline: Instant,
    input_floor: f64,
    stop_on_batch_done: bool,
    sink: &mut DerivedSink,
) -> OperatorResult<()> {
    let mut output_bytes = 0usize;
    let mut saw_done = false;
    loop {
        let now = Instant::now();
        if now >= deadline {
            terminate_child(child);
            return Err(OperatorError::TimeoutExceeded {
                operator_id: operator_id.to_owned(),
                timeout_ms: limits.timeout.as_millis() as u64,
            });
        }
        let rem = deadline.saturating_duration_since(now);
        match rx.recv_timeout(rem) {
            Ok(Ok(Some(line))) => {
                output_bytes = output_bytes.saturating_add(line.len());
                let ratio = output_bytes as f64 / input_floor;
                if output_bytes > limits.max_output_bytes || ratio > limits.max_output_amplification
                {
                    terminate_child(child);
                    return Err(OperatorError::OutputAmplificationExceeded {
                        operator_id: operator_id.to_owned(),
                        output_bytes,
                        limit_bytes: limits.max_output_bytes,
                        ratio,
                    });
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if stop_on_batch_done {
                    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                        if v["type"].as_str() == Some("batchDone") {
                            return Ok(());
                        }
                    }
                }
                if let Err(err) = apply_child_message(trimmed, operator_id, sink, &mut saw_done) {
                    terminate_child(child);
                    return Err(err);
                }
                if saw_done {
                    return Ok(());
                }
            }
            Ok(Ok(None)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if saw_done {
                    return Ok(());
                }
                return Err(OperatorError::ProtocolViolation {
                    operator_id: operator_id.to_owned(),
                    detail: "streaming operator exited unexpectedly".to_owned(),
                });
            }
            Ok(Err(e)) => {
                terminate_child(child);
                return Err(OperatorError::Io(e));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                terminate_child(child);
                return Err(OperatorError::TimeoutExceeded {
                    operator_id: operator_id.to_owned(),
                    timeout_ms: limits.timeout.as_millis() as u64,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn start(code: &str, config: Value) -> OperatorResult<StreamingOperatorSession> {
        let manifest = OperatorManifest {
            schema_version: OPERATOR_SCHEMA_VERSION,
            id: "test.pipe".into(),
            version: "1".into(),
            description: String::new(),
            runtime: OperatorRuntime::CommandSubprocess {
                command: vec!["python3".into(), "-c".into(), code.into()],
            },
            read_only: true,
            inputs: vec![crate::schema::OperatorInputDecl::RawRtt { channel: 3 }],
            outputs: vec![],
            knowledge_version: "v1".into(),
        };
        StreamingOperatorSession::spawn(
            manifest,
            None,
            &config,
            "test",
            ExecutionLimits {
                timeout: Duration::from_millis(300),
                max_output_bytes: 4096,
                ..Default::default()
            },
        )
    }

    #[test]
    fn blocked_init_write_is_timed_out() {
        let result = start(
            "import time; time.sleep(5)",
            Value::String("x".repeat(2_000_000)),
        );
        assert!(matches!(result, Err(OperatorError::TimeoutExceeded { .. })));
    }

    #[test]
    fn unterminated_output_is_capped() {
        let mut session = start("import sys,time; input(); input(); sys.stdout.write('x'*5000); sys.stdout.flush(); time.sleep(5)", Value::Null).unwrap();
        assert!(matches!(
            session.process_batch(&[]),
            Err(OperatorError::OutputAmplificationExceeded { .. })
        ));
    }

    #[test]
    fn done_cannot_extend_finish_deadline() {
        let session = start(
            r#"import time; input(); input(); print('{"type":"done"}',flush=True); time.sleep(5)"#,
            Value::Null,
        )
        .unwrap();
        assert!(matches!(
            session.finish(),
            Err(OperatorError::TimeoutExceeded { .. })
        ));
    }
}
