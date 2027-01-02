//! Gate D / Gate E V2Runtime transaction-guard integration tests:
//! - Stepping (`begin_stepping` / `end_stepping`): blocks writes, control requests,
//!   and RAM reads with `Busy(queued=false)` and 0 probe calls while keeping offline
//!   `preview.run.pin` responsive and ensuring zero delayed replay after stop.
//! - Reload (`begin_reload` / `complete_reload` / `fail_reload`): marks `/api/identity`
//!   `flashing=true`, revokes prior grants, blocks concurrent mutations/reads, advances
//!   `generation` + target identity/RAM bounds on success, and latches `recovery_required`
//!   on post-drain failure.

use crate::p0_05_common;

use std::sync::Arc;
use std::time::Duration;

use haltd_contracts::ManualClock;
use haltd_session::broker::{
    ClientRole, ControlBroker, FeedbackOutcome, ParamGrantSpec, ParamPlaceSpec, RamRange,
    ReadBudget, RequestId, Requester, TargetIdentity,
};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_mock::MockProbe;
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::{probe_http_identity, HandshakeProbe, LaunchProfile};
use server::runtime::{ProbeHandleExecutor, V2Runtime};

use p0_05_common::{http_rpc, DapTestClient, Scratch};

fn total_probe_calls(handle: &ProbeHandle) -> u64 {
    handle.stats().iter().map(|q| q.executed).sum()
}

fn spawn_connected_mock() -> (ProbeActor, ProbeHandle) {
    let mut mock = MockProbe::new();
    let mut ram = vec![0u8; 0x1000];
    ram[0x100..0x104].copy_from_slice(&1.5_f32.to_le_bytes());
    mock.add_region(0x2000_0000, ram);
    let actor = ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    handle
        .call_blocking(Priority::P0, |p| {
            p.connect(&probe_api::ConnectCfg::default())
        })
        .expect("actor connect")
        .expect("mock connect");
    (actor, handle)
}

