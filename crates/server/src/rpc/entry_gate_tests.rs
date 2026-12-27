//! Integration tests for the P0-05b preview RPC entry gate and `CONTROL-FEEDBACK@1` projection.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use haltd_contracts::ManualClock;
use haltd_session::broker::{
    ApprovalDecision, ClientRole, ControlBroker, ControlIntentKind, ControlIntentRequest,
    FeedbackOutcome, ParamGrantSpec, ParamPlaceSpec, ParamWriteRequest, RamRange, ReadBudget,
    RequestId, Requester, TargetIdentity,
};
use probe_api::actor::{Priority, ProbeActor};
use probe_api::AccessWidth;
use probe_mock::MockProbe;
use serde_json::{json, Value};
use symbols::{LoadOptions, SymbolDb};
use tsdb::Tsdb;

use crate::control::ControlBus;
use crate::ws::Subscriptions;

use super::entry_gate::{
    classify_rpc_method, feedback_to_json, parse_rpc_requester, RpcAccessClass, ALL_RPC_METHODS,
};
use super::{App, Reply};

fn minimal_elf() -> (PathBuf, Arc<SymbolDb>) {
    let path = std::env::temp_dir().join(format!("haltd-p0-05b-gate-{}.elf", std::process::id()));
    let mut hdr = vec![0u8; 52];
    hdr[0..4].copy_from_slice(b"\x7fELF");
    hdr[4] = 1;
    hdr[5] = 1;
    hdr[6] = 1;
    hdr[16..18].copy_from_slice(&2u16.to_le_bytes());
    hdr[18..20].copy_from_slice(&40u16.to_le_bytes());
    hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
    hdr[40..42].copy_from_slice(&52u16.to_le_bytes());
    std::fs::write(&path, hdr).expect("write minimal elf");
    let db = Arc::new(
        SymbolDb::load(
            &path,
            &LoadOptions {
                cache_dir: None,
                no_cache: true,
            },
        )
        .expect("load minimal elf"),
    );
    let _ = std::fs::remove_file(&path);
    (path, db)
}

#[test]
fn rpc_classification_table_has_no_duplicates_and_covers_all_bypass_entries() {
    let mut seen = HashSet::new();
    for &(method, _) in ALL_RPC_METHODS {
        assert!(seen.insert(method), "duplicate RPC method {method}");
    }
    for write_method in ["watch.write", "eval.write", "rtt.write"] {
        assert!(matches!(
            classify_rpc_method(write_method),
            Some(RpcAccessClass::DirectTargetWrite(_))
        ));
    }
    for read_method in [
        "eval.read",
        "eval.readBatch",
        "eval.truthy",
        "watch.add",
        "watch.modify",
        "watch.expand",
    ] {
        assert!(matches!(
            classify_rpc_method(read_method),
            Some(RpcAccessClass::DirectTargetRead(_))
        ));
    }
    for ctl_method in [
        "target.halt",
        "target.go",
        "target.reset",
        "target.tasks",
        "target.breakAt",
        "session.fault",
        "flash.reload",
        "timeline.add",
        "timeline.remove",
        "timeline.clear",
        "timeline.applyBatch",
        "timeline.setRate",
    ] {
        assert!(matches!(
            classify_rpc_method(ctl_method),
            Some(RpcAccessClass::DirectRunControl(_))
        ));
    }

    // Data-channel client claiming "dap" is downgraded and never inherits DAP identity.
    let spoof = parse_rpc_requester(&json!({"_clientRole": "dap", "_clientId": "spoof"}));
    assert_eq!(spoof.role, ClientRole::WebUi);
    let agent = parse_rpc_requester(&json!({"_clientRole": "agent", "_clientId": "bot-1"}));
    assert_eq!(agent.role, ClientRole::Agent);

    // Living exhaustiveness guard: every `"method" =>` arm in App::dispatch must appear in ALL_RPC_METHODS.
    let rpc_mod_src = include_str!("mod.rs");
    let dispatch_src = rpc_mod_src
        .split("fn dispatch(")
        .nth(1)
        .expect("App::dispatch must exist in rpc/mod.rs");
    let mut dispatch_methods = HashSet::new();
    for line in dispatch_src.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('"') {
            if let Some((method, after)) = rest.split_once('"') {
                if after.trim_start().starts_with("=>") {
                    dispatch_methods.insert(method);
                    assert!(
                        classify_rpc_method(method).is_some(),
                        "RPC method {method:?} in App::dispatch is missing from ALL_RPC_METHODS"
                    );
                }
            }
        }
    }
    assert_eq!(
        dispatch_methods, seen,
        "ALL_RPC_METHODS must stay in exact 1:1 sync with App::dispatch"
    );
}

