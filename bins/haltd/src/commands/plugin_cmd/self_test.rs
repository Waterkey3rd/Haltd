//! Zero-hardware plugin self-test harness (`haltd plugin test`).
//!
//! Verifies manifest permissions, active hardware-write rejection, offline chunk
//! invariance (`1 / 7 / 4096`), streaming-vs-offline digest parity, late/gap
//! resilience, forced termination (`kill -9`) isolation, and boardless runtime
//! lifecycle for `source`, `tool`, and `pack` plugins.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use haltd_catalog::{validate_pack, ChipPackManifest};
use haltd_operator::{
    chunk_events, extract_run_events, generate_offline_fixtures, run_operator, DiscoveredPlugin,
    ExecutionLimits, ExtractOptions, OperatorInputEvent, PluginManifest, PluginOrigin, PluginRole,
    RunOperatorRequest, StreamingOperatorSession, PLUGIN_MANIFEST_FILE,
};
use haltd_run::{OpenedRun, TimeQuality};
use serde_json::{json, Value};
use server::daemon::start_embedded_daemon;
use server::launch::LaunchProfile;
use server::plugins::{PluginRunState, PluginSupervisor};
use server::runtime::V2Runtime;
use tsdb::Tsdb;

use crate::cli_error::CliError;

static SELF_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn scratch_dir(label: &str) -> PathBuf {
    let seq = SELF_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "haltd-plugin-test-{label}-{}-{seq}",
        std::process::id()
    ))
}

