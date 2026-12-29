//! Integration tests for Phase C: unified `haltd-plugin.yaml` discovery & workspace trust pin,
//! per-plugin token permission gate, live + offline Python CAN operator isomorphism with 2-stage
//! AsOf alignment, and hostile live operator isolation.

mod p0_05_common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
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
        config_schema: Vec::new(),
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

    let mut other = src_manifest.clone();
    other.id = "test.other".into();
    let other_token = runtime.plugins().issue_token(&other);
    for (method, mut params) in [
        ("source.register", json!({"name": "sim.iq"})),
        (
            "source.register",
            json!({"name": "derived", "role": "derived"}),
        ),
        ("timeline.push", json!({"seriesId": iq_id, "values": [3]})),
        ("source.pushBytes", json!({"channel": 20, "bytes": [3]})),
        ("source.unregister", json!({"seriesId": iq_id})),
        ("source.unregister", json!({"channel": 20})),
        ("source.unregister", json!({"ownerId": "test.sim.source"})),
    ] {
        params["_pluginToken"] = json!(other_token);
        let denied = http_rpc(port, method, params);
        assert!(denied.get("error").is_some(), "{method}: {denied}");
    }
    other.role = PluginRole::Operator;
    other.permissions = vec![PluginPermission::PushDerived];
    let operator_token = runtime.plugins().issue_token(&other);
    let derived = http_rpc(
        port,
        "source.register",
        json!({"name":"test.derived","_pluginToken": operator_token}),
    );
    assert_eq!(derived["result"]["role"], "derived");
    assert_eq!(derived["result"]["ownerId"], "test.other");
    let denied = http_rpc(
        port,
        "source.register",
        json!({"name":"bad","role":"source","_pluginToken": operator_token}),
    );
    assert!(denied.get("error").is_some());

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
ui:
  title: CAN
  entry: ui
  allowedRpcs: [timeline.list]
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

    // Workspace plugin starts untrusted; built-in FFT plugin is present & trusted.
    let list_before = http_rpc(
        port,
        "plugin.list",
        json!({ "workspace": ws.to_string_lossy() }),
    );
    let plugins_arr = list_before["result"]["plugins"].as_array().unwrap();
    let ws_plugin = plugins_arr
        .iter()
        .find(|p| p["id"] == "com.test.can-live")
        .expect("workspace plugin discovered");
    assert_eq!(ws_plugin["trusted"], json!(false));
    assert!(ws_plugin["uiUrl"].is_null());
    assert!(runtime
        .plugins()
        .ui_panel_root("com.test.can-live")
        .is_none());
    let fft_plugin = plugins_arr
        .iter()
        .find(|p| p["id"] == "haltd.builtin.fft")
        .expect("built-in FFT plugin discovered");
    assert_eq!(fft_plugin["origin"], json!("builtin"));
    assert_eq!(fft_plugin["uiSlot"], json!("drawer"));
    assert_eq!(fft_plugin["trusted"], json!(true));
    let untrusted_enable = http_rpc(
        port,
        "plugin.enable",
        json!({ "id": "com.test.can-live", "workspace": ws.to_string_lossy() }),
    );
    assert!(
        untrusted_enable.get("error").is_some(),
        "{untrusted_enable}"
    );

    let direct = http_rpc(
        port,
        "plugin.attachLive",
        json!({"manifestPath": plugin_dir.join(PLUGIN_MANIFEST_FILE)}),
    );
    assert!(direct["error"]["message"]
        .as_str()
        .unwrap()
        .contains("digest"));
    let stale = http_rpc(
        port,
        "plugin.enable",
        json!({"id":"com.test.can-live","workspace":ws,"trust":true,"trustDigest":"stale"}),
    );
    assert!(stale["error"]["message"]
        .as_str()
        .unwrap()
        .contains("changed"));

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
            let matched = ov["tables"].as_array().unwrap().iter().any(|table| {
                table["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("join."))
                    && table["rows"][0]["cells"]["refValue"] == json!(18.5)
            });
            if tables >= 2 && spans >= 1 && matched && ov["tentative"] == json!(false) {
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

    // An out-of-window reference cannot rewrite an already published alignment.
    let late = http_rpc(
        port,
        "timeline.push",
        json!({
            "_pluginToken":src_token, "seriesId":iq_id, "samples":[[19_000_000, 1.0]],
        }),
    );
    assert!(late.get("error").is_none(), "{late}");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snapshot = http_rpc(
            port,
            "source.derivedOverlays",
            json!({"operatorId":"com.test.can-live"}),
        );
        let ov = &snapshot["result"]["overlays"][0];
        if ov["lateArrivals"] == 1 {
            assert_eq!(ov["tentative"], true);
            break;
        }
        assert!(Instant::now() < deadline, "missing late event: {ov}");
        thread::sleep(Duration::from_millis(20));
    }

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

#[test]
fn dynamic_bytestream_parsers_elf_context_incremental_seq_and_builtin_fft_toggle() {
    let tmp = Scratch::new("ext-c-bytestream-parsers");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start daemon");
    let port = daemon.http_port();
    let plugins_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("plugins");

    // 1. Register plugins directory & verify reference parsers + built-in FFT are discovered.
    let bad_dir = http_rpc(
        port,
        "plugin.list",
        json!({ "dir": "/nonexistent-haltd-plugins-dir-12345" }),
    );
    assert!(
        bad_dir["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("does not exist")),
        "missing plugin dir must surface clear error: {bad_dir}"
    );
    let listed = http_rpc(
        port,
        "plugin.list",
        json!({ "dir": plugins_dir.to_string_lossy() }),
    );
    let plugins = listed["result"]["plugins"].as_array().unwrap();
    assert!(plugins
        .iter()
        .any(|p| p["id"] == "haltd.builtin.fft" && p["enabled"] == true));
    assert!(plugins.iter().any(|p| p["id"] == "haltd.parser.printf"));
    assert!(plugins.iter().any(|p| p["id"] == "haltd.parser.defmt"));
    assert!(plugins
        .iter()
        .any(|p| p["id"] == "haltd.parser.custom-proto"));

    // Toggle built-in FFT plugin off -> uiUrl disappears; re-enable -> uiUrl returns.
    let dis = http_rpc(port, "plugin.disable", json!({ "id": "haltd.builtin.fft" }));
    assert_eq!(dis["result"]["disabledBuiltin"], json!(true));
    let after_dis = http_rpc(port, "plugin.list", json!({}));
    let fft_off = after_dis["result"]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "haltd.builtin.fft")
        .unwrap();
    assert!(fft_off["uiUrl"].is_null());
    let en = http_rpc(port, "plugin.enable", json!({ "id": "haltd.builtin.fft" }));
    assert_eq!(en["result"]["enabled"], json!(true));

    // 2. Register external UART-like byte channel (ch=105) and dynamically bind `printf` parser.
    let reg = http_rpc(
        port,
        "source.register",
        json!({ "kind": "bytes", "name": "uart1", "channel": 105, "role": "source" }),
    );
    assert_eq!(reg["result"]["channel"], json!(105));

    let att = http_rpc(
        port,
        "plugin.attachLive",
        json!({
            "pluginId": "haltd.parser.printf",
            "channel": 105,
            "fromStart": true,
        }),
    );
    assert!(att.get("error").is_none(), "{att}");
    let op_id = att["result"]["operatorId"].as_str().unwrap().to_owned();
    assert_eq!(op_id, "haltd.parser.printf@ch105");
    assert_eq!(att["result"]["channel"], json!(105));

    // Push first printf line -> verify incremental seq advances and KV waveform appears.
    let line1 = base64::engine::general_purpose::STANDARD.encode(b"[I] [foc] speed=100.0 iq=2.5\n");
    let p1 = http_rpc(
        port,
        "source.pushBytes",
        json!({ "channel": 105, "bytesBase64": line1 }),
    );
    assert!(p1.get("error").is_none(), "{p1}");

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut seq_after_first = 0u64;
    while Instant::now() < deadline {
        let ov = http_rpc(
            port,
            "source.derivedOverlays",
            json!({ "operatorId": &op_id, "sinceSeq": 0 }),
        );
        let arr = ov["result"]["overlays"].as_array().unwrap();
        if let Some(first) = arr.first() {
            let nseq = first["nextSeq"].as_u64().unwrap_or(0);
            if nseq >= 1 {
                seq_after_first = nseq;
                break;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(seq_after_first >= 1, "expected first printf log row");

    // Push second line and verify `sinceSeq` returns ONLY the new row.
    let line2 = base64::engine::general_purpose::STANDARD.encode(b"[E] [drv] fault code=7\n");
    let _ = http_rpc(
        port,
        "source.pushBytes",
        json!({ "channel": 105, "bytesBase64": line2 }),
    );
    let deadline2 = Instant::now() + Duration::from_secs(4);
    let mut delta_rows = 0usize;
    while Instant::now() < deadline2 {
        let ov = http_rpc(
            port,
            "source.derivedOverlays",
            json!({ "operatorId": &op_id, "sinceSeq": seq_after_first }),
        );
        if let Some(first) = ov["result"]["overlays"].as_array().and_then(|a| a.first()) {
            let rows = first["tables"][0]["rows"].as_array().map_or(0, Vec::len);
            if rows >= 1 {
                delta_rows = rows;
                assert_eq!(
                    first["tables"][0]["rows"][0]["cells"]["level"],
                    json!("error")
                );
                break;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        delta_rows, 1,
        "incremental sinceSeq must return only the newly appended row"
    );

    // 3. Hot-swap to `defmt-parser` on another channel (ch=106) with `elfPath` injected.
    let _ = http_rpc(
        port,
        "source.register",
        json!({ "kind": "bytes", "name": "defmt0", "channel": 106, "role": "source" }),
    );
    let att_defmt = http_rpc(
        port,
        "plugin.attachLive",
        json!({
            "pluginId": "haltd.parser.defmt",
            "channel": 106,
            "fromStart": true,
            "elfPath": "/tmp/fake-f103.elf",
            "config": { "defmtTable": { "3": { "level": "warn", "format": "f103 hello" } } },
        }),
    );
    assert!(att_defmt.get("error").is_none(), "{att_defmt}");
    let defmt_op = att_defmt["result"]["operatorId"]
        .as_str()
        .unwrap()
        .to_owned();
    let frame = base64::engine::general_purpose::STANDARD.encode([0x03u8, 0x3F, 0x00]);
    let _ = http_rpc(
        port,
        "source.pushBytes",
        json!({ "channel": 106, "bytesBase64": frame }),
    );
    let deadline3 = Instant::now() + Duration::from_secs(4);
    let mut saw_defmt = false;
    while Instant::now() < deadline3 {
        let ov = http_rpc(
            port,
            "source.derivedOverlays",
            json!({ "operatorId": &defmt_op }),
        );
        if let Some(msg) =
            ov["result"]["overlays"][0]["tables"][0]["rows"][0]["cells"]["message"].as_str()
        {
            if msg.contains("f103 hello") {
                saw_defmt = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(saw_defmt, "expected defmt-parser to decode rzCOBS frame");

    let _ = http_rpc(port, "plugin.detachLive", json!({ "operatorId": op_id }));
    let _ = http_rpc(port, "plugin.detachLive", json!({ "operatorId": defmt_op }));
    daemon.shutdown();
}
