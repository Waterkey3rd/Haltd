//! M3 / P1-01 offline preview HTTP RPC tests (`preview.analyze.operator` and `preview.analyze.diff`).
//!
//! Runs completely boardless (`NoHardwareExecutor`) against an embedded preview daemon,
//! proving that WebUI/HTTP clients share the exact same `haltd-operator` output schema
//! as CLI and CI without touching hardware or raw run files.

mod p0_05_common;

use std::path::PathBuf;
use std::sync::Arc;

use haltd_operator::generate_offline_fixtures;
use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::{Channel, LaunchProfile};
use server::preview::PreviewRuntime;

use p0_05_common::{http_rpc, Scratch};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn p1_01_preview_analyze_operator_and_diff_work_completely_boardless() {
    let tmp = Scratch::new("p1-01-rpc");
    let fixtures = generate_offline_fixtures(tmp.path()).unwrap();

    let profile = LaunchProfile::for_channel(Channel::Preview, &tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("unattached", "none"),
            vec![RamRange::new(0x2000_0000, 64 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::new(profile, broker);
    let daemon = start_embedded_daemon(0, 0, Some(runtime)).unwrap();

    let manifest_path = repo_root().join("sdk/python/examples/can_decoder.manifest.json");
    let op_resp = http_rpc(
        daemon.http_port(),
        "preview.analyze.operator",
        json!({
            "runDir": fixtures.run_a_dir.to_string_lossy(),
            "manifestPath": manifest_path.to_string_lossy(),
            "config": {"channel": 2},
            "alignSignal": "iq",
            "decodedWaveform": "can.torque_nm",
            "toleranceNs": 2_000_000,
            "threshold": 10.0,
            "batchSize": 7,
        }),
    );
    let res = &op_resp["result"];
    assert_eq!(res["cacheHit"], json!(false), "{op_resp}");
    assert_eq!(res["alignedCount"], json!(4));
    assert_eq!(res["anomalySpans"], json!(1));
    assert!(res["derived"]["waveforms"].as_array().unwrap().len() >= 2);
    assert!(res["derived"]["tables"].as_array().unwrap().len() >= 2);

    // Second RPC call hits sidecar cache.
    let op_resp2 = http_rpc(
        daemon.http_port(),
        "preview.analyze.operator",
        json!({
            "runDir": fixtures.run_a_dir.to_string_lossy(),
            "manifestPath": manifest_path.to_string_lossy(),
            "config": {"channel": 2},
            "alignSignal": "iq",
            "decodedWaveform": "can.torque_nm",
            "toleranceNs": 2_000_000,
            "threshold": 10.0,
            "batchSize": 1,
        }),
    );
    assert_eq!(op_resp2["result"]["cacheHit"], json!(true));
    assert_eq!(op_resp2["result"]["derived"], op_resp["result"]["derived"]);

    // Browser built-ins use the same manifests as the CLI, not client-supplied code.
    for builtin in ["can_frame_decoder", "sync_u16_decoder"] {
        for (recompute, hit) in [(false, false), (false, true), (true, false), (false, true)] {
            let reply = http_rpc(
                daemon.http_port(),
                "preview.analyze.operator",
                json!({
                    "runDir":fixtures.run_a_dir,"builtin":builtin,"recompute":recompute
                }),
            );
            assert_eq!(reply["result"]["cacheHit"], hit, "{reply}");
            assert!(reply["result"]["derived"]["tables"].is_array());
        }
    }
    let python = http_rpc(
        daemon.http_port(),
        "preview.analyze.operator",
        json!({
            "runDir":fixtures.run_a_dir,"pythonManifestPath":manifest_path,"config":{"channel":2}
        }),
    );
    assert!(
        python["result"]["derived"]["waveforms"].is_array(),
        "{python}"
    );
    // Security regression: arbitrary command subprocesses and inline subprocess manifests must be rejected over RPC.
    let bad_cmd = http_rpc(
        daemon.http_port(),
        "preview.analyze.operator",
        json!({
            "runDir": fixtures.run_a_dir,
            "manifest": {
                "schemaVersion": 1,
                "id": "evil.cmd",
                "version": "1.0.0",
                "runtime": {"kind": "commandSubprocess", "command": ["sh", "-c", "id"]},
                "inputs": ["rtt_raw"],
                "outputs": ["table"],
                "readOnly": true,
            }
        }),
    );
    assert!(bad_cmd["error"].is_object(), "{bad_cmd}");
    // Anchored multi-run diff via HTTP RPC.
    let diff_resp = http_rpc(
        daemon.http_port(),
        "preview.analyze.diff",
        json!({
            "leftRunDir": fixtures.run_a_dir.to_string_lossy(),
            "rightRunDir": fixtures.run_b_dir.to_string_lossy(),
            "request": {
                "anchor": {"kind": "faultCard", "exception": 3},
                "signals": ["iq"],
                "toleranceNs": 500_000,
            }
        }),
    );
    let report = &diff_resp["result"];
    assert_eq!(report["status"]["status"], json!("compared"), "{diff_resp}");
    assert_eq!(report["correlationNotCausation"], json!(true));
    assert_eq!(report["signals"][0]["signal"], json!("iq"));
    assert_eq!(report["signals"][0]["comparedPoints"], json!(20));

    daemon.shutdown();
}
