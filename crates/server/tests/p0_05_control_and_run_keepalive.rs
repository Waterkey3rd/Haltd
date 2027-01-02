//! P0-05 three-line integration tests for Acceptance Gates C and F:
//! - Gate C: Single-authority arbitration across real TCP DAP, WebUI, CLI, and Agent
//!   with one bound `MockProbe` actor (zero-handoff PID tuning including `0.0`, bounds/TTL
//!   enforcement, published & cache-first plain-RAM reads, Agent approval/deny + DAP sync
//!   notifications, and zero-probe blocking of unbrokered bypass RPCs).
//! - Gate F: Explicit independent Run keepalive surviving DAP disconnect past idle window,
//!   manual window pinning (0 probe calls / 0 Halt), incomplete post-window reporting,
//!   dual live+offline isolated Views, vs normal F5 disconnect & history-only release.

mod p0_05_common;

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use haltd_contracts::ManualClock;
use haltd_run::{
    Batch, RunConfig, RunEngine, SamplePoint, SampleValue, SourceDesc, SourceId, TimeQuality,
};
use haltd_session::broker::{
    ApprovalDecision, ApprovalId, ClientRole, ControlBroker, FeedbackOutcome, ParamGrantSpec,
    ParamPlaceSpec, RamRange, ReadBudget, RequestId, Requester, TargetIdentity,
};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::AccessWidth;
use probe_mock::MockProbe;
use serde_json::json;
use server::daemon::{start_embedded_daemon, IdleAction, IdleTracker};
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
    ram[0x200..0x204].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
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
fn gate_c_cross_client_pid_tuning_reads_agent_approval_and_bypass_blocking() {
    let tmp = Scratch::new("gate-c");
    let clock = Arc::new(ManualClock::new(1_000_000_000));

    // Single ProbeActor + MockProbe representing the single hardware executor.
    let (actor, probe_handle) = spawn_connected_mock();

    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::with_clock(
            TargetIdentity::new("STM32H723VG", "fw-sha256-aaa111"),
            vec![RamRange::new(0x2000_0000, 128 * 1024)],
            ReadBudget {
                max_bytes: 64,
                min_interval_ns: 20_000_000,
                cache_fresh_ns: 50_000_000,
            },
            Arc::clone(&clock) as Arc<dyn haltd_contracts::Clock>,
        )
        .expect("create broker"),
    );
    let executor = Arc::new(ProbeHandleExecutor::new(probe_handle.clone(), None));
    let runtime = V2Runtime::with_hardware(profile, Arc::clone(&broker), executor);
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).unwrap();

    // 1. Real DAP client connects over TCP and automatically claims authentic ClientRole::Dap.
    let mut dap = DapTestClient::connect(daemon.dap_port());
    let init = dap.request("initialize", json!({}));
    assert_eq!(init["success"], json!(true));

    let dap_status = dap.request("haltd/brokerStatus", json!({}));
    assert_eq!(dap_status["success"], json!(true));
    assert_eq!(dap_status["body"]["owner"]["role"], json!("dap"));
    let session_id = dap_status["body"]["sessionId"].as_str().unwrap().to_owned();
    let gen_before = dap_status["body"]["generation"].as_u64().unwrap();

    // 2. Spoofed `_clientRole: "dap"` over HTTP RPC is downgraded and denied (0 probe calls).
    let calls_before = total_probe_calls(&probe_handle);
    let spoofed = http_rpc(
        daemon.http_port(),
        "param.grant",
        json!({
            "_clientId": "evil-webui",
            "_clientRole": "dap",
            "granteeId": "webui-pid",
            "granteeRole": "webui",
            "symbol": "g_ctrl.kp",
            "addr": "0x20000100",
            "sizeBytes": 4,
            "minValue": 0.0,
            "maxValue": 10.0,
        }),
    );
    assert_eq!(spoofed["result"]["outcome"]["kind"], json!("denied"));
    assert_eq!(
        spoofed["result"]["outcome"]["code"],
        json!("not_controller")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before);

    // 3. Removed custom DAP approval command is rejected; authentic DAP owner grants directly via broker.
    assert_eq!(dap.request("haltd/grantParam", json!({}))["success"], false);
    let grant_fb = broker.grant_param(
        RequestId(10),
        runtime.dap_owner().expect("dap owner"),
        ParamGrantSpec {
            grantee: Requester::new("webui-pid", ClientRole::WebUi),
            symbol: "g_ctrl.kp".into(),
            type_name: "f32".into(),
            place: ParamPlaceSpec::FixedPlainRam {
                addr: 0x2000_0100,
                size_bytes: 4,
            },
            min_value: 0.0,
            max_value: 10.0,
            min_interval_ns: 0,
            ttl_ns: 10_000_000_000,
            initial_value: Some(1.5),
        },
        "test grant",
    );
    let FeedbackOutcome::ParamGranted { grant_id, .. } = grant_fb.outcome else {
        panic!("expected ParamGranted: {grant_fb:?}");
    };
    let grant_id = grant_id.0;

    // 4. WebUI performs 20 rapid tuning writes (including 0.0) -> 0 handoffs, all confirmed.
    for step in 0..20u64 {
        let val = if step == 0 { 0.0 } else { (step as f64) * 0.5 };
        let reply = http_rpc(
            daemon.http_port(),
            "param.write",
            json!({
                "_clientId": "webui-pid",
                "_clientRole": "webui",
                "sessionId": session_id,
                "generation": gen_before,
                "grantId": grant_id,
                "value": val,
                "expectedVersion": step,
                "reason": "pid sweep",
            }),
        );
        assert_eq!(reply["result"]["handoffOccurred"], json!(false));
        assert_eq!(reply["result"]["outcome"]["kind"], json!("param_confirmed"));
        assert_eq!(reply["result"]["outcome"]["version"], json!(step + 1));
    }
    // Verify RAM holds final written f32 value (19 * 0.5 = 9.5) and generation did not rotate.
    let final_bytes = probe_handle
        .call_blocking(Priority::P3, |p| {
            let mut b = [0u8; 4];
            p.read_mem(0x2000_0100, &mut b, AccessWidth::U32)?;
            Ok::<[u8; 4], probe_api::ProbeError>(b)
        })
        .unwrap()
        .unwrap();
    assert!((f32::from_le_bytes(final_bytes) - 9.5).abs() < 1e-5);
    assert_eq!(broker.stamp().generation.get(), gen_before);

    // 5. Out-of-range, stale version, and MMIO/raw-address writes cause ZERO probe calls.
    let calls_before_bad = total_probe_calls(&probe_handle);
    let oor = http_rpc(
        daemon.http_port(),
        "param.write",
        json!({
            "_clientId": "webui-pid",
            "_clientRole": "webui",
            "sessionId": session_id,
            "generation": gen_before,
            "grantId": grant_id,
            "value": 10.5,
            "expectedVersion": 20,
        }),
    );
    assert_eq!(oor["result"]["outcome"]["kind"], json!("denied"));
    assert_eq!(oor["result"]["outcome"]["code"], json!("out_of_range"));

    let conflict = http_rpc(
        daemon.http_port(),
        "param.write",
        json!({
            "_clientId": "webui-pid",
            "_clientRole": "webui",
            "sessionId": session_id,
            "generation": gen_before,
            "grantId": grant_id,
            "value": 2.0,
            "expectedVersion": 5,
        }),
    );
    assert_eq!(conflict["result"]["outcome"]["kind"], json!("conflict"));

    // All unbrokered legacy bypass RPCs are blocked with zero probe calls.
    for (method, params) in [
        ("watch.write", json!({"id": 1, "value": "3.0"})),
        (
            "eval.write",
            json!({"target": "0x20000100", "value": "3.0"}),
        ),
        ("rtt.write", json!({"channel": 0, "data": "abc"})),
        ("eval.read", json!({"target": "0x20000100"})),
        ("target.reset", json!({"halt": true})),
        ("flash.reload", json!({"halt": true})),
    ] {
        let blocked = http_rpc(daemon.http_port(), method, params);
        assert!(
            blocked.get("error").is_some(),
            "legacy bypass RPC {method} must be blocked"
        );
        assert_eq!(blocked["error"]["data"]["code"], json!("E_UNSUPPORTED"));
    }
    assert_eq!(total_probe_calls(&probe_handle), calls_before_bad);

    // 6. CLI reads published value (0 probe calls) and bounded plain RAM (live then cache hit;
    //    MMIO rejected with 0 probe calls).
    clock
        .advance(Duration::from_millis(15))
        .expect("advance clock");
    let published = http_rpc(
        daemon.http_port(),
        "read.published",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "symbol": "g_ctrl.kp"}),
    );
    assert_eq!(
        published["result"]["outcome"]["kind"],
        json!("published_read")
    );
    assert_eq!(published["result"]["outcome"]["value"], json!(9.5));
    assert_eq!(published["result"]["outcome"]["stale"], json!(false));
    assert_eq!(published["result"]["outcome"]["ageNs"], json!(15_000_000));
    assert_eq!(total_probe_calls(&probe_handle), calls_before_bad);

    let live_ram = http_rpc(
        daemon.http_port(),
        "read.ram",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "addr": "0x20000200", "len": 4}),
    );
    assert_eq!(live_ram["result"]["outcome"]["kind"], json!("ram_read"));
    assert_eq!(live_ram["result"]["outcome"]["origin"], json!("live_ram"));
    assert_eq!(
        live_ram["result"]["outcome"]["bytes"],
        json!([0x11, 0x22, 0x33, 0x44])
    );
    let calls_after_live_ram = total_probe_calls(&probe_handle);
    assert_eq!(calls_after_live_ram, calls_before_bad + 1);

    let cached_ram = http_rpc(
        daemon.http_port(),
        "read.ram",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "addr": "0x20000200", "len": 4}),
    );
    assert_eq!(
        cached_ram["result"]["outcome"]["origin"],
        json!("ram_cache")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_after_live_ram);

    let mmio_denied = http_rpc(
        daemon.http_port(),
        "read.ram",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "addr": "0x40000000", "len": 4}),
    );
    assert_eq!(mmio_denied["result"]["outcome"]["kind"], json!("denied"));
    assert_eq!(
        mmio_denied["result"]["outcome"]["code"],
        json!("forbidden_region")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_after_live_ram);

    // 7. Agent requests Reset -> PendingApproval (0 probe calls); deny = 0 calls;
    //    approve by DAP = exactly 1 probe call + DAP event & sync notification.
    let agent_deny_req = http_rpc(
        daemon.http_port(),
        "control.request",
        json!({
            "_clientId": "agent-1",
            "_clientRole": "agent",
            "sessionId": session_id,
            "generation": gen_before,
            "intent": "reset",
            "halt": true,
            "ttlNs": 5_000_000_000_u64,
            "reason": "recover sensor",
        }),
    );
    assert_eq!(
        agent_deny_req["result"]["outcome"]["kind"],
        json!("pending_approval")
    );
    let deny_approval_id = agent_deny_req["result"]["outcome"]["approvalId"]
        .as_u64()
        .unwrap();
    assert_eq!(total_probe_calls(&probe_handle), calls_after_live_ram);

    let pending = http_rpc(daemon.http_port(), "broker.status", json!({}));
    let request = &pending["result"]["pendingApprovals"][0];
    assert_eq!(request["intent"], "reset_halt");
    assert_eq!(request["approvalId"], deny_approval_id);

    assert_eq!(
        dap.request("haltd/decideApproval", json!({}))["success"],
        false
    );
    let denied_by_dap = broker.decide_approval(
        runtime.dap_owner().expect("dap owner"),
        ApprovalId(deny_approval_id),
        ApprovalDecision::Deny {
            reason: "not now".into(),
        },
        |intent| runtime.hardware().execute_control(intent),
    );
    assert!(matches!(
        denied_by_dap.outcome,
        FeedbackOutcome::Denied {
            code: haltd_session::broker::DenyCode::OperatorDenied,
            ..
        }
    ));
    assert_eq!(total_probe_calls(&probe_handle), calls_after_live_ram);

    let agent_ok_req = http_rpc(
        daemon.http_port(),
        "control.request",
        json!({
            "_clientId": "agent-1",
            "_clientRole": "agent",
            "sessionId": session_id,
            "generation": gen_before,
            "intent": "reset",
            "halt": true,
            "ttlNs": 5_000_000_000_u64,
            "reason": "approved reset",
        }),
    );
    let ok_approval_id = agent_ok_req["result"]["outcome"]["approvalId"]
        .as_u64()
        .unwrap();
    let approved_by_dap = broker.decide_approval(
        runtime.dap_owner().expect("dap owner"),
        ApprovalId(ok_approval_id),
        ApprovalDecision::Approve,
        |intent| runtime.hardware().execute_control(intent),
    );
    assert!(matches!(
        approved_by_dap.outcome,
        FeedbackOutcome::ControlExecuted {
            synced_to_controller: true,
            ..
        }
    ));
    assert_eq!(total_probe_calls(&probe_handle), calls_after_live_ram + 1);
    assert!(broker
        .sync_notifications()
        .iter()
        .any(|n| n.approval_id == Some(ApprovalId(ok_approval_id))));
    let msgs = http_rpc(daemon.http_port(), "broker.messages", json!({"limit": 20}));
    assert!(msgs["result"]["latestSeq"].as_u64().unwrap() >= 1);
    assert!(msgs["result"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| !m["operation"].as_str().unwrap().starts_with("read.")));

    let status_after = http_rpc(daemon.http_port(), "broker.status", json!({}));
    assert_eq!(
        status_after["result"]["syncNotifications"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 8. Expired grant causes ZERO probe calls.
    clock
        .advance(Duration::from_secs(15))
        .expect("advance clock");
    let expired = http_rpc(
        daemon.http_port(),
        "param.write",
        json!({
            "_clientId": "webui-pid",
            "_clientRole": "webui",
            "sessionId": session_id,
            "generation": gen_before,
            "grantId": grant_id,
            "value": 1.0,
            "expectedVersion": 20,
        }),
    );
    assert_eq!(expired["result"]["outcome"]["kind"], json!("expired"));
    assert_eq!(total_probe_calls(&probe_handle), calls_after_live_ram + 1);

    // 9. Rebinding to a narrower target (e.g. STM32F103C8 20 KiB SRAM) updates target
    //    metadata, revokes prior-firmware grants, and rejects out-of-SRAM reads (0 probe calls).
    let calls_before_rebind = total_probe_calls(&probe_handle);
    runtime.bind_target(
        TargetIdentity::new("STM32F103C8", "fw-blake3-f103-screen"),
        vec![RamRange::new(0x2000_0000, 20 * 1024)],
    );
    let status_rebound = http_rpc(daemon.http_port(), "broker.status", json!({}));
    assert_eq!(
        status_rebound["result"]["target"]["device"],
        json!("STM32F103C8")
    );
    assert_eq!(
        status_rebound["result"]["target"]["firmwareDigest"],
        json!("fw-blake3-f103-screen")
    );
    assert!(status_rebound["result"]["activeGrants"]
        .as_array()
        .unwrap()
        .is_empty());
    let past_20k = http_rpc(
        daemon.http_port(),
        "read.ram",
        json!({"_clientId": "cli-obs", "_clientRole": "cli", "addr": "0x20006000", "len": 4}),
    );
    assert_eq!(
        past_20k["result"]["outcome"]["code"],
        json!("forbidden_region")
    );
    assert_eq!(total_probe_calls(&probe_handle), calls_before_rebind);

    let _ = dap.request("disconnect", json!({"terminateDebuggee": false}));
    drop(dap);
    daemon.shutdown();
    actor.shutdown().expect("shutdown mock actor");
}

#[test]
fn gate_f_explicit_run_keepalive_manual_pin_and_isolated_views_across_dap_exit() {
    let tmp = Scratch::new("gate-f");
    let workspace = tmp.path().join("project");
    fs::create_dir_all(workspace.join(".haltd")).unwrap();
    let project_yaml = workspace.join(".haltd/project.yaml");
    fs::write(&project_yaml, "target:\n  device: STM32H723VG\n").unwrap();

    // Pre-existing sealed historical Run for independent offline View B.
    let history_dir = tmp.path().join("historical-run");
    let hist_engine = RunEngine::create(RunConfig::new(&history_dir), None).unwrap();
    hist_engine
        .register_source(SourceDesc {
            id: SourceId(1),
            name: "hist_speed".to_owned(),
            unit: Some("rpm".to_owned()),
            schema_rev: 1,
            time_quality: TimeQuality::HostCaptureOnly,
        })
        .unwrap();
    hist_engine
        .append_batch(Batch {
            source_id: SourceId(1),
            schema_rev: 1,
            samples: vec![SamplePoint {
                source_seq: 1,
                host_capture_ns: 50_000_000,
                raw_tick: None,
                value: SampleValue::Value(1500.0),
            }],
        })
        .unwrap();
    let hist_summary = hist_engine.seal().unwrap();

    let (actor, probe_handle) = spawn_connected_mock();
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32H723VG", "fw-sha256-bbb222"),
            vec![RamRange::new(0x2000_0000, 128 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = V2Runtime::with_hardware(
        profile,
        broker,
        Arc::new(ProbeHandleExecutor::new(probe_handle.clone(), None)),
    );
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).unwrap();

    // 1. DAP connects and starts an explicit independent Run under `.haltd/runs/...`.
    let mut dap = DapTestClient::connect(daemon.dap_port());
    let _ = dap.request("initialize", json!({}));
    let started = dap.request(
        "haltd/runStart",
        json!({
            "dir": workspace.join(".haltd/runs").to_string_lossy(),
            "sources": [{"id": 1, "name": "iq", "unit": "A"}],
            "maxSegmentSamples": 2,
            "maxRetainedSegments": 2,
        }),
    );
    assert_eq!(started["success"], json!(true));
    assert_eq!(started["body"]["keepalive"], json!(true));
    let live_run_id = started["body"]["runId"].as_str().unwrap().to_owned();

    // Append initial batches before DAP exits.
    for seq in 1..=3u64 {
        let _ = http_rpc(
            daemon.http_port(),
            "run.append",
            json!({
                "runId": live_run_id,
                "sourceId": 1,
                "samples": [{"sourceSeq": seq, "hostCaptureNs": (seq as i64) * 100_000_000, "value": (seq as f64) * 2.0}],
            }),
        );
    }

    // Open two isolated Views: View A on live Run, View B on offline historical Run.
    let view_a = http_rpc(
        daemon.http_port(),
        "view.open",
        json!({"runId": live_run_id}),
    )["result"]["viewId"]
        .as_u64()
        .unwrap();
    let view_b = http_rpc(
        daemon.http_port(),
        "view.open",
        json!({"dir": history_dir.to_string_lossy()}),
    )["result"]["viewId"]
        .as_u64()
        .unwrap();

    // 2. DAP disconnects while explicit Run is active!
    let gen_before_disconnect = runtime.broker().stamp().generation.get();
    let disc = dap.request("disconnect", json!({"terminateDebuggee": false}));
    assert_eq!(disc["success"], json!(true));
    assert_eq!(disc["body"]["explicitRunKeptAlive"], json!(true));
    drop(dap);

    // Wait briefly for DAP thread cleanup; confirm DAP control released while explicit Run survives.
    std::thread::sleep(Duration::from_millis(40));
    assert!(runtime.broker().owner().is_none());
    assert!(runtime.broker().stamp().generation.get() > gen_before_disconnect);
    assert!(runtime.has_explicit_run_keepalive());

    // `/api/identity` reflects active recording even with no DAP controller attached.
    let id_after_disc = probe_http_identity(daemon.http_port(), Duration::from_millis(500));
    assert!(matches!(
        id_after_disc,
        HandshakeProbe::Identity(ref id) if !id.activity.active_debug_session && id.activity.active_recording
    ));

    // IdleTracker stays Stay far past the old 30s idle limit while explicit Run is active.
    let t0 = Instant::now();
    let limit = Duration::from_secs(30);
    let mut tracker = IdleTracker::new(limit, t0);
    assert_eq!(
        tracker.update_with_run(false, true, 0, t0 + limit * 5),
        IdleAction::Stay
    );

    // 3. Explicit Run keeps ingesting batches AFTER DAP exit, and manual pin uses 0 probe calls.
    let calls_before_pin = total_probe_calls(&probe_handle);
    let _ = http_rpc(
        daemon.http_port(),
        "run.append",
        json!({
            "runId": live_run_id,
            "sourceId": 1,
            "samples": [{"sourceSeq": 4, "hostCaptureNs": 400_000_000, "value": 8.0}],
        }),
    );
    let pin = http_rpc(
        daemon.http_port(),
        "run.pin",
        json!({"runId": live_run_id, "plannedStartNs": 200_000_000, "plannedEndNs": 900_000_000}),
    );
    assert_eq!(pin["result"]["plannedStartNs"], json!(200_000_000));
    assert_eq!(pin["result"]["plannedEndNs"], json!(900_000_000));
    assert_eq!(
        total_probe_calls(&probe_handle),
        calls_before_pin,
        "manual window pin must never halt or issue probe calls"
    );

    // 4. Dual Views remain completely isolated (View A sees live run, View B sees offline history).
    let snap_a = http_rpc(
        daemon.http_port(),
        "view.snapshot",
        json!({"viewId": view_a}),
    );
    let snap_b = http_rpc(
        daemon.http_port(),
        "view.snapshot",
        json!({"viewId": view_b}),
    );
    assert_eq!(snap_a["result"]["runId"], json!(live_run_id));
    assert_eq!(snap_b["result"]["runId"], json!(hist_summary.run_id));
    assert_ne!(snap_a["result"]["runId"], snap_b["result"]["runId"]);
    assert_eq!(
        snap_b["result"]["batches"][0]["samples"][0]["value"],
        json!(1500.0)
    );

    // 5. Stop explicit Run early (before plannedEndNs=900ms) -> seals with missingPostWindow=true,
    //    drops keepalive, and IdleTracker now releases probe while keeping history viewer alive.
    let stopped = http_rpc(
        daemon.http_port(),
        "run.stop",
        json!({"runId": live_run_id}),
    );
    assert_eq!(stopped["result"]["keepalive"], json!(false));
    let pinned_windows = stopped["result"]["summary"]["pinnedWindows"]
        .as_array()
        .expect("pinnedWindows");
    assert_eq!(pinned_windows.len(), 1);
    assert_eq!(pinned_windows[0]["missingPostWindow"], json!(true));
    assert_eq!(pinned_windows[0]["actualEndNs"], json!(400_000_000));
    assert!(!runtime.has_explicit_run_keepalive());

    let stop_time = t0 + limit * 5;
    assert_eq!(
        tracker.update_with_run(false, false, 1, stop_time + limit),
        IdleAction::ReleaseProbe
    );

    // 6. Control comparison: normal F5 session with NO explicit Run disconnects cleanly like 0.10.1.
    let mut dap2 = DapTestClient::connect(daemon.dap_port());
    let _ = dap2.request("initialize", json!({}));
    let disc2 = dap2.request("disconnect", json!({"terminateDebuggee": false}));
    assert_eq!(disc2["success"], json!(true));
    assert!(disc2["body"].get("explicitRunKeptAlive").is_none());
    drop(dap2);
    std::thread::sleep(Duration::from_millis(40));

    let id_final = probe_http_identity(daemon.http_port(), Duration::from_millis(500));
    assert!(matches!(
        id_final,
        HandshakeProbe::Identity(ref id) if !id.activity.active_debug_session && !id.activity.active_recording
    ));
    assert_eq!(
        fs::read_to_string(&project_yaml).unwrap(),
        "target:\n  device: STM32H723VG\n"
    );

    daemon.shutdown();
    actor.shutdown().expect("shutdown mock actor");
}