#[test]
fn preview_entry_gate_blocks_all_bypass_rpcs_with_zero_probe_and_control_calls() {
    let mut mock = MockProbe::new();
    mock.add_region(0x2000_0000, 42u32.to_le_bytes().to_vec());
    let actor = ProbeActor::spawn(Box::new(mock));
    let handle = actor.handle();
    let probe_info = handle
        .call_blocking(Priority::P0, |p| p.info())
        .expect("probe info");
    let (elf_path, db) = minimal_elf();

    let tsdb = Arc::new(Tsdb::default());
    let sampler = sampler::Sampler::new(tsdb.clone());
    sampler.bind(sampler::Binding {
        handle: handle.clone(),
        db,
        device: "STM32H723VG".to_owned(),
        elf: elf_path,
        speed_khz: 4000,
        probe: probe_info,
        memory: Vec::new(),
        visualizer_files: Vec::new(),
        config: sampler::SamplingConfig::default(),
        rtt_config: None,
        rtt_auto: sampler::RttAuto::default(),
        workspace: None,
    });
    let rtt = ::rtt::Rtt::new(tsdb);
    let control = ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
    let (ctl_tx, ctl_rx) = mpsc::channel();
    control.set_controller(Some(ctl_tx));

    let clock = Arc::new(ManualClock::new(10_000_000_000));
    let broker = Arc::new(
        ControlBroker::with_clock(
            TargetIdentity::new("STM32H723VG", "fw-preview-1"),
            vec![RamRange::new(0x2000_0000, 0x1000)],
            ReadBudget::default(),
            clock,
        )
        .expect("broker"),
    );
    let preview_app = App::with_preview_broker(
        sampler.clone(),
        rtt.clone(),
        control.clone(),
        Arc::clone(&broker),
    );
    let subs = Subscriptions::default();

    // Snapshot P0 and P3 actor call counts before firing all 14 bypass RPCs.
    let before = handle.stats();
    let blocked_calls: Vec<(&str, Value, u64)> = vec![
        ("watch.write", json!({"id": 1, "value": "99"}), 101),
        (
            "eval.write",
            json!({"target": "0x20000000", "value": "7", "_clientRole": "dap"}),
            102,
        ),
        ("eval.write", json!({"target": "g_kp", "value": "1.5"}), 103),
        ("rtt.write", json!({"ch": 0, "data": "cmd\n"}), 104),
        ("eval.read", json!({"target": "0x20000000"}), 105),
        (
            "eval.readBatch",
            json!({"items": [{"target": "0x20000000"}]}),
            106,
        ),
        ("eval.truthy", json!({"expr": "1"}), 107),
        ("target.halt", json!({}), 108),
        ("target.go", json!({}), 109),
        (
            "target.reset",
            json!({"halt": true, "_clientRole": "agent", "_clientId": "bot"}),
            110,
        ),
        ("target.tasks", json!({"halt": true}), 111),
        ("target.breakAt", json!({"target": "main"}), 112),
        ("session.fault", json!({}), 113),
        ("flash.reload", json!({"elf": "app.elf"}), 114),
        ("watch.add", json!({"expr": "0x40000000"}), 115),
        ("timeline.add", json!({"expr": "g_kp"}), 116),
        ("session.stats", json!({"includeCalls": true}), 117),
    ];

    for (method, params, req_id) in &blocked_calls {
        let err = preview_app
            .dispatch(method, params, &json!(req_id), &subs)
            .expect_err(&format!("{method} must be blocked in preview"));
        assert_eq!(
            err.data.as_ref().map(|d| d.code),
            Some("E_UNSUPPORTED"),
            "unexpected diagnostic for {method}"
        );
        let detail = err
            .data
            .as_ref()
            .and_then(|d| d.detail.as_deref())
            .expect("structured feedback detail");
        let fb_json: Value = serde_json::from_str(detail).expect("valid feedback JSON");
        assert_eq!(fb_json["requestId"], json!(req_id));
        assert_eq!(fb_json["outcome"]["kind"], json!("denied"));
        assert_eq!(
            fb_json["outcome"]["code"],
            json!("unprotected_entry_disabled")
        );
    }

    // Zero P0/P3/P4 probe actor calls, zero ControlBus forwards, and target RAM untouched (42).
    let after = handle.stats();
    for prio in [Priority::P0, Priority::P3, Priority::P4] {
        assert_eq!(
            after[prio as usize].executed, before[prio as usize].executed,
            "unexpected probe call on {prio:?}"
        );
    }
    assert!(ctl_rx.try_recv().is_err());

    let ram_val = handle
        .call_blocking(Priority::P0, |p| {
            let mut buf = [0u8; 4];
            p.read_mem(0x2000_0000, &mut buf, AccessWidth::U32)?;
            Ok::<u32, probe_api::ProbeError>(u32::from_le_bytes(buf))
        })
        .expect("actor call")
        .expect("read ram");
    assert_eq!(ram_val, 42);

    // Audit log recorded all 14 blocked attempts, refined raw hex write, and clamped spoofed "dap".
    let audit = broker.audit_log();
    assert_eq!(audit.len(), blocked_calls.len());
    let raw_entry = audit
        .iter()
        .find(|e| e.request_id == RequestId(102))
        .expect("raw hex eval.write audit");
    assert_eq!(raw_entry.operation.as_ref(), "raw_address_write");
    assert_eq!(raw_entry.requester.role, ClientRole::WebUi);

    // Local / published read-only RPCs still succeed in preview mode.
    for method in [
        "session.status",
        "watch.list",
        "timeline.list",
        "rtt.status",
        "paths.info",
    ] {
        let Ok(Reply::Json(_)) = preview_app.dispatch(method, &json!({}), &json!(200), &subs)
        else {
            panic!("read-only RPC {method} should stay enabled in preview");
        };
    }

    // Default stable App::new keeps 0.10.1 behavior unchanged.
    let stable_app = App::new(sampler.clone(), rtt, control);
    let Ok(Reply::Json(eval_ok)) = stable_app.dispatch(
        "eval.read",
        &json!({"target": "0x20000000"}),
        &json!(300),
        &subs,
    ) else {
        panic!("default stable App must preserve legacy eval.read");
    };
    assert_eq!(eval_ok["values"][0], json!(42));

    sampler.unbind();
    let _ = actor.shutdown();
}

