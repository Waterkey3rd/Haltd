//! Offline plugin scaffold, discovery, and zero-hardware self-test CLI
//! (`haltd plugin init | list | test`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Subcommand;
use haltd_operator::{
    chunk_events, discover_plugins, extract_run_events, generate_offline_fixtures, run_operator,
    ExecutionLimits, ExtractOptions, PluginManifest, PluginOrigin, PluginRole, RunOperatorRequest,
    StreamingOperatorSession, PLUGIN_MANIFEST_FILE,
};
use haltd_run::OpenedRun;
use serde_json::{json, Value};

use crate::cli_error::CliError;

#[derive(Subcommand)]
pub(crate) enum PluginCommand {
    /// Generate a minimal arch-neutral plugin scaffold (`haltd-plugin.yaml` + starter code).
    Init {
        /// Target plugin directory to create.
        dir: PathBuf,
        /// Plugin role (`source`, `operator`, `tool`, or `pack`).
        #[arg(long, default_value = "operator", value_parser = ["source", "operator", "tool", "pack"])]
        role: String,
        /// Starter language (`python` or `rust`).
        #[arg(long, default_value = "python", value_parser = ["python", "rust"])]
        lang: String,
        /// Reverse-domain plugin ID (defaults to `com.local.<dir_name>`).
        #[arg(long)]
        id: Option<String>,
        /// Human-readable plugin name.
        #[arg(long)]
        name: Option<String>,
        /// Overwrite existing scaffold files if present.
        #[arg(long)]
        force: bool,
    },
    /// Discover and validate installed user and workspace `haltd-plugin.yaml` manifests.
    List {
        /// Extra plugin root directory to include.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Workspace root containing `.haltd/plugins` (defaults to current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Run zero-hardware self-tests on a plugin directory (manifest, permissions, chunk invariance, live parity).
    Test {
        /// Plugin directory containing `haltd-plugin.yaml` (or direct path to manifest).
        path: PathBuf,
        /// Optional sealed `HLREC v3` Run directory to replay (uses built-in offline fixture when omitted).
        #[arg(long)]
        run: Option<PathBuf>,
        /// Optional JSON configuration passed to operator plugins.
        #[arg(long, default_value = "{}")]
        config: String,
        /// Per-batch timeout in milliseconds.
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
}

pub(crate) fn run_plugin(action: &PluginCommand, json_out: bool) -> Result<(), CliError> {
    match action {
        PluginCommand::Init {
            dir,
            role,
            lang,
            id,
            name,
            force,
        } => cmd_init(
            dir,
            role,
            lang,
            id.as_deref(),
            name.as_deref(),
            *force,
            json_out,
        ),
        PluginCommand::List { dir, workspace } => {
            cmd_list(dir.as_deref(), workspace.as_deref(), json_out)
        }
        PluginCommand::Test {
            path,
            run,
            config,
            timeout_ms,
        } => cmd_test(path, run.as_deref(), config, *timeout_ms, json_out),
    }
}

fn cmd_init(
    dir: &Path,
    role: &str,
    lang: &str,
    id_opt: Option<&str>,
    name_opt: Option<&str>,
    force: bool,
    json_out: bool,
) -> Result<(), CliError> {
    let slug = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("my-plugin")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let plugin_id = id_opt
        .map(str::to_owned)
        .unwrap_or_else(|| format!("com.local.{slug}"));
    let display_name = name_opt
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Haltd {role} plugin ({slug})"));
    let manifest_path = dir.join(PLUGIN_MANIFEST_FILE);
    if manifest_path.exists() && !force {
        return Err(CliError::usage(format!(
            "{} already exists (pass --force to overwrite)",
            manifest_path.display()
        )));
    }
    fs::create_dir_all(dir)
        .map_err(|e| CliError::usage(format!("cannot create {}: {e}", dir.display())))?;

    let (manifest_yaml, entry_file, entry_content) =
        render_template(&plugin_id, &display_name, role, lang);
    let rust = lang == "rust" && role != "pack";
    if !force
        && (entry_file.is_some_and(|file| dir.join(file).exists())
            || (rust && dir.join("Cargo.toml").exists()))
    {
        return Err(CliError::usage(
            "starter files already exist (pass --force to overwrite)",
        ));
    }
    fs::write(&manifest_path, manifest_yaml)
        .map_err(|e| CliError::usage(format!("cannot write manifest: {e}")))?;

    let mut created_files = vec![manifest_path.to_string_lossy().into_owned()];
    if let (Some(fname), Some(body)) = (entry_file, entry_content) {
        let entry_path = dir.join(fname);
        fs::write(&entry_path, body)
            .map_err(|e| CliError::usage(format!("cannot write {}: {e}", entry_path.display())))?;
        created_files.push(entry_path.to_string_lossy().into_owned());
    }

    if rust {
        let cargo = dir.join("Cargo.toml");
        fs::write(
            &cargo,
            r#"[workspace]

[package]
name = "haltd-plugin-bin"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "haltd-plugin-bin"
path = "main.rs"

[dependencies]
serde_json = "1"
"#,
        )
        .map_err(|e| CliError::usage(format!("cannot write {}: {e}", cargo.display())))?;
        created_files.push(cargo.to_string_lossy().into_owned());
    }

    // Validate immediately so generated scaffolds are guaranteed schema-clean.
    PluginManifest::load(&manifest_path)
        .map_err(|e| CliError::usage(format!("generated manifest failed validation: {e}")))?;

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "id": plugin_id,
                "role": role,
                "lang": lang,
                "dir": dir.to_string_lossy(),
                "files": created_files,
            })
        );
    } else {
        println!("Initialized {role} plugin {plugin_id} in {}", dir.display());
        if rust {
            println!(
                "Build with cargo build --manifest-path {:?}",
                dir.join("Cargo.toml")
            );
        }
        println!("Next: haltd plugin test {}", dir.display());
    }
    Ok(())
}

