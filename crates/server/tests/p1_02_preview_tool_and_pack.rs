//! M4 / P1-02 preview HTTP JSON-RPC integration tests for official controlled Tool
//! transactions (`preview.tool.*`) and Pack support matrix (`preview.pack.matrix`).

mod p0_05_common;

use std::sync::Arc;

use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
use probe_api::actor::{Priority, ProbeActor};
use probe_api::AccessWidth;
use probe_mock::MockProbe;
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::{Channel, LaunchProfile};
use server::preview::{PreviewRuntime, ProbeHandleExecutor};

use p0_05_common::{http_rpc, Scratch};

#[test]
fn p1_02_preview_tool_transaction_lifecycle_and_pack_matrix_over_http_rpc() {
    let tmp = Scratch::new("p1-02-rpc");
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, vec![0u8; 0x1000]);
    let actor = ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    handle
        .call_blocking(Priority::P0, |p| {
            p.connect(&probe_api::ConnectCfg::default())
        })
        .unwrap()
        .unwrap();

    let profile = LaunchProfile::for_channel(Channel::Preview, &tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-f103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = PreviewRuntime::with_hardware(
        profile,
        broker,
        Arc::new(ProbeHandleExecutor::new(handle.clone(), None)),
    );
    let _ = runtime.on_dap_connected("dap-owner");
    let daemon = start_embedded_daemon(0, 0, Some(Arc::clone(&runtime))).unwrap();

    // 1. Offline-consistent manifest & Pack support matrix via RPC.
    let manifest_resp = http_rpc(
        daemon.http_port(),
        "preview.tool.manifest",
        json!({"toolId": "official.safe_param_sweep"}),
    )["result"]
        .clone();
    assert_eq!(manifest_resp["helpVerified"], json!(true));
    assert_eq!(
        manifest_resp["manifest"]["rawMemoryWriteDisabled"],
        json!(true)
    );

    let matrix_resp =
        http_rpc(daemon.http_port(), "preview.pack.matrix", json!({}))["result"].clone();
    assert_eq!(matrix_resp["rows"].as_array().unwrap().len(), 6);

    // 2. Reject raw hex address write attempt with zero hardware calls.
    let raw_rej = http_rpc(
        daemon.http_port(),
        "preview.tool.request",
        json!({
            "_clientId": "cli-tool",
            "_clientRole": "cli",
            "toolId": "official.safe_param_sweep",
            "symbol": "raw",
            "placeKind": "raw_hex",
            "addr": "0x20000010",
            "sizeBytes": 4,
            "minValue": 0.0,
            "maxValue": 10.0,
        }),
    )["result"]
        .clone();
    assert_eq!(raw_rej["outcome"]["kind"], json!("denied"));

    // 3. Approve valid fixed plain-RAM tool transaction, step, verify target RAM, then simulate process crash -> RecoveryRequired!
    let req = http_rpc(
        daemon.http_port(),
        "preview.tool.request",
        json!({
            "_clientId": "cli-tool",
            "_clientRole": "cli",
            "toolId": "official.safe_param_sweep",
            "symbol": "g_pid.kp",
            "typeName": "f32",
            "placeKind": "fixed_plain_ram",
            "addr": "0x20000010",
            "sizeBytes": 4,
            "minValue": 0.0,
            "maxValue": 10.0,
            "maxSteps": 4,
            "safeRestoreValue": 1.0,
        }),
    )["result"]
        .clone();
    assert_eq!(req["outcome"]["kind"], json!("pending_approval"), "{req}");
    let approval_id = req["outcome"]["approvalId"].as_u64().unwrap();

    let started = http_rpc(
        daemon.http_port(),
        "preview.tool.decide",
        json!({"approvalId": approval_id, "approve": true}),
    )["result"]
        .clone();
    assert_eq!(started["outcome"]["kind"], json!("transaction_started"));
    let op_seq = started["outcome"]["opSequence"].as_u64().unwrap();

    let step = http_rpc(
        daemon.http_port(),
        "preview.tool.step",
        json!({
            "_clientId": "cli-tool",
            "_clientRole": "cli",
            "opSequence": op_seq,
            "value": 2.75,
        }),
    )["result"]
        .clone();
    assert_eq!(step["outcome"]["kind"], json!("step_committed"));

    // Confirm mock target RAM holds exact little-endian f32(2.75).
    let written = handle
        .call_blocking(Priority::P0, |p| {
            let mut buf = [0u8; 4];
            p.read_mem(0x2000_0010, &mut buf, AccessWidth::U32)?;
            Ok::<_, probe_api::ProbeError>(f32::from_le_bytes(buf))
        })
        .unwrap()
        .unwrap();
    assert!((written - 2.75).abs() < 1e-6, "got {written}");

    // Tool client crashes mid-transaction -> MUST enter recovery_required!
    let crash = http_rpc(
        daemon.http_port(),
        "preview.tool.processExit",
        json!({"opSequence": op_seq, "detail": "unexpected SIGKILL"}),
    )["result"]
        .clone();
    assert_eq!(crash["outcome"]["kind"], json!("recovery_required"));

    let status = http_rpc(daemon.http_port(), "preview.status", json!({}))["result"].clone();
    assert_eq!(status["phase"], json!("recovery_required"));

    daemon.shutdown();
    actor.shutdown().unwrap();
}
