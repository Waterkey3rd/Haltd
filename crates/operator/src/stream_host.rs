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
    apply_child_message, resolve_path, terminate_child, write_ndjson_line, ExecutionLimits,
    HostToChild,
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
        stdin: std::process::ChildStdin,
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
                spawn_streaming_child(&cmd, &manifest, config, context, &run_id)?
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
                spawn_streaming_child(&resolved, &manifest, config, context, &run_id)?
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
        match &mut self.inner {
            StreamingInner::Builtin(op) => {
                op.process_batch(events, &mut sink)?;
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
                stdin.write_all(&line_buf)?;
                stdin.flush()?;
                let input_floor = line_buf.len().max(4096) as f64;
                read_until_barrier(
                    child,
                    rx,
                    &self.manifest.id,
                    &self.limits,
                    input_floor,
                    true,
                    &mut sink,
                )?;
            }
        }
        Ok(sink.into_output(
            &self.manifest,
            self.run_id.clone(),
            "live".to_owned(),
            String::new(),
        ))
    }

    /// Flush final outputs and terminate the operator cleanly.
    pub fn finish(mut self) -> OperatorResult<DerivedOutput> {
        let mut sink = DerivedSink::default();
        match &mut self.inner {
            StreamingInner::Builtin(op) => {
                op.finish(&mut sink)?;
            }
            StreamingInner::Subprocess {
                child, stdin, rx, ..
            } => {
                let mut line_buf = Vec::new();
                write_ndjson_line(&mut line_buf, &HostToChild::Finish)?;
                let _ = stdin.write_all(&line_buf);
                let _ = stdin.flush();
                let res = read_until_barrier(
                    child,
                    rx,
                    &self.manifest.id,
                    &self.limits,
                    4096.0,
                    false,
                    &mut sink,
                );
                let _ = child.wait();
                res?;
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

fn spawn_streaming_child(
    cmd: &[String],
    manifest: &OperatorManifest,
    config: &Value,
    context: &OperatorSessionContext,
    run_id: &str,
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

    let mut child = command.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| OperatorError::ManifestInvalid("failed to capture child stdin".into()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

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
    stdin.write_all(&init_buf)?;
    stdin.flush()?;

    let stderr_reader = thread::spawn(move || {
        let mut buf = String::new();
        if let Some(err) = stderr {
            let _ = err.take(64 * 1024).read_to_string(&mut buf);
        }
        buf
    });
    let (tx, rx) = mpsc::channel::<Result<Option<String>, std::io::Error>>();
    let reader = thread::spawn(move || {
        let Some(out) = stdout else {
            let _ = tx.send(Ok(None));
            return;
        };
        let mut br = BufReader::new(out);
        loop {
            let mut line = String::new();
            match br.read_line(&mut line) {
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
    Ok(StreamingInner::Subprocess {
        child,
        stdin,
        rx,
        _reader: reader,
        _stderr_reader: stderr_reader,
    })
}

fn read_until_barrier(
    child: &mut Child,
    rx: &mpsc::Receiver<Result<Option<String>, std::io::Error>>,
    operator_id: &str,
    limits: &ExecutionLimits,
    input_floor: f64,
    stop_on_batch_done: bool,
    sink: &mut DerivedSink,
) -> OperatorResult<()> {
    let deadline = Instant::now() + limits.timeout;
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