fn cmd_list(
    extra_dir: Option<&Path>,
    workspace: Option<&Path>,
    json_out: bool,
) -> Result<(), CliError> {
    let mut roots: Vec<(PathBuf, PluginOrigin)> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        roots.push((
            PathBuf::from(home)
                .join(".config")
                .join("haltd")
                .join("plugins"),
            PluginOrigin::User,
        ));
    }
    let ws = workspace
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    if let Some(ws) = ws {
        roots.push((ws.join(".haltd").join("plugins"), PluginOrigin::Workspace));
    }
    if let Some(dir) = extra_dir {
        roots.push((dir.to_path_buf(), PluginOrigin::Explicit));
    }
    let found = discover_plugins(&roots);
    if json_out {
        let items: Vec<Value> = found
            .iter()
            .map(|p| {
                json!({
                    "id": p.manifest.id,
                    "name": p.manifest.name,
                    "version": p.manifest.version,
                    "role": p.manifest.role,
                    "archs": p.manifest.archs,
                    "origin": p.origin,
                    "dir": p.dir.to_string_lossy(),
                    "trustDigest": p.trust_digest,
                    "permissions": p.manifest.permissions,
                })
            })
            .collect();
        println!("{}", json!({ "plugins": items }));
    } else if found.is_empty() {
        println!("No haltd-plugin.yaml plugins found.");
    } else {
        for p in &found {
            println!(
                "{:<28} role={:<8} v{:<8} arch={:?} origin={:?} ({})",
                p.manifest.id,
                p.manifest.role.as_str(),
                p.manifest.version,
                p.manifest.archs,
                p.origin,
                p.dir.display()
            );
        }
    }
    Ok(())
}

