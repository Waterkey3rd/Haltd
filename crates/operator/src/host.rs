//! Sandboxed offline operator host executing statically-linked Rust operators
//! and out-of-process Python/command read-only operators over NDJSON pipes.
//!
//! Enforces:
//! - Strict read-only policy (`manifest.read_only == true`; kills subprocesses attempting hardware actions)
//! - Bounded input bytes, output bytes, output amplification ratio, and wall-clock timeout
//! - Sidecar derived caching with zero mutation of the raw `OpenedRun`

use std::io::Write;
use std::path::Path;
use std::process::Child;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use haltd_run::{hash_file_blake3, OpenedRun};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::builtin::create_builtin;
use crate::cache::{CacheKeyInput, SidecarCache};
use crate::extract::{chunk_events, extract_run_events, ExtractOptions};
use crate::proc_io::{
    build_readonly_command, resolve_path, resolve_runtime_command, spawn_bounded_stderr_reader,
    spawn_bounded_stdout_reader,
};
use crate::schema::{
    DerivedOutput, DerivedPoint, DerivedSink, DerivedSpan, DerivedTableRow, DiagnosticCard,
    OperatorError, OperatorInputEvent, OperatorManifest, OperatorResult, OperatorRuntime,
    OperatorSessionContext, OPERATOR_SCHEMA_VERSION,
};

/// Resource & safety guardrails for operator execution (roadmap §5.1).
#[derive(Clone, Debug)]
pub struct ExecutionLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_output_amplification: f64,
    pub timeout: Duration,
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 32 * 1024 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
            max_output_amplification: 32.0,
            timeout: Duration::from_secs(10),
        }
    }
}

/// Request describing one read-only offline operator execution against an [`OpenedRun`].
#[derive(Clone, Debug)]
pub struct RunOperatorRequest<'a> {
    pub manifest: &'a OperatorManifest,
    /// Base directory used to resolve relative script paths in `PythonSubprocess` / `CommandSubprocess`.
    pub manifest_dir: Option<&'a Path>,
    pub config: Value,
    /// Optional read-only session metadata (e.g. `elfPath` for `defmt` decoders).
    pub session_context: OperatorSessionContext,
    pub extract: ExtractOptions,
    pub limits: ExecutionLimits,
    pub cache: Option<&'a SidecarCache>,
    pub upstream_graph_digest: String,
    pub time_policy: String,
}

impl<'a> RunOperatorRequest<'a> {
    pub fn new(manifest: &'a OperatorManifest) -> Self {
        Self {
            manifest,
            manifest_dir: None,
            config: json!({}),
            session_context: OperatorSessionContext::default(),
            extract: ExtractOptions::default(),
            limits: ExecutionLimits::default(),
            cache: None,
            upstream_graph_digest: "root".to_owned(),
            time_policy: "recompute_event_time".to_owned(),
        }
    }
}

/// Result of executing an operator, reporting whether it served from sidecar cache.
#[derive(Clone, Debug)]
pub struct OperatorExecution {
    pub output: DerivedOutput,
    pub cache_hit: bool,
    pub events_processed: usize,
    pub batches_delivered: usize,
}

/// Execute a read-only operator on an offline [`OpenedRun`] without touching hardware or raw files.
pub fn run_operator(
    run: &OpenedRun,
    req: &RunOperatorRequest<'_>,
) -> OperatorResult<OperatorExecution> {
    req.manifest.validate()?;
    let impl_digest = compute_impl_digest(req.manifest, req.manifest_dir)?;
    let key_input = CacheKeyInput::for_run(
        run,
        req.manifest,
        impl_digest,
        &req.config,
        &req.time_policy,
        &req.upstream_graph_digest,
        req.extract.time_range_ns,
    )?;
    let input_digest = key_input.input_digest();
    let cache_key = key_input.cache_key()?;

    if let Some(cache) = req.cache {
        if let Some(hit) = cache.get_derived(&run.summary().run_id, &cache_key)? {
            return Ok(OperatorExecution {
                output: hit,
                cache_hit: true,
                events_processed: 0,
                batches_delivered: 0,
            });
        }
    }

    let events = extract_run_events(run, &req.manifest.inputs, &req.extract);
    let batches = chunk_events(&events, req.extract.batch_size);
    let mut sink = DerivedSink::default();

    match &req.manifest.runtime {
        OperatorRuntime::BuiltinRust { name } => {
            let mut op = create_builtin(name, &req.config)?;
            for batch in &batches {
                op.process_batch(batch, &mut sink)?;
            }
            op.finish(&mut sink)?;
        }
        rt => {
            let cmd = resolve_runtime_command(rt, req.manifest_dir).ok_or_else(|| {
                OperatorError::ManifestInvalid("missing subprocess command".to_owned())
            })?;
            run_subprocess(
                &cmd,
                req.manifest,
                &req.config,
                &req.session_context,
                &run.summary().run_id,
                &batches,
                &req.limits,
                &mut sink,
            )?;
        }
    }

    let output = sink.into_output(
        req.manifest,
        run.summary().run_id.clone(),
        input_digest,
        cache_key,
    );
    if let Some(cache) = req.cache {
        cache.put_derived(&output)?;
    }
    Ok(OperatorExecution {
        output,
        cache_hit: false,
        events_processed: events.len(),
        batches_delivered: batches.len(),
    })
}

