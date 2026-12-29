//! Shared read-only subprocess command resolution and bounded pipe I/O helpers
//! used by both offline [`crate::host`] and streaming [`crate::stream_host`] hosts.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;

use crate::schema::OperatorRuntime;

pub(crate) const MAX_STDERR_BYTES: u64 = 64 * 1024;

/// Resolve a relative entry path against an optional manifest directory.
pub(crate) fn resolve_path(raw: &str, base: Option<&Path>) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(dir) = base {
        dir.join(p)
    } else {
        p.to_path_buf()
    }
}

/// Resolve an [`OperatorRuntime`] into an executable argv vector.
/// Returns `None` for in-process `BuiltinRust` runtimes.
pub fn resolve_runtime_command(
    runtime: &OperatorRuntime,
    manifest_dir: Option<&Path>,
) -> Option<Vec<String>> {
    match runtime {
        OperatorRuntime::BuiltinRust { .. } => None,
        OperatorRuntime::PythonSubprocess { script, python } => {
            let script_path = resolve_path(script, manifest_dir);
            let py_bin = python.as_deref().unwrap_or("python3");
            Some(vec![
                py_bin.to_owned(),
                script_path.to_string_lossy().into_owned(),
            ])
        }
        OperatorRuntime::CommandSubprocess { command } => {
            let mut resolved = command.clone();
            if let Some(first) = resolved.first_mut() {
                let p = Path::new(first.as_str());
                let exists_in_dir = manifest_dir.is_some_and(|dir| dir.join(p).is_file());
                if !p.is_absolute()
                    && (first.contains('/') || first.contains('\\') || exists_in_dir)
                {
                    *first = resolve_path(first, manifest_dir)
                        .to_string_lossy()
                        .into_owned();
                }
            }
            Some(resolved)
        }
    }
}

/// Build a read-only operator subprocess `Command` with scrubbed daemon/hardware env vars.
pub(crate) fn build_readonly_command(cmd: &[String]) -> Command {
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
    command
}

/// Spawn a bounded stdout line reader (`sync_channel(1)`) that caps each line at `max_line_len`.
///
/// Always drop the returned `Receiver` before joining the `JoinHandle` after terminating the
/// child so a blocked `tx.send` unblocks immediately.
pub(crate) fn spawn_bounded_stdout_reader(
    stdout: Option<ChildStdout>,
    max_line_len: u64,
) -> (
    mpsc::Receiver<Result<Option<String>, std::io::Error>>,
    thread::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::sync_channel::<Result<Option<String>, std::io::Error>>(1);
    let handle = thread::spawn(move || {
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
    (rx, handle)
}

/// Spawn a bounded stderr reader capped at [`MAX_STDERR_BYTES`].
pub(crate) fn spawn_bounded_stderr_reader(
    stderr: Option<ChildStderr>,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = String::new();
        if let Some(err) = stderr {
            let _ = err.take(MAX_STDERR_BYTES).read_to_string(&mut buf);
        }
        buf
    })
}