fn cmd_test(
    path: &Path,
    run_dir: Option<&Path>,
    config_raw: &str,
    timeout_ms: u64,
    json_out: bool,
) -> Result<(), CliError> {
    let manifest_path = if path.is_dir() {
        path.join(PLUGIN_MANIFEST_FILE)
    } else {
        path.to_path_buf()
    };
    let manifest = PluginManifest::load(&manifest_path)
        .map_err(|e| CliError::usage(format!("manifest validation failed: {e}")))?;
    let digest = manifest
        .trust_digest(&manifest_path)
        .map_err(|e| CliError::usage(format!("trust digest failed: {e}")))?;
    let plugin_dir = manifest_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let config: Value = serde_json::from_str(config_raw)
        .map_err(|e| CliError::usage(format!("invalid --config JSON: {e}")))?;

    let mut checks: Vec<Value> = vec![json!({
        "name": "manifest_schema_and_role_permissions",
        "ok": true,
        "detail": format!("role={} archs={:?} digest={}", manifest.role.as_str(), manifest.archs, &digest[..12]),
    })];

    match manifest.role {
        PluginRole::Operator => {
            let op_manifest = manifest
                .to_operator_manifest()
                .map_err(|e| CliError::usage(e.to_string()))?;
            let tmp_fixture = if run_dir.is_none() {
                let dir = std::env::temp_dir()
                    .join(format!("haltd-plugin-test-fixture-{}", std::process::id()));
                let _ = fs::remove_dir_all(&dir);
                let fx = generate_offline_fixtures(&dir)
                    .map_err(|e| CliError::target(format!("fixture generation failed: {e}")))?;
                Some((dir, fx.run_a_dir))
            } else {
                None
            };
            let target_run = run_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| tmp_fixture.as_ref().expect("fixture").1.clone());
            let opened = OpenedRun::open(&target_run)
                .map_err(|e| CliError::target(format!("cannot open run: {e}")))?;
            let limits = ExecutionLimits {
                timeout: Duration::from_millis(timeout_ms),
                ..ExecutionLimits::default()
            };

            let mut req = RunOperatorRequest::new(&op_manifest);
            req.manifest_dir = Some(&plugin_dir);
            req.config = config.clone();
            req.limits = limits.clone();
            req.extract = ExtractOptions {
                batch_size: 4096,
                time_range_ns: None,
            };
            let offline = run_operator(&opened, &req)
                .map_err(|e| CliError::target(format!("batchSize=4096 failed: {e}")))?
                .output;
            let digest = offline
                .canonical_digest()
                .map_err(|e| CliError::target(e.to_string()))?;
            for size in [1, 7] {
                req.extract.batch_size = size;
                let actual = run_operator(&opened, &req)
                    .and_then(|exec| exec.output.canonical_digest())
                    .map_err(|e| CliError::target(format!("batchSize={size} failed: {e}")))?;
                if digest != actual {
                    return Err(CliError::target(format!(
                        "chunk invariance failed at batchSize={size}: {actual} != {digest}"
                    )));
                }
            }
            checks.push(json!({
                "name": "offline_chunk_invariance_1_7_4096",
                "ok": true,
                "digest": digest,
                "waveforms": offline.waveforms.len(),
                "tables": offline.tables.len(),
                "spans": offline.spans.len(),
                "diagnostics": offline.diagnostics.len(),
            }));

            let events = extract_run_events(&opened, &op_manifest.inputs, &req.extract);
            let batches = chunk_events(&events, req.extract.batch_size);
            let stream = StreamingOperatorSession::spawn(
                op_manifest.clone(),
                Some(&plugin_dir),
                &config,
                &offline.run_id,
                limits,
            )
            .map_err(|e| CliError::target(format!("streaming spawn failed: {e}")))?;
            let mut live = stream
                .collect_batches(&batches)
                .map_err(|e| CliError::target(format!("streaming fixture failed: {e}")))?;
            // Execution provenance differs by design. Compare all data, evidence,
            // warnings and diagnostics, ignoring only the live tentative marker.
            live.input_digest = offline.input_digest.clone();
            live.cache_key = offline.cache_key.clone();
            for wf in &mut live.waveforms {
                for p in &mut wf.points {
                    p.tentative = false;
                }
            }
            let mut expected = offline;
            for wf in &mut expected.waveforms {
                for p in &mut wf.points {
                    p.tentative = false;
                }
            }
            if live != expected {
                return Err(CliError::target(
                    "streaming output differs from offline recompute",
                ));
            }
            checks.push(json!({
                "name": "live_streaming_fixture_parity",
                "events": events.len(),
                "batches": batches.len(),
                "ok": true,
            }));

            if let Some((tmp_dir, _)) = tmp_fixture {
                let _ = fs::remove_dir_all(tmp_dir);
            }
        }
        PluginRole::Source | PluginRole::Tool => {
            if let Some(entry) = &manifest.entry {
                let entry_path = plugin_dir.join(entry);
                if !entry_path.is_file() {
                    return Err(CliError::usage(format!(
                        "plugin entry not found: {}",
                        entry_path.display()
                    )));
                }
            }
            checks.push(json!({
                "name": "entry_and_declared_permissions",
                "ok": true,
                "runtimeTested": false,
            }));
        }
        PluginRole::Pack => {
            checks.push(json!({
                "name": "pack_passive_data_zero_code",
                "ok": true,
            }));
        }
    }

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "id": manifest.id,
                "role": manifest.role,
                "trustDigest": digest,
                "checks": checks,
            })
        );
    } else {
        println!("PASS plugin {} ({})", manifest.id, manifest.role.as_str());
        for c in &checks {
            println!("  [ok] {}", c["name"].as_str().unwrap_or("check"));
        }
    }
    Ok(())
}