pub(super) fn cmd_test(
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

    checks.push(verify_token_permission_boundaries(&manifest)?);

    match manifest.role {
        PluginRole::Operator => {
            test_operator(
                &manifest,
                &plugin_dir,
                run_dir,
                &config,
                timeout_ms,
                &mut checks,
            )?;
        }
        PluginRole::Source => {
            test_source(
                &manifest,
                &manifest_path,
                &plugin_dir,
                &digest,
                timeout_ms,
                &mut checks,
            )?;
        }
        PluginRole::Tool => {
            test_tool(
                &manifest,
                &manifest_path,
                &plugin_dir,
                &digest,
                timeout_ms,
                &mut checks,
            )?;
        }
        PluginRole::Decoder => {
            let rows = manifest
                .decode(
                    &manifest_path,
                    &digest,
                    0x08000100,
                    &[0x80, 0xb5, 0xf8, 0xf7, 0x42, 0xfa],
                )
                .map_err(CliError::target)?;
            if rows.len() != 2 || rows[0].size != 2 || rows[1].size != 4 || rows[1].mnemonic != "bl"
            {
                return Err(CliError::target("invalid Thumb decode"));
            }
            checks.push(json!({"name":"thumb_mixed_width","ok":true}));
        }
        PluginRole::Pack => {
            test_pack(&plugin_dir, &mut checks)?;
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

/// Actively verify token enforcement rejects privilege escalation (e.g. hardware writes).
fn verify_token_permission_boundaries(manifest: &PluginManifest) -> Result<Value, CliError> {
    let supervisor = PluginSupervisor::new();
    let token = supervisor.issue_token(manifest);
    let forbidden_rpcs: &[&str] = match manifest.role {
        PluginRole::Operator | PluginRole::Source | PluginRole::Pack | PluginRole::Decoder => &[
            "control.request",
            "tool.request",
            "tool.step",
            "eval.write",
            "target.halt",
        ],
        PluginRole::Tool => &["eval.write", "target.halt", "flash.reload", "timeline.push"],
    };
    for &method in forbidden_rpcs {
        if supervisor.authorize_rpc(&token, method).is_ok() {
            return Err(CliError::target(format!(
                "permission boundary violation: role {} unexpectedly authorized {method:?}",
                manifest.role.as_str()
            )));
        }
    }
    supervisor.revoke_token(&token);
    if supervisor.authorize_rpc(&token, "session.status").is_ok() {
        return Err(CliError::target("revoked token remained valid".to_owned()));
    }
    Ok(json!({
        "name": "active_hardware_write_and_permission_denial",
        "ok": true,
        "deniedRpcs": forbidden_rpcs,
    }))
}

fn test_operator(
    manifest: &PluginManifest,
    plugin_dir: &Path,
    run_dir: Option<&Path>,
    config: &Value,
    timeout_ms: u64,
    checks: &mut Vec<Value>,
) -> Result<(), CliError> {
    let op_manifest = manifest
        .to_operator_manifest()
        .map_err(|e| CliError::usage(e.to_string()))?;
    let tmp_fixture = if run_dir.is_none() {
        let dir = scratch_dir("fixture");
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

    // 1. Offline chunk invariance across batch sizes 4096, 1, and 7.
    let mut req = RunOperatorRequest::new(&op_manifest);
    req.manifest_dir = Some(plugin_dir);
    req.config = config.clone();
    req.limits = limits.clone();
    req.extract = ExtractOptions {
        batch_size: 4096,
        time_range_ns: None,
    };
    let offline = run_operator(&opened, &req)
        .map_err(|e| CliError::target(format!("batchSize=4096 failed: {e}")))?
        .output;
    let offline_digest = offline
        .canonical_digest()
        .map_err(|e| CliError::target(e.to_string()))?;
    for size in [1, 7] {
        req.extract.batch_size = size;
        let actual = run_operator(&opened, &req)
            .and_then(|exec| exec.output.canonical_digest())
            .map_err(|e| CliError::target(format!("batchSize={size} failed: {e}")))?;
        if offline_digest != actual {
            return Err(CliError::target(format!(
                "chunk invariance failed at batchSize={size}: {actual} != {offline_digest}"
            )));
        }
    }
    checks.push(json!({
        "name": "offline_chunk_invariance_1_7_4096",
        "ok": true,
        "digest": offline_digest,
        "waveforms": offline.waveforms.len(),
        "tables": offline.tables.len(),
        "spans": offline.spans.len(),
        "diagnostics": offline.diagnostics.len(),
    }));

    // 2. Streaming fixture parity (using multi-batch streaming size=7) comparing both
    //    canonical digest and full output equality against offline recompute.
    req.extract.batch_size = 7;
    let events = extract_run_events(&opened, &op_manifest.inputs, &req.extract);
    let batches = chunk_events(&events, req.extract.batch_size);
    let stream = StreamingOperatorSession::spawn(
        op_manifest.clone(),
        Some(plugin_dir),
        config,
        &offline.run_id,
        limits.clone(),
    )
    .map_err(|e| CliError::target(format!("streaming spawn failed: {e}")))?;
    let mut live = stream
        .collect_batches(&batches)
        .map_err(|e| CliError::target(format!("streaming fixture failed: {e}")))?;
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
    let live_digest = live
        .canonical_digest()
        .map_err(|e| CliError::target(e.to_string()))?;
    let expected_digest = expected
        .canonical_digest()
        .map_err(|e| CliError::target(e.to_string()))?;
    if live != expected || live_digest != expected_digest {
        return Err(CliError::target(format!(
            "streaming output differs from offline recompute ({live_digest} != {expected_digest})"
        )));
    }
    checks.push(json!({
        "name": "live_streaming_fixture_parity",
        "events": events.len(),
        "batches": batches.len(),
        "digest": live_digest,
        "ok": true,
    }));

    // 3. Late-arrival & Gap fault injection resilience.
    let mut fault_session = StreamingOperatorSession::spawn(
        op_manifest.clone(),
        Some(plugin_dir),
        config,
        "fault-injection",
        limits.clone(),
    )
    .map_err(|e| CliError::target(format!("fault-injection spawn failed: {e}")))?;
    let fault_events = vec![
        OperatorInputEvent::Sample {
            source_id: 1,
            source_name: "iq".into(),
            unit: Some("A".into()),
            source_seq: 1,
            host_capture_ns: 10_000,
            raw_tick: None,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
            value: Some(1.5),
            invalid: false,
        },
        OperatorInputEvent::Gap {
            channel: None,
            source_id: Some(1),
            host_time_ns: 15_000,
            missed: Some(4),
            reason: "injected gap".into(),
        },
        OperatorInputEvent::Sample {
            source_id: 1,
            source_name: "iq".into(),
            unit: Some("A".into()),
            source_seq: 6,
            host_capture_ns: 5_000,
            raw_tick: None,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
            value: None,
            invalid: false,
        },
        OperatorInputEvent::Sample {
            source_id: 1,
            source_name: "iq".into(),
            unit: Some("A".into()),
            source_seq: 7,
            host_capture_ns: 20_000,
            raw_tick: None,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
            value: Some(-2.5),
            invalid: false,
        },
    ];
    let _ = fault_session
        .process_batch(&fault_events)
        .map_err(|e| CliError::target(format!("late/gap injection failed: {e}")))?;
    let _ = fault_session
        .finish()
        .map_err(|e| CliError::target(format!("fault-injection finish failed: {e}")))?;
    checks.push(json!({
        "name": "late_and_gap_injection",
        "ok": true,
    }));

    // 4. Abrupt termination (SIGKILL on drop) isolation & clean restart recovery.
    let mut kill_session = StreamingOperatorSession::spawn(
        op_manifest.clone(),
        Some(plugin_dir),
        config,
        "kill-isolation",
        limits.clone(),
    )
    .map_err(|e| CliError::target(format!("kill-isolation spawn failed: {e}")))?;
    let _ = kill_session
        .process_batch(&fault_events[..1])
        .map_err(|e| CliError::target(format!("kill-isolation batch failed: {e}")))?;
    let killed_at = Instant::now();
    drop(kill_session);
    if killed_at.elapsed() > Duration::from_secs(2) {
        return Err(CliError::target(
            "abrupt operator termination took longer than 2s",
        ));
    }
    let recovery = StreamingOperatorSession::spawn(
        op_manifest,
        Some(plugin_dir),
        config,
        "kill-recovery",
        limits,
    )
    .map_err(|e| CliError::target(format!("post-kill recovery spawn failed: {e}")))?;
    let _ = recovery
        .finish()
        .map_err(|e| CliError::target(format!("post-kill recovery finish failed: {e}")))?;
    checks.push(json!({
        "name": "crash_kill_isolation_and_recovery",
        "ok": true,
    }));

    if let Some((tmp_dir, _)) = tmp_fixture {
        let _ = fs::remove_dir_all(tmp_dir);
    }
    Ok(())
}

fn ensure_entry_exists(manifest: &PluginManifest, plugin_dir: &Path) -> Result<(), CliError> {
    if let Some(entry) = &manifest.entry {
        let entry_path = plugin_dir.join(entry);
        if !entry_path.is_file() {
            return Err(CliError::usage(format!(
                "plugin entry not found: {} (for Rust plugins, build with cargo build first)",
                entry_path.display()
            )));
        }
    }
    Ok(())
}

fn test_source(
    manifest: &PluginManifest,
    manifest_path: &Path,
    plugin_dir: &Path,
    digest: &str,
    timeout_ms: u64,
    checks: &mut Vec<Value>,
) -> Result<(), CliError> {
    ensure_entry_exists(manifest, plugin_dir)?;
    let tmp = scratch_dir("source");
    let _ = fs::remove_dir_all(&tmp);
    let profile = LaunchProfile::for_cache_root(&tmp.join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None)
        .map_err(|e| CliError::target(format!("cannot init runtime: {e}")))?;
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime))
        .map_err(|e| CliError::target(format!("cannot start boardless daemon: {e}")))?;
    let daemon_url = format!("http://127.0.0.1:{}", daemon.http_port());
    let tsdb = Arc::new(Tsdb::default());
    let discovered = DiscoveredPlugin {
        manifest: manifest.clone(),
        manifest_path: manifest_path.to_path_buf(),
        dir: plugin_dir.to_path_buf(),
        origin: PluginOrigin::Explicit,
        trust_digest: digest.to_owned(),
    };

    let plugins = runtime.plugins();
    plugins.add_search_dir(plugin_dir.to_path_buf());
    let external = runtime.external_sources();
    let broker = runtime.broker();
    plugins
        .start_process(
            &discovered,
            daemon_url,
            BTreeMap::new(),
            Arc::clone(&tsdb),
            Arc::clone(external),
            Arc::clone(broker),
        )
        .map_err(|e| CliError::target(format!("source start failed: {e}")))?;

    let wait_budget = Duration::from_millis(timeout_ms.clamp(200, 1500));
    let deadline = Instant::now() + wait_budget;
    let mut registered_data = false;
    while Instant::now() < deadline {
        if !external.list_series().is_empty() || !external.list_byte_channels().is_empty() {
            registered_data = true;
            break;
        }
        let crashed = plugins
            .list_summaries(None)
            .into_iter()
            .find(|s| s.id == manifest.id)
            .is_some_and(|s| matches!(s.run_state, PluginRunState::Crashed { .. }));
        if crashed {
            plugins.stop_process(&manifest.id, &tsdb, external);
            daemon.shutdown();
            let _ = fs::remove_dir_all(&tmp);
            return Err(CliError::target(
                "source plugin crashed during boardless runtime self-test",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }

    // Stop/kill source and confirm owned series & byte channels are cleaned up cleanly.
    plugins.stop_process(&manifest.id, &tsdb, external);
    let leaked_series = external.list_series().len();
    let leaked_bytes = external.list_byte_channels().len();
    daemon.shutdown();
    let _ = fs::remove_dir_all(&tmp);

    if leaked_series > 0 || leaked_bytes > 0 {
        return Err(CliError::target(format!(
            "source cleanup leaked {leaked_series} series / {leaked_bytes} byte channels"
        )));
    }
    checks.push(json!({
        "name": "boardless_source_runtime_and_cleanup",
        "ok": true,
        "runtimeTested": true,
        "registeredData": registered_data,
    }));
    Ok(())
}

fn test_tool(
    manifest: &PluginManifest,
    manifest_path: &Path,
    plugin_dir: &Path,
    digest: &str,
    timeout_ms: u64,
    checks: &mut Vec<Value>,
) -> Result<(), CliError> {
    ensure_entry_exists(manifest, plugin_dir)?;
    let tmp = scratch_dir("tool");
    let _ = fs::remove_dir_all(&tmp);
    let profile = LaunchProfile::for_cache_root(&tmp.join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None)
        .map_err(|e| CliError::target(format!("cannot init runtime: {e}")))?;
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime))
        .map_err(|e| CliError::target(format!("cannot start boardless daemon: {e}")))?;
    let daemon_url = format!("http://127.0.0.1:{}", daemon.http_port());
    let tsdb = Arc::new(Tsdb::default());
    let discovered = DiscoveredPlugin {
        manifest: manifest.clone(),
        manifest_path: manifest_path.to_path_buf(),
        dir: plugin_dir.to_path_buf(),
        origin: PluginOrigin::Explicit,
        trust_digest: digest.to_owned(),
    };
    let plugins = runtime.plugins();
    plugins.add_search_dir(plugin_dir.to_path_buf());
    let external = runtime.external_sources();
    let broker = runtime.broker();
    plugins
        .start_process(
            &discovered,
            daemon_url,
            BTreeMap::new(),
            Arc::clone(&tsdb),
            Arc::clone(external),
            Arc::clone(broker),
        )
        .map_err(|e| CliError::target(format!("tool start failed: {e}")))?;

    let settle = Duration::from_millis(timeout_ms.clamp(120, 400));
    thread::sleep(settle);
    let crashed = plugins
        .list_summaries(None)
        .into_iter()
        .find(|s| s.id == manifest.id)
        .and_then(|s| match s.run_state {
            PluginRunState::Crashed { last_error, .. } => Some(last_error),
            _ => None,
        });
    plugins.stop_process(&manifest.id, &tsdb, external);
    daemon.shutdown();
    let _ = fs::remove_dir_all(&tmp);

    if let Some(err) = crashed {
        return Err(CliError::target(format!(
            "tool plugin crashed during boardless self-test: {err}"
        )));
    }
    checks.push(json!({
        "name": "boardless_tool_runtime_and_cleanup",
        "ok": true,
        "runtimeTested": true,
    }));
    Ok(())
}

fn test_pack(plugin_dir: &Path, checks: &mut Vec<Value>) -> Result<(), CliError> {
    let pack_json = plugin_dir.join("pack.json");
    if pack_json.is_file() {
        let raw = fs::read_to_string(&pack_json)
            .map_err(|e| CliError::usage(format!("cannot read pack.json: {e}")))?;
        let pack: ChipPackManifest = serde_json::from_str(&raw)
            .map_err(|e| CliError::usage(format!("invalid pack.json: {e}")))?;
        validate_pack(&pack, Some(plugin_dir))
            .map_err(|e| CliError::usage(format!("pack validation failed: {e}")))?;
    }
    checks.push(json!({
        "name": "pack_passive_data_zero_code",
        "ok": true,
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::plugin_cmd::cmd_init;
    use std::process::Command;

    #[test]
    fn python_init_to_test_passes_for_all_four_roles() {
        let root = scratch_dir("py-init-test");
        let _ = fs::remove_dir_all(&root);
        for role in ["operator", "source", "tool", "pack"] {
            let dir = root.join(role);
            cmd_init(&dir, role, "python", None, None, false, true).unwrap();
            cmd_test(&dir, None, "{}", 5000, true).unwrap();
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rust_init_build_and_test_passes_for_all_three_roles() {
        let root = scratch_dir("rs-init-build-test");
        let _ = fs::remove_dir_all(&root);
        for role in ["operator", "source", "tool"] {
            let dir = root.join(role);
            cmd_init(&dir, role, "rust", None, None, false, true).unwrap();
            let status = Command::new("cargo")
                .args(["build", "--offline", "--manifest-path"])
                .arg(dir.join("Cargo.toml"))
                .status()
                .expect("run cargo build");
            assert!(status.success(), "cargo build failed for rust {role}");
            cmd_test(&dir, None, "{}", 5000, true).unwrap();
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hostile_operator_and_bad_pack_fail_self_test() {
        let root = scratch_dir("neg-test");
        let _ = fs::remove_dir_all(&root);

        let evil = root.join("evil-op");
        fs::create_dir_all(&evil).unwrap();
        fs::write(
            evil.join("evil.py"),
            r#"import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if m.get("type") == "batch":
        print(json.dumps({"type": "writeMem", "addr": 536870912, "val": 0}), flush=True)
"#,
        )
        .unwrap();
        fs::write(
            evil.join(PLUGIN_MANIFEST_FILE),
            r#"schemaVersion: 1
id: com.test.evil-cli
name: Evil
version: 0.1.0
role: operator
entry: evil.py
permissions: [read, subscribe, pushDerived]
inputs: [{kind: scalarTrack, name: iq}]
"#,
        )
        .unwrap();
        assert!(cmd_test(&evil, None, "{}", 3000, true).is_err());

        let flm_pack = root.join("flm-pack");
        cmd_init(&flm_pack, "pack", "python", None, None, false, true).unwrap();
        fs::write(
            flm_pack.join("pack.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "id": "pack.bad.flm",
                "version": "1.0.0",
                "sourceOrigin": "test",
                "family": "STM32F1",
                "chips": ["STM32F103C8"],
                "memoryMap": [
                    {"name": "FLASH", "start": 0x0800_0000u64, "size": 65536u64, "kind": "flash"}
                ],
                "artifacts": [
                    {"path": "algo/bad.FLM", "kind": "flmAlgorithm", "blake3Hex": "0000000000000000000000000000000000000000000000000000000000000000"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(cmd_test(&flm_pack, None, "{}", 3000, true).is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
