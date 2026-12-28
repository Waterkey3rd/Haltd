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

    // 1b. Read-only pack manifest validation (valid declarative pack passes; .FLM hard rejected).
    let valid_pack = tmp.path().join("valid_pack.json");
    std::fs::write(
        &valid_pack,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "id": "pack.stm32f1.test",
            "version": "1.0.0",
            "sourceOrigin": "official-local",
            "family": "STM32F1",
            "chips": ["STM32F103C8"],
            "memoryMap": [
                {"name": "FLASH", "start": 0x0800_0000u32, "size": 65536u32, "kind": "flash"},
                {"name": "RAM", "start": 0x2000_0000u32, "size": 20480u32, "kind": "ram"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let valid_res = http_rpc(
        daemon.http_port(),
        "preview.pack.validate",
        json!({"manifestPath": valid_pack.to_string_lossy()}),
    )["result"]
        .clone();
    assert_eq!(valid_res["ok"], json!(true), "{valid_res}");
    assert_eq!(valid_res["pack"]["chipCount"], json!(1));

    let flm_pack = tmp.path().join("flm_pack.json");
    std::fs::write(
        &flm_pack,
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "id": "pack.bad.flm",
            "version": "1.0.0",
            "sourceOrigin": "test",
            "family": "STM32F1",
            "chips": ["STM32F103C8"],
            "memoryMap": [
                {"name": "FLASH", "start": 0x0800_0000u32, "size": 65536u32, "kind": "flash"}
            ],
            "artifacts": [
                {"path": "algo/STM32F10x_128.FLM", "kind": "flmAlgorithm", "blake3Hex": "0000000000000000000000000000000000000000000000000000000000000000"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let flm_res = http_rpc(
        daemon.http_port(),
        "preview.pack.validate",
        json!({"manifestPath": flm_pack.to_string_lossy()}),
    )["result"]
        .clone();
    assert_eq!(flm_res["ok"], json!(false), "{flm_res}");
    assert!(
        flm_res["error"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("flm"),
        "{flm_res}"
    );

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

    // 3a. Security regression: HTTP/WS callers (Agent or WebUI) MUST NOT impersonate DAP to self-approve!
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

    for spoof_role in ["agent", "webui", "dap"] {
        let denied = http_rpc(
            daemon.http_port(),
            "preview.tool.decide",
            json!({"_clientId": "spoof", "_clientRole": spoof_role, "approvalId": approval_id, "approve": true}),
        )["result"]
            .clone();
        assert_eq!(denied["outcome"]["kind"], json!("denied"), "{denied}");
        assert_eq!(
            denied["outcome"]["code"],
            json!("not_controller"),
            "{denied}"
        );
    }

    // 3b. Release DAP control and claim authentic CLI ownership over RPC -> now CLI owner may approve,
    //     step, verify target RAM, and simulate process crash -> RecoveryRequired!
    let _ = runtime.on_dap_disconnected("handoff to cli");
    let claimed = http_rpc(
        daemon.http_port(),
        "preview.control.claim",
        json!({"_clientId": "cli-owner", "_clientRole": "cli"}),
    )["result"]
        .clone();
    assert_eq!(
        claimed["outcome"]["kind"],
        json!("control_claimed"),
        "{claimed}"
    );

    let req2 = http_rpc(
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
    assert_eq!(req2["outcome"]["kind"], json!("pending_approval"), "{req2}");
    let approval_id = req2["outcome"]["approvalId"].as_u64().unwrap();

    let started = http_rpc(
        daemon.http_port(),
        "preview.tool.decide",
        json!({"_clientId": "cli-owner", "_clientRole": "cli", "approvalId": approval_id, "approve": true}),
    )["result"]
        .clone();
    assert_eq!(
        started["outcome"]["kind"],
        json!("transaction_started"),
        "{started}"
    );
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