fn render_template(
    id: &str,
    name: &str,
    role: &str,
    lang: &str,
) -> (String, Option<&'static str>, Option<&'static str>) {
    match (role, lang) {
        ("operator", "python") => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: operator
archs: [any]
description: Read-only streaming & offline operator
entry: main.py
permissions: [read, subscribe, pushDerived]
inputs:
  - kind: scalarTrack
    name: iq
outputs:
  - id: derived.abs_iq
    kind: waveform
    unit: A
"#
            ),
            Some("main.py"),
            Some(
                r#"#!/usr/bin/env python3
"""Starter Haltd read-only operator (runs identically on live streams and HLREC v3 Runs)."""

from __future__ import annotations

import json
import sys


def main() -> None:
    streaming = False
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        kind = msg.get("type")
        if kind == "init":
            if not msg.get("readOnly", False):
                raise RuntimeError("operator requires readOnly=true")
            streaming = bool(msg.get("streaming", False))
        elif kind == "batch":
            for ev in msg.get("events", []):
                if ev.get("kind") == "sample" and ev.get("value") is not None:
                    out = {
                        "type": "waveformPoint",
                        "trackId": "derived.abs_iq",
                        "trackName": "|iq|",
                        "unit": ev.get("unit"),
                        "point": {
                            "tNs": int(ev["hostCaptureNs"]),
                            "value": abs(float(ev["value"])),
                            "invalid": False,
                            "tentative": streaming,
                            "clockEpoch": int(ev.get("clockEpoch", 0)),
                            "timeQuality": ev.get("timeQuality", {"kind": "hostCaptureOnly"}),
                            "evidence": {
                                "sourceId": ev.get("sourceId"),
                                "sourceSeq": ev.get("sourceSeq"),
                                "hostCaptureNs": int(ev["hostCaptureNs"]),
                                "timeQuality": ev.get("timeQuality", {"kind": "hostCaptureOnly"}),
                            },
                        },
                    }
                    sys.stdout.write(json.dumps(out, separators=(",", ":")) + "\n")
            if streaming:
                sys.stdout.write('{"type":"batchDone"}\n')
            sys.stdout.flush()
        elif kind == "finish":
            sys.stdout.write('{"type":"done"}\n')
            sys.stdout.flush()
            return


if __name__ == "__main__":
    main()
"#,
            ),
        ),
        ("source", "python") => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: source