#[test]
fn gate_d_e_stepping_and_reload_transaction_guards() {
    let tmp = Scratch::new("gate-de");
    let clock = Arc::new(ManualClock::new(2_000_000_000));
    let (actor, probe_handle) = spawn_connected_mock();

    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::with_clock(
            TargetIdentity::new("STM32F103C8", "fw-blake3-v1"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
            Arc::clone(&clock) as Arc<dyn haltd_contracts::Clock>,
        )
        .expect("create broker"),
    );
    let executor = Arc::new(ProbeHandleExecutor::new(probe_handle.clone(), None));
    let runtime = V2Runtime::with_hardware(profile, Arc::clone(&broker), executor);
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).unwrap();

    // 1. DAP connects, grants a WebUI parameter write, and opens an explicit Run.
    let mut dap = DapTestClient::connect(daemon.dap_port());
    assert_eq!(dap.request("initialize", json!({}))["success"], json!(true));
    let status = http_rpc(daemon.http_port(), "broker.status", json!({}));
    let session_id = status["result"]["sessionId"].as_str().unwrap().to_owned();
    let gen_v1 = status["result"]["generation"].as_u64().unwrap();

    let grant_fb = broker.grant_param(
        RequestId(10),
        runtime.dap_owner().expect("dap owner"),
        ParamGrantSpec {
            grantee: Requester::new("webui-pid", ClientRole::WebUi),
            symbol: "g_pid.kp".into(),
            type_name: "f32".into(),
            place: ParamPlaceSpec::FixedPlainRam {
                addr: 0x2000_0100,
                size_bytes: 4,
            },
            min_value: 0.0,
            max_value: 10.0,
            min_interval_ns: 0,
            ttl_ns: 60_000_000_000,
            initial_value: Some(1.5),
        },
        "test grant",
    );
    let FeedbackOutcome::ParamGranted { grant_id, .. } = grant_fb.outcome else {
        panic!("expected ParamGranted: {grant_fb:?}");
    };
    let grant_id = grant_id.0;

    let run_started = dap.request(
        "haltd/runStart",
        json!({
            "dir": tmp.path().join("runs").to_string_lossy(),
            "sources": [{"id": 1, "name": "g_counter"}],
        }),
    );
    assert_eq!(run_started["success"], json!(true));
    let run_id = run_started["body"]["runId"].as_str().unwrap().to_owned();

    // 2. Gate D: while Stepping is active, writes/control/reads reject Busy(queued=false)
    //    with 0 probe calls while offline Run pinning succeeds cleanly.
    let op_id = runtime.begin_stepping().expect("begin stepping");
    assert_eq!(
        http_rpc(daemon.http_port(), "broker.status", json!({}))["result"]["phase"],
        json!("stepping")
    );
    let calls_before_step = total_probe_calls(&probe_handle);

    let step_write = http_rpc(
        daemon.http_port(),
        "param.write",
        json!({
            "_clientId": "webui-pid",
            "_clientRole": "webui",
            "sessionId": session_id,
            "generation": gen_v1,
            "grantId": grant_id,
            "value": 4.25,
            "expectedVersion": 0,
        }),
    );
    assert_eq!(step_write["result"]["outcome"]["kind"], json!("busy"));
    assert_eq!(step_write["result"]["outcome"]["queued"], json!(false));

    let step_ctrl = http_rpc(
        daemon.http_port(),
        "control.request",
        json!({
            "_clientId": "agent-1",
            "_clientRole": "agent",
            "intent": "halt",
            "reason": "step busy check",
        }),
    );
    assert_eq!(step_ctrl["result"]["outcome"]["kind"], json!("busy"));
    assert_eq!(step_ctrl["result"]["outcome"]["queued"], json!(false));

    let step_read = http_rpc(
        daemon.http_port(),
        "read.ram",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "addr": "0x20000100", "len": 4}),
    );
    assert_eq!(step_read["result"]["outcome"]["kind"], json!("busy"));
    assert_eq!(step_read["result"]["outcome"]["queued"], json!(false));

    let pin_during_step = http_rpc(
        daemon.http_port(),
        "run.pin",
        json!({"runId": run_id, "plannedStartNs": 100_000_000, "plannedEndNs": 500_000_000}),
    );
    assert_eq!(
        pin_during_step["result"]["plannedStartNs"],
        json!(100_000_000)
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before_step);

    // Ending stepping restores idle with ZERO delayed replay; fresh write now executes once.
    runtime.end_stepping(op_id).expect("end stepping");
    assert_eq!(
        http_rpc(daemon.http_port(), "broker.status", json!({}))["result"]["phase"],
        json!("idle")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before_step);

    let after_step_write = http_rpc(
        daemon.http_port(),
        "param.write",
        json!({
            "_clientId": "webui-pid",
            "_clientRole": "webui",
            "sessionId": session_id,
            "generation": gen_v1,
            "grantId": grant_id,
            "value": 2.5,
            "expectedVersion": 0,
        }),
    );
    assert_eq!(
        after_step_write["result"]["outcome"]["kind"],
        json!("param_confirmed")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before_step + 1);

    // 3. Gate E: begin_reload marks flashing=true, revokes grants, and blocks writes/reads.
    let calls_before_reload = total_probe_calls(&probe_handle);
    let op = runtime.begin_reload().expect("begin reload");
    assert!(runtime.is_reloading());
    assert!(runtime.is_flashing());

    let id_reloading = probe_http_identity(daemon.http_port(), Duration::from_millis(500));
    assert!(matches!(
        id_reloading,
        HandshakeProbe::Identity(ref id) if id.activity.flashing
    ));
    assert_eq!(
        http_rpc(daemon.http_port(), "broker.status", json!({}))["result"]["phase"],
        json!("reloading")
    );

    let reload_read = http_rpc(
        daemon.http_port(),
        "read.ram",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "addr": "0x20000100", "len": 4}),
    );
    assert_eq!(reload_read["result"]["outcome"]["kind"], json!("busy"));
    assert_eq!(reload_read["result"]["outcome"]["queued"], json!(false));
    assert_eq!(total_probe_calls(&probe_handle), calls_before_reload);

    // Completing reload updates target digest, advances generation, and keeps V1 grant revoked.
    let new_stamp = runtime
        .complete_reload(
            op,
            TargetIdentity::new("STM32F103C8", "fw-blake3-v2"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
        )
        .expect("complete reload");
    assert!(!runtime.is_reloading());
    assert!(!runtime.is_flashing());
    assert!(new_stamp.generation.get() > gen_v1);

    let status_v2 = http_rpc(daemon.http_port(), "broker.status", json!({}));
    assert_eq!(status_v2["result"]["phase"], json!("idle"));
    assert_eq!(
        status_v2["result"]["target"]["firmwareDigest"],
        json!("fw-blake3-v2")
    );
    assert!(status_v2["result"]["activeGrants"]
        .as_array()
        .unwrap()
        .is_empty());

    let stale_v1_grant = http_rpc(
        daemon.http_port(),
        "param.write",
        json!({
            "_clientId": "webui-pid",
            "_clientRole": "webui",
            "sessionId": session_id,
            "generation": new_stamp.generation.get(),
            "grantId": grant_id,
            "value": 3.0,
            "expectedVersion": 1,
        }),
    );
    assert_eq!(
        stale_v1_grant["result"]["outcome"]["code"],
        json!("grant_not_found")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before_reload);

    // 4. Gate E failure path: post-drain reload failure latches `recovery_required`.
    let op = runtime.begin_reload().expect("begin second reload");
    runtime.fail_reload(op, "flash erase failed");
    assert!(!runtime.is_flashing());
    assert_eq!(
        http_rpc(daemon.http_port(), "broker.status", json!({}))["result"]["phase"],
        json!("recovery_required")
    );
    let blocked_after_fail = http_rpc(
        daemon.http_port(),
        "control.request",
        json!({
            "_clientId": "agent-1",
            "_clientRole": "agent",
            "intent": "halt",
            "reason": "after failed reload",
        }),
    );
    assert_eq!(
        blocked_after_fail["result"]["outcome"]["kind"],
        json!("recovery_required")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before_reload);

    let _ = http_rpc(daemon.http_port(), "run.stop", json!({"runId": run_id}));
    let _ = dap.request("disconnect", json!({"terminateDebuggee": false}));
    drop(dap);
    daemon.shutdown();
    actor.shutdown().expect("shutdown mock actor");
}
