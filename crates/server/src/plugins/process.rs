//! Child process supervision, RPC permission mapping, and command resolution
//! for long-lived `source` and `tool` plugins.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use haltd_operator::{OperatorRuntime, PluginManifest, PluginPermission, PluginRole};
use haltd_session::broker::{ClientRole, ControlBroker, Requester};
use tsdb::Tsdb;

use crate::runtime::ExternalSourceRegistry;

use super::PluginRunState;

const MAX_CRASH_RESTARTS: u32 = 3;

pub(super) fn required_permission_for_rpc(method: &str) -> Option<PluginPermission> {
    match method {
        "session.status"
        | "timeline.list"
        | "timeline.query"
        | "timeline.stats"
        | "timeline.search"
        | "analysis.spectrum"
        | "events.query"
        | "rtt.status"
        | "rtt.channels"
        | "rtt.signals"
        | "rtt.read"
        | "source.list"
        | "source.readBytes"
        | "source.derivedOverlays"
        | "read.published"
        | "read.ram"
        | "run.status"
        | "run.list"
        | "run.summary"
        | "view.open"
        | "view.snapshot"
        | "view.close"
        | "pack.matrix" => Some(PluginPermission::Read),
        "timeline.subscribe"
        | "timeline.unsubscribe"
        | "rtt.subscribe"
        | "rtt.unsubscribe"
        | "source.subscribeBytes"
        | "source.unsubscribeBytes" => Some(PluginPermission::Subscribe),
        "source.register" | "source.unregister" | "timeline.push" | "source.pushBytes" => {
            Some(PluginPermission::Push)
        }
        "tool.request" | "tool.step" | "tool.cancel" | "tool.finish" => {
            Some(PluginPermission::Lease)
        }
        "control.request" => Some(PluginPermission::Control),
        _ => None,
    }
}

pub(super) fn resolve_plugin_command(
    manifest: &PluginManifest,
    dir: &Path,
) -> Result<Vec<String>, String> {
    let rt = manifest
        .resolved_runtime()
        .ok_or_else(|| format!("plugin {:?} has no runnable entry", manifest.id))?;
    match rt {
        OperatorRuntime::PythonSubprocess { script, python } => {
            let p = Path::new(&script);
            let full = if p.is_absolute() {
                p.to_path_buf()
            } else {
                dir.join(p)
            };
            Ok(vec![
                python.unwrap_or_else(|| "python3".to_owned()),
                full.to_string_lossy().into_owned(),
            ])
        }
        OperatorRuntime::CommandSubprocess { mut command } => {
            if let Some(first) = command.first_mut() {
                let p = Path::new(first.as_str());
                if !p.is_absolute()
                    && (first.contains('/') || first.contains('\\') || dir.join(p).is_file())
                {
                    *first = dir.join(p).to_string_lossy().into_owned();
                }
            }
            Ok(command)
        }
        OperatorRuntime::BuiltinRust { name } => Err(format!(
            "built-in Rust plugin {name:?} runs in-process, not as a child process"
        )),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn supervise_child_loop(
    manifest: PluginManifest,
    cmd: Vec<String>,
    dir: PathBuf,
    daemon_url: String,
    tokens: super::TokenRegistry,
    extra_env: BTreeMap<String, String>,
    config_json: String,
    tsdb: Arc<Tsdb>,
    external: Arc<ExternalSourceRegistry>,
    broker: Arc<ControlBroker>,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<PluginRunState>>,
) {
    let plugin_id = manifest.id.clone();
    let role = manifest.role;
    let mut restarts = 0u32;
    loop {
        if stop.load(Ordering::SeqCst) {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Stopped;
            return;
        }
        let (token, requester_id) = super::PluginSupervisor::mint_grant(&tokens, &manifest);
        let mut command = Command::new(&cmd[0]);
        if cmd.len() > 1 {
            command.args(&cmd[1..]);
        }
        command
            .current_dir(&dir)
            .env_remove("HALTD_DLL")
            .env_remove("HALTD_ALLOW_WRITE")
            .env("HALTD_DAEMON_URL", &daemon_url)
            .env("HALTD_PLUGIN_ID", &plugin_id)
            .env("HALTD_PLUGIN_ROLE", role.as_str())
            .env("HALTD_PLUGIN_CONFIG", &config_json)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in &extra_env {
            command.env(k, v);
        }

        command.env("HALTD_PLUGIN_TOKEN", &token);
        let mut child: Child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                tokens
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&token);
                *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Crashed {
                    restarts,
                    last_error: format!("spawn failed: {err}"),
                };
                return;
            }
        };
        let stderr_pipe = child.stderr.take();
        let stderr_reader = thread::spawn(move || {
            let mut buf = String::new();
            if let Some(err) = stderr_pipe {
                let _ = err.take(2048).read_to_string(&mut buf);
            }
            buf.trim().to_owned()
        });
        *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Running { restarts };

        let exit_detail = loop {
            if stop.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_reader.join();
                break "stopped by host".into();
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    let stderr_msg = stderr_reader.join().unwrap_or_default();
                    if stderr_msg.is_empty() {
                        break format!("exited with {status}");
                    }
                    break format!("exited with {status}: {stderr_msg}");
                }
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(err) => {
                    let _ = stderr_reader.join();
                    break format!("wait error: {err}");
                }
            }
        };

        // Clean up owned external series & latch RecoveryRequired if a tool crashed mid-transaction.
        tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        if role == PluginRole::Tool {
            let requester = Requester::new(requester_id, ClientRole::Cli);
            broker
                .on_tool_requester_exit(&requester, &format!("plugin {plugin_id}: {exit_detail}"));
        }
        external.unregister_by_owner(&tsdb, &plugin_id);
        if stop.load(Ordering::SeqCst) {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Stopped;
            return;
        }

        if restarts >= MAX_CRASH_RESTARTS {
            *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Crashed {
                restarts,
                last_error: exit_detail,
            };
            return;
        }
        restarts += 1;
        *state.lock().unwrap_or_else(|e| e.into_inner()) = PluginRunState::Crashed {
            restarts,
            last_error: exit_detail,
        };
        let backoff = Duration::from_millis(200 * u64::from(restarts));
        let mut waited = Duration::ZERO;
        while waited < backoff && !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(25));
            waited += Duration::from_millis(25);
        }
    }
}