#[test]
fn control_feedback_json_projection_matches_ui_12_replay_sequence() {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let broker = ControlBroker::with_clock(
        TargetIdentity::new("STM32H723VG", "fw-ui12"),
        vec![RamRange::new(0x2000_0000, 0x1000)],
        ReadBudget::default(),
        clock.clone(),
    )
    .expect("broker");
    let dap = Requester::new("dap-1", ClientRole::Dap);
    let webui = Requester::new("webui-1", ClientRole::WebUi);
    let agent = Requester::new("agent-1", ClientRole::Agent);
    broker.claim_control(RequestId(1), dap.clone(), "F5");
    let stamp = broker.stamp();
    let FeedbackOutcome::ParamGranted { grant_id, .. } = broker
        .grant_param(
            RequestId(2),
            dap.clone(),
            ParamGrantSpec {
                grantee: webui.clone(),
                symbol: "pid.kp".into(),
                type_name: "f32".into(),
                place: ParamPlaceSpec::FixedPlainRam {
                    addr: 0x2000_0010,
                    size_bytes: 4,
                },
                min_value: 0.0,
                max_value: 10.0,
                min_interval_ns: 1_000_000,
                ttl_ns: 100_000_000,
                initial_value: Some(1.0),
            },
            "PID grant",
        )
        .outcome
    else {
        panic!("expected ParamGranted");
    };

    // PID confirmed with 0.0 and handoffOccurred == false.
    let pid_zero = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(10),
            requester: webui,
            stamp,
            grant_id,
            value: 0.0,
            expected_version: 0,
            reason: "set zero".into(),
        },
        |_, _, _| Ok(()),
    );
    let pid_json = feedback_to_json(&pid_zero);
    assert_eq!(pid_json["requestId"], json!(10));
    assert_eq!(pid_json["handoffOccurred"], json!(false));
    assert_eq!(pid_json["outcome"]["kind"], json!("param_confirmed"));
    assert_eq!(pid_json["outcome"]["value"], json!(0.0));
    assert!(pid_json["sessionId"]
        .as_str()
        .is_some_and(|s| s.starts_with("session_")));

    // Agent reset -> pending_approval (executed: false) -> denied -> recovery_required.
    let pending = broker.request_control_intent(ControlIntentRequest {
        request_id: RequestId(11),
        requester: agent,
        stamp,
        intent: ControlIntentKind::Reset { halt: true },
        ttl_ns: 50_000_000,
        reason: "agent reset".into(),
    });
    let pending_json = feedback_to_json(&pending);
    assert_eq!(pending_json["outcome"]["kind"], json!("pending_approval"));
    assert_eq!(pending_json["outcome"]["executed"], json!(false));

    let FeedbackOutcome::PendingApproval { approval_id, .. } = pending.outcome else {
        panic!("expected PendingApproval");
    };
    let denied = broker.decide_approval(
        dap,
        approval_id,
        ApprovalDecision::Deny {
            reason: "user declined".into(),
        },
        |_| Ok(()),
    );
    let denied_json = feedback_to_json(&denied);
    assert_eq!(denied_json["requestId"], json!(11));
    assert_eq!(denied_json["outcome"]["kind"], json!("denied"));
    assert_eq!(denied_json["outcome"]["code"], json!("operator_denied"));

    clock.advance(Duration::from_millis(5)).unwrap();
    broker.transport_lost("SWD unplugged");
    let pub_recovery = broker.read_published(
        RequestId(12),
        Requester::new("cli-1", ClientRole::Cli),
        "pid.kp",
    );
    let pub_json = feedback_to_json(&pub_recovery);
    assert_eq!(pub_json["outcome"]["kind"], json!("published_read"));
    assert_eq!(pub_json["outcome"]["stale"], json!(true));
    assert_eq!(
        pub_json["outcome"]["phase"]["kind"],
        json!("recovery_required")
    );
}