archs: [any]
description: Probe-free external live data source (simulator / CAN / UART)
entry: source.py
permissions: [read, push]
"#
            ),
            Some("source.py"),
            Some(
                r#"#!/usr/bin/env python3
"""Starter Haltd probe-free live data source using stdlib HTTP JSON-RPC."""

from __future__ import annotations

import json
import math
import os
import time
import urllib.request


def rpc(url: str, token: str, method: str, params: dict) -> dict:
    payload = dict(params)
    if token:
        payload["_pluginToken"] = token
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": payload}).encode()
    req = urllib.request.Request(
        f"{url}/api/rpc", data=body, headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        return json.loads(resp.read().decode())


def main() -> None:
    url = os.environ.get("HALTD_DAEMON_URL", "http://127.0.0.1:47210")
    token = os.environ.get("HALTD_PLUGIN_TOKEN", "")
    owner = os.environ.get("HALTD_PLUGIN_ID", "com.local.source")
    reg = rpc(
        url,
        token,
        "source.register",
        {"name": "signal", "role": "source", "sourceGroup": "sim", "unit": "V", "ownerId": owner},
    )
    sid = reg["result"]["seriesId"]
    t0 = time.monotonic_ns()
    while True:
        dt_ns = time.monotonic_ns() - t0
        val = math.sin(2.0 * math.pi * 1.0 * (dt_ns / 1e9))
        rpc(
            url,
            token,
            "timeline.push",
            {"seriesId": sid, "timeMode": "serverNow", "samples": [[0, val]]},
        )
        time.sleep(0.02)


if __name__ == "__main__":
    main()
"#,
            ),
        ),
        ("tool", "python") => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: tool
archs: [any]
description: Controlled hardware tool gated by ControlBroker
entry: tool.py
permissions: [read, lease]
haltsTarget: false
"#
            ),
            Some("tool.py"),
            Some(
                "#!/usr/bin/env python3\n\"\"\"Starter controlled tool (runs via ControlBroker tool.* RPCs).\"\"\"\nprint('ready')\n",
            ),
        ),
        ("pack", _) => (
            format!(
                r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: pack
archs: [arm-cortex-m]
description: Passive declarative chip pack / overlay / SVD data bundle
permissions: []
"#
            ),
            None,
            None,
        ),
        (_, "rust") => {
            let (permissions, extra, source) = match role {
                "operator" => ("read, subscribe, pushDerived", "inputs: [{kind: scalarTrack, name: iq}]\noutputs: [{id: derived.abs_iq, kind: waveform, unit: A}]", include_str!("templates/operator.rs")),
                "source" => ("read, push", "", include_str!("templates/source.rs")),
                "tool" => ("read, lease", "haltsTarget: false", include_str!("templates/tool.rs")),
                _ => unreachable!("validated role"),
            };
            let suffix = std::env::consts::EXE_SUFFIX;
            (format!(r#"schemaVersion: 1
id: {id}
name: {name}
version: 0.1.0
role: {role}
archs: [any]
entry: ./target/debug/haltd-plugin-bin{suffix}
permissions: [{permissions}]
{extra}
"#), Some("main.rs"), Some(source))
        }
        _ => unreachable!("validated role and language"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_roles_have_buildable_entries_and_valid_role_permissions() {
        let root = std::env::temp_dir().join(format!("haltd-rust-roles-{}", std::process::id()));
        for role in ["source", "operator", "tool"] {
            let dir = root.join(role);
            cmd_init(&dir, role, "rust", None, None, false, true).unwrap();
            assert!(dir.join("main.rs").is_file());
            assert!(dir.join("Cargo.toml").is_file());
            let manifest = PluginManifest::load(&dir.join(PLUGIN_MANIFEST_FILE)).unwrap();
            assert_eq!(manifest.role.as_str(), role);
            assert!(manifest
                .entry
                .unwrap()
                .starts_with("./target/debug/haltd-plugin-bin"));
        }
        fs::remove_dir_all(root).unwrap();
    }
}
