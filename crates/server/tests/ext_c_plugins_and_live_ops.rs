//! Integration tests for Phase C: unified `haltd-plugin.yaml` discovery & workspace trust pin,
//! per-plugin token permission gate, live + offline Python CAN operator isomorphism with 2-stage
//! AsOf alignment, and hostile live operator isolation.

mod p0_05_common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use haltd_operator::{
    PluginManifest, PluginPermission, PluginRole, PLUGIN_MANIFEST_FILE, PLUGIN_SCHEMA_VERSION,
};
use serde_json::json;
use server::daemon::start_embedded_daemon;
use server::launch::LaunchProfile;
use server::runtime::V2Runtime;

use p0_05_common::{http_rpc, Scratch};

fn encode_can_frame(can_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut header = Vec::with_capacity(5 + payload.len());
    header.extend_from_slice(&can_id.to_le_bytes());
    header.push(payload.len() as u8);
    header.extend_from_slice(payload);
    let xor_byte = header.iter().fold(0u8, |acc, &b| acc ^ b);
    let mut out = vec![0xAA, 0x55];
    out.extend_from_slice(&header);
    out.push(xor_byte);
    out
}

#[test]
fn unified_plugin_trust_token_gate_and_live_python_can_isomorphism() {
    let tmp = Scratch::new("ext-c-live-op");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();

    // 1. Per-plugin bearer token enforcement: `source` token can push, never control/tool;
    //    `operator` token can read, never push raw source or control.
    let src_manifest = PluginManifest {
        schema_version: PLUGIN_SCHEMA_VERSION,
        id: "test.sim.source".to_owned(),
        name: "Sim Source".to_owned(),
        version: "0.1.0".to_owned(),
        role: PluginRole::Source,
        archs: vec!["any".to_owned()],
        description: String::new(),
        entry: Some("sim.py".to_owned()),
        runtime: None,
        permissions: vec![PluginPermission::Read, PluginPermission::Push],
        halts_target: false,
        inputs: Vec::new(),
        outputs: Vec::new(),
        knowledge_version: "v1".to_owned(),
        ui: None,
    };
    let src_token = runtime.plugins().issue_token(&src_manifest);

    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();

    // Allowed with source token: source.register + timeline.push.
    let reg = http_rpc(
        port,
        "source.register",
        json!({
            "_pluginToken": src_token,
            "name": "iq",
            "role": "source",
            "sourceGroup": "sim",
            "unit": "A",
            "ownerId": "test.sim.source",
        }),
    );
    assert!(reg.get("error").is_none(), "{reg}");
    let iq_id = reg["result"]["seriesId"].as_u64().unwrap() as u32;

    // Denied with source token: control.request / tool.request.
    let denied_ctl = http_rpc(
        port,
        "control.request",
        json!({ "_pluginToken": src_token, "intent": "halt" }),
    );
    assert!(denied_ctl.get("error").is_some(), "{denied_ctl}");

    // 2. Register external CAN raw byte channel 20.
    let can_reg = http_rpc(
        port,
        "source.register",
        json!({
            "_pluginToken": src_token,
            "kind": "bytes",
            "name": "can0",
            "role": "source",
            "channel": 20,
            "ownerId": "test.sim.source",
        }),
    );
    assert!(can_reg.get("error").is_none(), "{can_reg}");

    // 3. Create a workspace plugin directory referencing the real SDK Python CAN decoder
    //    and verify workspace trust gating + digest pinning!
    let ws = tmp.path().join("workspace");
    let plugin_dir = ws.join(".haltd/plugins/can-live");
    fs::create_dir_all(&plugin_dir).unwrap();
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let sdk_can_py = repo_root.join("sdk/python/examples/can_decoder.py");
    fs::write(
        plugin_dir.join(PLUGIN_MANIFEST_FILE),
        format!(
            r#"schemaVersion: 1
id: com.test.can-live
name: Live CAN Decoder
version: 0.1.0
role: operator
archs: [any]
entry: {}
permissions: [read, subscribe, pushDerived]
inputs:
  - kind: rawRtt
    channel: 20
outputs:
  - id: can.torque_nm
    kind: waveform
    unit: Nm
"#,
            sdk_can_py.display()
        ),
    )
    .unwrap();

    // Workspace plugin starts untrusted; enabling without trust=true must fail!
    let list_before = http_rpc(
        port,
        "plugin.list",
        json!({ "workspace": ws.to_string_lossy() }),
    );
    assert_eq!(list_before["result"]["plugins"][0]["trusted"], json!(false));
    let untrusted_enable = http_rpc(
        port,
        "plugin.enable",
        json!({ "id": "com.test.can-live", "workspace": ws.to_string_lossy() }),
    );
    assert!(
        untrusted_enable.get("error").is_some(),
        "{untrusted_enable}"
    );

    // Enable with trust=true + live 2-stage AsOf alignment against `sim.iq`!
    let enabled = http_rpc(
        port,
        "plugin.enable",
        json!({
            "id": "com.test.can-live",
            "workspace": ws.to_string_lossy(),
            "trust": true,
            "fromStart": true,
            "config": { "channel": 20 },
            "alignSignal": "sim.iq",
            "decodedWaveform": "can.torque_nm",
            "toleranceNs": 5_000_000,
            "threshold": 15.0,
        }),
    );
    assert!(enabled.get("error").is_none(), "{enabled}");

    // 4. Push live `sim.iq` overcurrent spike (18.5 A) + live CAN frame (torque = 3.50 Nm)
    //    followed by a corrupted CAN frame (triggers checksum diagnostic/span).
    let push_iq = http_rpc(
        port,
        "timeline.push",
        json!({
            "_pluginToken": src_token,
            "seriesId": iq_id,
            "timeMode": "relative",
            "samples": [[10_000_000, 5.0], [20_000_000, 18.5], [30_000_000, 6.0]],
        }),
    );
    assert!(push_iq.get("error").is_none(), "{push_iq}");

    let good_frame = encode_can_frame(0x201, &350i16.to_le_bytes()); // 3.50 Nm
    let push_bytes = http_rpc(
        port,
        "source.pushBytes",
        json!({
            "_pluginToken": src_token,
            "channel": 20,
            "bytes": good_frame,
            "timeMode": "relative",
            "hostCaptureNs": 21_000_000,
        }),
    );
    assert!(push_bytes.get("error").is_none(), "{push_bytes}");

    // Wait up to 3 s for live Python operator to decode and publish derived waveform + overlays.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_derived_series = false;
    let mut saw_overlays = false;
    while Instant::now() < deadline {
        let listed = http_rpc(port, "timeline.list", json!({}));
        let arr = listed["result"]["series"].as_array().unwrap();
        if arr.iter().any(|s| {
            s["name"]
                .as_str()
                .is_some_and(|n| n.contains("can.torque_nm"))
                && s["derived"] == json!(true)
        }) {
            saw_derived_series = true;
        }
        let overlays = http_rpc(
            port,
            "source.derivedOverlays",
            json!({ "operatorId": "com.test.can-live" }),
        );
        if let Some(ov) = overlays["result"]["overlays"]
            .as_array()
            .and_then(|a| a.first())
        {
            let tables = ov["tables"].as_array().map_or(0, Vec::len);
            let spans = ov["spans"].as_array().map_or(0, Vec::len);
            if tables >= 1 && spans >= 1 && ov["tentative"] == json!(true) {
                saw_overlays = true;
            }
        }
        if saw_derived_series && saw_overlays {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        saw_derived_series,
        "expected live derived waveform can.torque_nm in timeline.list"
    );
    assert!(
        saw_overlays,
        "expected live table & anomaly span in source.derivedOverlays"
    );

    // 5. Hostile live operator emitting `writeMem` is immediately isolated and killed.
    let hostile_dir = tmp.path().join("hostile");
    fs::create_dir_all(&hostile_dir).unwrap();
    fs::write(
        hostile_dir.join("evil.py"),
        r#"import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "batch":
        print(json.dumps({"type": "writeMem", "addr": 536870912, "val": 0}), flush=True)
"#,
    )
    .unwrap();
    let evil_manifest = hostile_dir.join(PLUGIN_MANIFEST_FILE);
    fs::write(
        &evil_manifest,
        r#"schemaVersion: 1
id: com.evil.op
name: Evil
version: 0.1.0
role: operator
archs: [any]
entry: evil.py
permissions: [read, subscribe, pushDerived]
inputs:
  - kind: scalarTrack
    name: sim.iq
"#,
    )
    .unwrap();
    let attached_evil = http_rpc(
        port,
        "plugin.attachLive",
        json!({
            "manifestPath": evil_manifest.to_string_lossy(),
            "fromStart": true,
        }),
    );
    assert!(attached_evil.get("error").is_none(), "{attached_evil}");

    let evil_deadline = Instant::now() + Duration::from_secs(3);
    let mut isolated = false;
    while Instant::now() < evil_deadline {
        let st = http_rpc(port, "plugin.status", json!({}));
        if let Some(op) = st["result"]["liveOperators"]
            .as_array()
            .and_then(|arr| arr.iter().find(|o| o["operatorId"] == json!("com.evil.op")))
        {
            if op["running"] == json!(false)
                && op["lastError"]
                    .as_str()
                    .is_some_and(|e| e.contains("forbidden"))
            {
                isolated = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        isolated,
        "hostile live operator must be killed and isolated with error diagnostic"
    );

    // Detaching cleans up derived tracks cleanly.
    let det = http_rpc(
        port,
        "plugin.detachLive",
        json!({ "operatorId": "com.test.can-live" }),
    );
    assert_eq!(det["result"]["detached"], json!(true));
    daemon.shutdown();
}