fn compute_impl_digest(
    manifest: &OperatorManifest,
    manifest_dir: Option<&Path>,
) -> OperatorResult<String> {
    match &manifest.runtime {
        OperatorRuntime::BuiltinRust { name } => {
            let tag = format!("builtin:{name}:{}", manifest.version);
            Ok(blake3::hash(tag.as_bytes()).to_hex().to_string())
        }
        OperatorRuntime::PythonSubprocess { script, .. } => {
            let path = resolve_path(script, manifest_dir);
            Ok(hash_file_blake3(&path)?)
        }
        OperatorRuntime::CommandSubprocess { command } => {
            let exe = resolve_path(&command[0], manifest_dir);
            if exe.is_file() {
                Ok(hash_file_blake3(&exe)?)
            } else {
                Ok(blake3::hash(command.join("\0").as_bytes())
                    .to_hex()
                    .to_string())
            }
        }
    }
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum HostToChild<'a> {
    Init {
        schema_version: u32,
        run_id: &'a str,
        operator_id: &'a str,
        config: &'a Value,
        read_only: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        streaming: bool,
        #[serde(default, skip_serializing_if = "OperatorSessionContext::is_empty")]
        context: &'a OperatorSessionContext,
    },
    Batch {
        events: &'a [OperatorInputEvent],
    },
    Finish,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum ChildToHost {
    WaveformPoint {
        track_id: String,
        track_name: String,
        #[serde(default)]
        unit: Option<String>,
        point: DerivedPoint,
    },
    TableRow {
        table_id: String,
        table_name: String,
        columns: Vec<String>,
        row: DerivedTableRow,
    },
    Span {
        span: DerivedSpan,
    },
    Diagnostic {
        card: DiagnosticCard,
    },
    Warning {
        message: String,
    },
    BatchDone,
    Done,
    /// Explicitly catch any forbidden hardware control attempt from an untrusted operator.
    #[serde(other)]
    UnknownOrForbidden,
}

#[allow(clippy::too_many_arguments)]
fn run_subprocess(
    cmd: &[String],
    manifest: &OperatorManifest,
    config: &Value,
    context: &OperatorSessionContext,
    run_id: &str,
    batches: &[&[OperatorInputEvent]],
    limits: &ExecutionLimits,
    sink: &mut DerivedSink,
) -> OperatorResult<()> {
    let mut payload = Vec::new();
    write_ndjson_line(
        &mut payload,
        &HostToChild::Init {
            schema_version: OPERATOR_SCHEMA_VERSION,
            run_id,
            operator_id: &manifest.id,
            config,
            read_only: true,
            streaming: false,
            context,
        },
    )?;
    for batch in batches {
        write_ndjson_line(&mut payload, &HostToChild::Batch { events: batch })?;
    }
    write_ndjson_line(&mut payload, &HostToChild::Finish)?;

    if payload.len() > limits.max_input_bytes {
        return Err(OperatorError::InputLimitExceeded {
            bytes: payload.len(),
            limit_bytes: limits.max_input_bytes,
        });
    }

    // Scrub hardware/daemon environment variables so subprocess cannot discover live probes.
    let mut child = build_readonly_command(cmd).spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let payload_len = payload.len();
    let writer = thread::spawn(move || {
        if let Some(mut s) = stdin {
            let _ = s.write_all(&payload);
        }
    });

    let stderr_reader = spawn_bounded_stderr_reader(stderr);
    let max_line_len = limits.max_output_bytes.saturating_add(1) as u64;
    let (rx, reader) = spawn_bounded_stdout_reader(stdout, max_line_len);

    let deadline = Instant::now() + limits.timeout;
    let result = read_output(
        &rx,
        &manifest.id,
        limits,
        deadline,
        payload_len,
        ReadUntil::Eof,
        sink,
    )
    .and_then(|saw_done| {
        wait_child_with_deadline(&mut child, deadline, &manifest.id, limits.timeout)
            .map(|status| (status, saw_done))
    });
    if result.is_err() {
        terminate_child(&mut child);
    }
    drop(rx);
    let _ = writer.join();
    let _ = reader.join();
    let stderr_text = stderr_reader.join().unwrap_or_default();

    let (status, saw_done) = result?;
    if !status.success() {
        return Err(OperatorError::SubprocessFailed {
            operator_id: manifest.id.clone(),
            code: status.code(),
            stderr: stderr_text.trim().to_owned(),
        });
    }
    if !saw_done {
        return Err(OperatorError::ProtocolViolation {
            operator_id: manifest.id.clone(),
            detail: "operator exited without emitting a 'done' message".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn write_ndjson_line<T: Serialize>(buf: &mut Vec<u8>, value: &T) -> OperatorResult<()> {
    serde_json::to_writer(&mut *buf, value)?;
    buf.push(b'\n');
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadUntil {
    BatchDone,
    Done,
    Eof,
}

/// Offline jobs drain through EOF even after done, so trailing output counts
/// against the job budget. Live jobs stop at the requested protocol barrier.
pub(crate) fn read_output(
    rx: &mpsc::Receiver<std::io::Result<Option<String>>>,
    operator_id: &str,
    limits: &ExecutionLimits,
    deadline: Instant,
    input_bytes: usize,
    until: ReadUntil,
    sink: &mut DerivedSink,
) -> OperatorResult<bool> {
    let input_floor = input_bytes.max(4096) as f64;
    let mut output_bytes = 0usize;
    let mut saw_done = false;
    let timeout = || OperatorError::TimeoutExceeded {
        operator_id: operator_id.to_owned(),
        timeout_ms: limits.timeout.as_millis() as u64,
    };
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(timeout)?;
        let line = match rx.recv_timeout(remaining) {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) | Err(mpsc::RecvTimeoutError::Disconnected) if until == ReadUntil::Eof => {
                return Ok(saw_done)
            }
            Ok(Ok(None)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(OperatorError::ProtocolViolation {
                    operator_id: operator_id.to_owned(),
                    detail: "streaming operator exited unexpectedly".to_owned(),
                })
            }
            Ok(Err(err)) => return Err(OperatorError::Io(err)),
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout()),
        };
        output_bytes = output_bytes.saturating_add(line.len());
        let ratio = output_bytes as f64 / input_floor;
        if output_bytes > limits.max_output_bytes || ratio > limits.max_output_amplification {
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
        match apply_child_message(trimmed, operator_id, sink)? {
            Some(ReadUntil::Done) if until == ReadUntil::Eof => saw_done = true,
            Some(ReadUntil::Done) => return Ok(true),
            Some(ReadUntil::BatchDone) if until == ReadUntil::BatchDone => return Ok(false),
            _ => {}
        }
    }
}

fn apply_child_message(
    trimmed: &str,
    operator_id: &str,
    sink: &mut DerivedSink,
) -> OperatorResult<Option<ReadUntil>> {
    let raw: Value =
        serde_json::from_str(trimmed).map_err(|e| OperatorError::ProtocolViolation {
            operator_id: operator_id.to_owned(),
            detail: format!("invalid JSON line from operator: {e}"),
        })?;
    let msg_type = raw["type"].as_str().unwrap_or("").to_owned();
    if is_forbidden_action(&msg_type) {
        return Err(OperatorError::HardwareActionForbidden {
            operator_id: operator_id.to_owned(),
            detail: format!("forbidden message type {msg_type:?}"),
        });
    }
    let parsed: ChildToHost =
        serde_json::from_value(raw).map_err(|e| OperatorError::ProtocolViolation {
            operator_id: operator_id.to_owned(),
            detail: format!("malformed operator message {msg_type:?}: {e}"),
        })?;
    match parsed {
        ChildToHost::WaveformPoint {
            track_id,
            track_name,
            unit,
            point,
        } => sink.push_waveform_point(&track_id, &track_name, unit.as_deref(), point),
        ChildToHost::TableRow {
            table_id,
            table_name,
            columns,
            row,
        } => {
            let col_refs: Vec<&str> = columns.iter().map(String::as_str).collect();
            sink.push_table_row(&table_id, &table_name, &col_refs, row);
        }
        ChildToHost::Span { span } => sink.push_span(span),
        ChildToHost::Diagnostic { card } => sink.push_diagnostic(card),
        ChildToHost::Warning { message } => sink.push_warning(message),
        ChildToHost::BatchDone => return Ok(Some(ReadUntil::BatchDone)),
        ChildToHost::Done => return Ok(Some(ReadUntil::Done)),
        ChildToHost::UnknownOrForbidden => {
            return Err(OperatorError::ProtocolViolation {
                operator_id: operator_id.to_owned(),
                detail: format!("unsupported message type {msg_type:?}"),
            });
        }
    }
    Ok(None)
}

fn is_forbidden_action(msg_type: &str) -> bool {
    matches!(
        msg_type,
        "hardwareCommand"
            | "hardware_command"
            | "writeMem"
            | "write_mem"
            | "resetTarget"
            | "reset_target"
            | "halt"
            | "resume"
            | "flash"
            | "rpc"
    )
}

pub(crate) fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn wait_child_with_deadline(
    child: &mut Child,
    deadline: Instant,
    operator_id: &str,
    timeout: Duration,
) -> OperatorResult<std::process::ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            terminate_child(child);
            return Err(OperatorError::TimeoutExceeded {
                operator_id: operator_id.to_owned(),
                timeout_ms: timeout.as_millis() as u64,
            });
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::OperatorInputDecl;

    fn run_inline_py(code: &str, max_output_bytes: usize) -> OperatorResult<()> {
        let manifest = OperatorManifest {
            schema_version: OPERATOR_SCHEMA_VERSION,
            id: "test.offline.cap".into(),
            version: "1".into(),
            description: String::new(),
            runtime: OperatorRuntime::CommandSubprocess {
                command: vec!["python3".into(), "-c".into(), code.into()],
            },
            read_only: true,
            inputs: vec![OperatorInputDecl::RawRtt { channel: 3 }],
            outputs: vec![],
            knowledge_version: "v1".into(),
        };
        let cmd = resolve_runtime_command(&manifest.runtime, None).unwrap();
        let mut sink = DerivedSink::default();
        run_subprocess(
            &cmd,
            &manifest,
            &Value::Null,
            &OperatorSessionContext::default(),
            "run-test",
            &[],
            &ExecutionLimits {
                timeout: Duration::from_millis(500),
                max_output_bytes,
                ..Default::default()
            },
            &mut sink,
        )
    }

    #[test]
    fn offline_requires_done_and_checks_output_through_eof() {
        assert!(matches!(
            run_inline_py("pass", 4096),
            Err(OperatorError::ProtocolViolation { .. })
        ));
        let trailing = r#"print('{"type":"done"}'); print("x" * 5000)"#;
        assert!(matches!(
            run_inline_py(trailing, 4096),
            Err(OperatorError::OutputAmplificationExceeded { .. })
        ));
    }

    #[test]
    fn offline_unterminated_line_and_stdout_flood_are_capped() {
        let res = run_inline_py(
            "import sys, time; sys.stdout.write('x' * 10000); sys.stdout.flush(); time.sleep(5)",
            4096,
        );
        assert!(matches!(
            res,
            Err(OperatorError::OutputAmplificationExceeded { .. })
        ));

        let flood = run_inline_py(
            r#"while True:
    print('{"type":"warning","message":"offline-flood-0123456789"}', flush=True)"#,
            4096,
        );
        assert!(matches!(
            flood,
            Err(OperatorError::OutputAmplificationExceeded { .. })
        ));
    }
}
