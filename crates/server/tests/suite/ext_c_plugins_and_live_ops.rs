//! Integration tests for Phase C: unified `haltd-plugin.yaml` discovery & workspace trust pin,
//! per-plugin token permission gate, live + offline Python CAN operator isomorphism with 2-stage
//! AsOf alignment, and hostile live operator isolation.

use crate::p0_05_common;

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
        contract: None,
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

fn http_get_status(http_port: u16, path: &str) -> u16 {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, http_port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let req =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{http_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write get");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read get");
    let line = String::from_utf8_lossy(&raw)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    line.split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0)
}

#[test]
fn workspace_ui_trust_server_rpc_gate_and_replay_rejection() {
    let tmp = Scratch::new("ext-c-ui-trust-gate");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();

    let ws = tmp.path().join("workspace");
    let ui_plugin = ws.join(".haltd/plugins/ui-panel");
    fs::create_dir_all(ui_plugin.join("ui")).unwrap();
    fs::write(ui_plugin.join("ui/index.html"), "<html>panel</html>").unwrap();
    fs::write(ui_plugin.join("ui/app.js"), "console.log('v1');\n").unwrap();
    fs::write(
        ui_plugin.join(PLUGIN_MANIFEST_FILE),
        r#"schemaVersion: 1
id: com.test.ws-ui
name: Workspace UI
version: 0.1.0
role: pack
permissions: []
ui:
  title: WS UI
  entry: ui
  allowedRpcs: [timeline.list, control.request]
"#,
    )
    .unwrap();

    // 1. Untrusted workspace UI is not served and server-side `_uiPluginId` RPC is rejected.
    let list = http_rpc(port, "plugin.list", json!({ "workspace": ws }));
    let entry = list["result"]["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "com.test.ws-ui")
        .unwrap();
    assert_eq!(entry["trusted"], json!(false));
    assert_eq!(entry["uiAllowedRpcs"], json!(["timeline.list"]));
    assert_eq!(
        http_get_status(port, "/plugins/com.test.ws-ui/ui/app.js"),
        404
    );
    let denied_before = http_rpc(
        port,
        "timeline.list",
        json!({ "_uiPluginId": "com.test.ws-ui" }),
    );
    assert!(denied_before.get("error").is_some(), "{denied_before}");

    // 2. Enabling with trust immediately populates UI serving & server-side read-only RPC gate.
    let digest = entry["trustDigest"].as_str().unwrap().to_owned();
    let en = http_rpc(
        port,
        "plugin.enable",
        json!({
            "id": "com.test.ws-ui",
            "workspace": ws,
            "trust": true,
            "trustDigest": digest,
        }),
    );
    assert!(en.get("error").is_none(), "{en}");
    assert_eq!(
        http_get_status(port, "/plugins/com.test.ws-ui/ui/app.js"),
        200
    );

    // Allowed read-only RPC succeeds; undeclared read-only & write RPCs fail server-side.
    let ok_rpc = http_rpc(
        port,
        "timeline.list",
        json!({ "_uiPluginId": "com.test.ws-ui" }),
    );
    assert!(ok_rpc.get("error").is_none(), "{ok_rpc}");
    let denied_undeclared = http_rpc(
        port,
        "source.list",
        json!({ "_uiPluginId": "com.test.ws-ui" }),
    );
    assert!(
        denied_undeclared.get("error").is_some(),
        "{denied_undeclared}"
    );
    let denied_write = http_rpc(
        port,
        "control.request",
        json!({ "_uiPluginId": "com.test.ws-ui", "intent": "halt" }),
    );
    assert!(denied_write.get("error").is_some(), "{denied_write}");

    // 3. Tampering with a sibling UI JS asset invalidates the pinned digest immediately.
    fs::write(ui_plugin.join("ui/app.js"), "console.log('tampered');\n").unwrap();
    assert_eq!(
        http_get_status(port, "/plugins/com.test.ws-ui/ui/app.js"),
        404
    );
    let denied_tampered = http_rpc(
        port,
        "timeline.list",
        json!({ "_uiPluginId": "com.test.ws-ui" }),
    );
    assert!(denied_tampered.get("error").is_some(), "{denied_tampered}");

    // 4. Replay (`analyze.operator`) rejects untrusted workspace operators via both `pluginId`
    //    and direct `manifestPath` (even when located outside `.haltd/plugins` inside workspace).
    let run_root = tmp.path().join("runs");
    let started = http_rpc(port, "run.start", json!({ "dir": run_root }));
    let run_dir = started["result"]["dir"].as_str().unwrap().to_owned();
    let _ = http_rpc(port, "run.stop", json!({}));

    let direct_dir = ws.join("scripts/untrusted-op");
    fs::create_dir_all(&direct_dir).unwrap();
    fs::write(direct_dir.join("op.py"), "print('{\"type\":\"done\"}')\n").unwrap();
    let direct_manifest = direct_dir.join(PLUGIN_MANIFEST_FILE);
    fs::write(
        &direct_manifest,
        r#"schemaVersion: 1
id: com.test.ws-replay-direct
name: Direct Replay Op
version: 0.1.0
role: operator
entry: op.py
permissions: [read]
"#,
    )
    .unwrap();
    let replay_direct = http_rpc(
        port,
        "analyze.operator",
        json!({
            "runDir": run_dir,
            "workspace": ws,
            "manifestPath": direct_manifest,
        }),
    );
    assert!(
        replay_direct["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("digest")),
        "{replay_direct}"
    );

    let ws_op_dir = ws.join(".haltd/plugins/untrusted-replay");
    fs::create_dir_all(&ws_op_dir).unwrap();
    fs::write(ws_op_dir.join("op.py"), "print('{\"type\":\"done\"}')\n").unwrap();
    fs::write(
        ws_op_dir.join(PLUGIN_MANIFEST_FILE),
        r#"schemaVersion: 1
id: com.test.ws-replay-id
name: WS Replay Op
version: 0.1.0
role: operator
entry: op.py
permissions: [read]
"#,
    )
    .unwrap();
    let replay_id = http_rpc(
        port,
        "analyze.operator",
        json!({
            "runDir": run_dir,
            "workspace": ws,
            "pluginId": "com.test.ws-replay-id",
        }),
    );
    assert!(
        replay_id["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("untrusted")),
        "{replay_id}"
    );

    daemon.shutdown();
}

#[test]
fn supervised_tool_exit_only_cleans_its_own_transaction_and_rotates_grants() {
    use haltd_session::broker::{ControlBroker, RamRange, ReadBudget, TargetIdentity};
    use probe_api::actor::{Priority, ProbeActor};
    use probe_mock::MockProbe;
    use server::runtime::ProbeHandleExecutor;

    let tmp = Scratch::new("ext-c-tool-ownership");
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

    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let broker = Arc::new(
        ControlBroker::new(
            TargetIdentity::new("STM32F103C8", "fw-blake3-f103"),
            vec![RamRange::new(0x2000_0000, 20 * 1024)],
            ReadBudget::default(),
        )
        .unwrap(),
    );
    let runtime = V2Runtime::with_hardware(
        profile,
        broker,
        Arc::new(ProbeHandleExecutor::new(handle, None)),
    );
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();

    // Claim controller so we can approve Tool A's transaction via HTTP RPC.
    let claimed = http_rpc(
        port,
        "control.claim",
        json!({ "_clientId": "owner-cli", "_clientRole": "cli" }),
    );
    assert_eq!(
        claimed["result"]["outcome"]["kind"],
        json!("control_claimed"),
        "{claimed}"
    );

    let plugins_root = tmp.path().join("tools");
    let tool_a_dir = plugins_root.join("tool-a");
    let tool_b_dir = plugins_root.join("tool-b");
    fs::create_dir_all(&tool_a_dir).unwrap();
    fs::create_dir_all(&tool_b_dir).unwrap();

    let token_log = tmp.path().join("tool-a-tokens.txt");
    let tool_a_py = format!(
        r#"import json, os, time, urllib.request
url = os.environ["HALTD_DAEMON_URL"] + "/api/rpc"
tok = os.environ["HALTD_PLUGIN_TOKEN"]
with open({:?}, "a", encoding="utf-8") as f:
    f.write(tok + "\n")
req = urllib.request.Request(
    url,
    data=json.dumps({{
        "jsonrpc": "2.0", "id": 1, "method": "tool.request",
        "params": {{
            "_pluginToken": tok,
            "toolId": "official.safe_param_sweep",
            "symbol": "g_kp",
            "typeName": "f32",
            "placeKind": "fixed_plain_ram",
            "addr": "0x20000100",
            "sizeBytes": 4,
            "minValue": 0.0,
            "maxValue": 10.0,
            "maxSteps": 3,
            "ttlNs": 30000000000,
            "reason": "tool A sweep",
        }},
    }}).encode(),
    headers={{"Content-Type": "application/json"}},
)
urllib.request.urlopen(req, timeout=3).read()
while True:
    time.sleep(0.05)
"#,
        token_log.to_string_lossy()
    );
    fs::write(tool_a_dir.join("tool_a.py"), tool_a_py).unwrap();
    fs::write(
        tool_a_dir.join(PLUGIN_MANIFEST_FILE),
        r#"schemaVersion: 1
id: com.test.tool-a
name: Tool A
version: 0.1.0
role: tool
entry: tool_a.py
permissions: [read, lease]
"#,
    )
    .unwrap();

    // Tool B exits immediately (simulating unrelated tool exit/crash).
    fs::write(tool_b_dir.join("tool_b.py"), "import sys; sys.exit(1)\n").unwrap();
    fs::write(
        tool_b_dir.join(PLUGIN_MANIFEST_FILE),
        r#"schemaVersion: 1
id: com.test.tool-b
name: Tool B
version: 0.1.0
role: tool
entry: tool_b.py
permissions: [read, lease]
"#,
    )
    .unwrap();

    let _ = http_rpc(port, "plugin.list", json!({ "dir": plugins_root }));
    let daemon_url = format!("http://127.0.0.1:{port}");
    let en_a = http_rpc(
        port,
        "plugin.enable",
        json!({ "id": "com.test.tool-a", "daemonUrl": daemon_url }),
    );
    assert!(en_a.get("error").is_none(), "{en_a}");

    // Wait for Tool A's pending approval to arrive, then approve it.
    let deadline = Instant::now() + Duration::from_secs(3);
    let approval_id = loop {
        let st = http_rpc(port, "broker.status", json!({}));
        if let Some(id) = st["result"]["pendingToolApprovals"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|p| p["approvalId"].as_u64())
        {
            break id;
        }
        assert!(
            Instant::now() < deadline,
            "tool A approval never arrived: {st}"
        );
        thread::sleep(Duration::from_millis(20));
    };
    let approved = http_rpc(
        port,
        "tool.decide",
        json!({
            "_clientId": "owner-cli",
            "_clientRole": "cli",
            "approvalId": approval_id,
            "approve": true,
        }),
    );
    assert_eq!(
        approved["result"]["outcome"]["kind"],
        json!("transaction_started"),
        "{approved}"
    );
    let op_seq = approved["result"]["outcome"]["opSequence"]
        .as_u64()
        .unwrap();

    // Start Tool B (which crashes & exhausts restarts) and verify Tool A's active transaction stays intact!
    let en_b = http_rpc(
        port,
        "plugin.enable",
        json!({ "id": "com.test.tool-b", "daemonUrl": daemon_url }),
    );
    assert!(en_b.get("error").is_none(), "{en_b}");
    let b_deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let st = http_rpc(port, "plugin.status", json!({}));
        let b_crashed = st["result"]["plugins"]
            .as_array()
            .and_then(|a| a.iter().find(|p| p["id"] == "com.test.tool-b"))
            .is_some_and(|p| p["runState"]["state"] == "crashed");
        if b_crashed {
            break;
        }
        assert!(
            Instant::now() < b_deadline,
            "tool B did not reach crashed state: {st}"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let st_after_b = http_rpc(port, "broker.status", json!({}));
    assert_eq!(
        st_after_b["result"]["phase"],
        json!("tool_transaction"),
        "unrelated Tool B exit must NEVER disrupt Tool A's transaction: {st_after_b}"
    );

    // Execute one mutation using Tool A's active token, then stop Tool A -> must latch recovery_required!
    let first_token = fs::read_to_string(&token_log)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let stepped = http_rpc(
        port,
        "tool.step",
        json!({
            "_pluginToken": first_token,
            "opSequence": op_seq,
            "value": 2.5,
            "reason": "step 1",
        }),
    );
    assert_eq!(
        stepped["result"]["outcome"]["kind"],
        json!("step_committed"),
        "{stepped}"
    );

    let dis_a = http_rpc(port, "plugin.disable", json!({ "id": "com.test.tool-a" }));
    assert_eq!(dis_a["result"]["stoppedProcess"], json!(true));
    let st_after_a = http_rpc(port, "broker.status", json!({}));
    assert_eq!(
        st_after_a["result"]["phase"],
        json!("recovery_required"),
        "stopping owning Tool A after mutation must latch recovery_required: {st_after_a}"
    );
    assert!(
        runtime
            .plugins()
            .authorize_rpc(&first_token, "tool.request")
            .is_err(),
        "stopped tool token must be revoked"
    );

    // Re-enabling Tool A mints a fresh token different from the previous run.
    let en_a2 = http_rpc(
        port,
        "plugin.enable",
        json!({ "id": "com.test.tool-a", "daemonUrl": daemon_url }),
    );
    assert!(en_a2.get("error").is_none(), "{en_a2}");
    let tok_deadline = Instant::now() + Duration::from_secs(3);
    let second_token = loop {
        let lines: Vec<String> = fs::read_to_string(&token_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        if lines.len() >= 2 {
            break lines[1].clone();
        }
        assert!(
            Instant::now() < tok_deadline,
            "tool A restart did not write second token"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_ne!(first_token, second_token);
    let _ = http_rpc(port, "plugin.disable", json!({ "id": "com.test.tool-a" }));
    let st_final = http_rpc(port, "broker.status", json!({}));
    assert_eq!(
        st_final["result"]["pendingToolApprovals"]
            .as_array()
            .map(Vec::len),
        Some(0),
        "stopping Tool A must remove any pending approval: {st_final}"
    );

    daemon.shutdown();
}

#[test]
fn live_and_replay_can_operator_produce_matching_results_on_same_run() {
    use haltd_operator::{
        run_static_pipeline, PipelineAlignMode, SidecarCache, StaticPipelineConfig,
    };
    use haltd_run::OpenedRun;

    let tmp = Scratch::new("ext-c-live-vs-replay");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();

    // Register external reference signal (`TargetSynced` + unit `"A"`) and CAN byte stream.
    let iq_reg = http_rpc(
        port,
        "source.register",
        json!({
            "name": "iq",
            "role": "source",
            "sourceGroup": "sim",
            "unit": "A",
            "timeQuality": { "kind": "targetSynced", "estimated_error_ns": 20000 },
        }),
    );
    let iq_id = iq_reg["result"]["seriesId"].as_u64().unwrap() as u32;
    let can_reg = http_rpc(
        port,
        "source.register",
        json!({ "kind": "bytes", "name": "can0", "role": "source", "channel": 21 }),
    );
    assert!(can_reg.get("error").is_none(), "{can_reg}");

    // Start active live recording so both raw streams land in one immutable HLREC v3 Run.
    let run_root = tmp.path().join("runs");
    let started = http_rpc(
        port,
        "run.start",
        json!({ "dir": run_root, "attachLive": true }),
    );
    let run_dir = PathBuf::from(started["result"]["dir"].as_str().unwrap());

    // Attach live Python CAN decoder + 2-stage watermark alignment.
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let sdk_can_py = repo_root.join("sdk/python/examples/can_decoder.py");
    let op_dir = tmp.path().join("can-op");
    fs::create_dir_all(&op_dir).unwrap();
    let manifest_path = op_dir.join(PLUGIN_MANIFEST_FILE);
    fs::write(
        &manifest_path,
        format!(
            r#"schemaVersion: 1
id: com.test.can-parity
name: CAN Parity
version: 0.1.0
role: operator
archs: [any]
entry: {}
permissions: [read, subscribe, pushDerived]
inputs:
  - kind: rawRtt
    channel: 21
outputs:
  - id: can.torque_nm
    kind: waveform
    unit: Nm
"#,
            sdk_can_py.display()
        ),
    )
    .unwrap();
    let attached = http_rpc(
        port,
        "plugin.attachLive",
        json!({
            "manifestPath": manifest_path,
            "fromStart": true,
            "config": { "channel": 21 },
            "alignSignal": "sim.iq",
            "decodedWaveform": "can.torque_nm",
            "toleranceNs": 5_000_000,
            "watermarkNs": 20_000_000,
            "threshold": 15.0,
        }),
    );
    assert!(attached.get("error").is_none(), "{attached}");

    // Push identical stream in chronological order within the 20 ms event-time watermark
    // (including an explicit Missing sample and an over-threshold spike). Pushing 40 ms
    // of `sim.iq` before 11 ms CAN bytes would exceed the 20 ms watermark if polled between RPCs.
    let push_iq_early = http_rpc(
        port,
        "timeline.push",
        json!({
            "seriesId": iq_id,
            "timeMode": "relative",
            "samples": [
                [10_000_000, 4.0],
                [20_000_000, 18.5],
            ],
        }),
    );
    assert!(push_iq_early.get("error").is_none(), "{push_iq_early}");
    let frame1 = encode_can_frame(0x201, &250i16.to_le_bytes()); // 2.50 Nm @ 11ms (ref=4.0)
    let frame2 = encode_can_frame(0x201, &350i16.to_le_bytes()); // 3.50 Nm @ 21ms (ref=18.5 -> anomaly)
    for (t_ns, bytes) in [(11_000_000i64, frame1), (21_000_000i64, frame2)] {
        let p = http_rpc(
            port,
            "source.pushBytes",
            json!({
                "channel": 21,
                "bytes": bytes,
                "timeMode": "relative",
                "hostCaptureNs": t_ns,
            }),
        );
        assert!(p.get("error").is_none(), "{p}");
    }
    let push_iq_tail = http_rpc(
        port,
        "timeline.push",
        json!({
            "seriesId": iq_id,
            "timeMode": "relative",
            "samples": [
                [30_000_000, null],
                [40_000_000, 6.0],
            ],
        }),
    );
    assert!(push_iq_tail.get("error").is_none(), "{push_iq_tail}");

    // Wait for live 2-stage join to release both decoded rows & anomaly span cleanly (non-tentative).
    let deadline = Instant::now() + Duration::from_secs(4);
    let live_ov = loop {
        let snap = http_rpc(
            port,
            "source.derivedOverlays",
            json!({ "operatorId": "com.test.can-parity" }),
        );
        if let Some(ov) = snap["result"]["overlays"]
            .as_array()
            .and_then(|a| a.first())
        {
            let join_rows = ov["tables"]
                .as_array()
                .and_then(|ts| {
                    ts.iter()
                        .find(|t| t["id"].as_str().is_some_and(|id| id.starts_with("join.")))
                })
                .and_then(|t| t["rows"].as_array())
                .map_or(0, Vec::len);
            if join_rows == 2 {
                break ov.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "live join did not emit 2 rows: {snap}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(live_ov["tentative"], json!(false));

    // Seal the Run and replay the exact same Python operator & static 2-stage pipeline offline.
    let stopped = http_rpc(port, "run.stop", json!({}));
    assert!(stopped.get("error").is_none(), "{stopped}");

    let builtin = http_rpc(
        port,
        "analyze.operator",
        json!({
            "runDir": run_dir, "builtin": "can_frame_decoder", "channel": 21, "config": {"channel": 2}
        }),
    );
    assert_eq!(
        builtin["result"]["derived"]["waveforms"][0]["points"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "{builtin}"
    );

    let opened = OpenedRun::open(&run_dir).unwrap();
    let op_manifest = PluginManifest::load(&manifest_path)
        .unwrap()
        .to_operator_manifest()
        .unwrap();
    let cache = SidecarCache::new(tmp.path().join("sidecar"));
    let replay = run_static_pipeline(
        &opened,
        &StaticPipelineConfig {
            decoder_manifest: &op_manifest,
            decoder_manifest_dir: Some(&op_dir),
            decoder_config: json!({ "channel": 21 }),
            decoded_waveform_id: "can.torque_nm".into(),
            reference_signal: "sim.iq".into(),
            align_mode: PipelineAlignMode::BackwardAsOf,
            tolerance_ns: 5_000_000,
            anomaly_ref_threshold: 15.0,
            extract: haltd_operator::ExtractOptions::default(),
            limits: haltd_operator::ExecutionLimits::default(),
            cache: Some(&cache),
        },
    )
    .unwrap();

    // Compare Live vs Replay: decoded torque values, joined reference values, and anomaly span!
    let live_join_rows = live_ov["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"].as_str().is_some_and(|id| id.starts_with("join.")))
        .unwrap()["rows"]
        .as_array()
        .unwrap();
    let live_pairs: Vec<(f64, f64)> = live_join_rows
        .iter()
        .map(|r| {
            (
                r["cells"]["decodedValue"].as_f64().unwrap(),
                r["cells"]["refValue"].as_f64().unwrap(),
            )
        })
        .collect();
    let replay_decoded = replay
        .decoder_exec
        .output
        .waveforms
        .iter()
        .find(|w| w.id == "can.torque_nm")
        .unwrap();
    let replay_aligned = replay
        .output
        .waveforms
        .iter()
        .find(|w| w.id.starts_with("aligned."))
        .unwrap();
    let replay_pairs: Vec<(f64, f64)> = replay_decoded
        .points
        .iter()
        .zip(&replay_aligned.points)
        .map(|(d, a)| (d.value.unwrap(), a.value.unwrap()))
        .collect();
    assert_eq!(live_pairs, vec![(2.5, 4.0), (3.5, 18.5)]);
    assert_eq!(live_pairs, replay_pairs);

    let live_spans = live_ov["spans"].as_array().unwrap();
    assert_eq!(live_spans.len(), replay.output.spans.len());
    assert_eq!(live_spans.len(), 1);
    assert_eq!(
        live_spans[0]["startNs"].as_i64().unwrap(),
        replay.output.spans[0].start_ns
    );

    let _ = http_rpc(
        port,
        "plugin.detachLive",
        json!({ "operatorId": "com.test.can-parity" }),
    );
    daemon.shutdown();
}

#[test]
fn plugin_heartbeat_tracks_liveness_and_restarts_hung_plugin() {
    let tmp = Scratch::new("ext-c-heartbeat");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, Arc::clone(&runtime)).expect("start");
    let port = daemon.http_port();
    let daemon_url = format!("http://127.0.0.1:{port}");

    let plugins_root = tmp.path().join("hb-plugins");
    let healthy_dir = plugins_root.join("healthy");
    let hung_dir = plugins_root.join("hung");
    fs::create_dir_all(&healthy_dir).unwrap();
    fs::create_dir_all(&hung_dir).unwrap();

    // Healthy push-only source emits explicit `plugin.heartbeat` RPCs.
    fs::write(
        healthy_dir.join("healthy.py"),
        r#"import json, os, time, urllib.request
url = os.environ["HALTD_DAEMON_URL"] + "/api/rpc"
tok = os.environ["HALTD_PLUGIN_TOKEN"]
while True:
    req = urllib.request.Request(
        url,
        data=json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": "plugin.heartbeat",
            "params": {"_pluginToken": tok, "timeoutMs": 2000},
        }).encode(),
        headers={"Content-Type": "application/json"},
    )
    urllib.request.urlopen(req, timeout=2).read()
    time.sleep(0.05)
"#,
    )
    .unwrap();
    fs::write(
        healthy_dir.join(PLUGIN_MANIFEST_FILE),
        r#"schemaVersion: 1
id: com.test.hb-healthy
name: Healthy Heartbeat Source
version: 0.1.0
role: source
entry: healthy.py
permissions: [push]
"#,
    )
    .unwrap();

    // Hung source never emits heartbeats or RPCs; watchdog kills and restarts it.
    fs::write(hung_dir.join("hung.py"), "import time; time.sleep(30)\n").unwrap();
    fs::write(
        hung_dir.join(PLUGIN_MANIFEST_FILE),
        r#"schemaVersion: 1
id: com.test.hb-hung
name: Hung Source
version: 0.1.0
role: source
entry: hung.py
permissions: [push]
"#,
    )
    .unwrap();

    let _ = http_rpc(port, "plugin.list", json!({ "dir": plugins_root }));
    let en_ok = http_rpc(
        port,
        "plugin.enable",
        json!({ "id": "com.test.hb-healthy", "daemonUrl": daemon_url }),
    );
    assert!(en_ok.get("error").is_none(), "{en_ok}");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let st = http_rpc(port, "plugin.status", json!({}));
        let entry = st["result"]["plugins"]
            .as_array()
            .and_then(|a| a.iter().find(|p| p["id"] == "com.test.hb-healthy"))
            .unwrap();
        if entry["heartbeatCount"].as_u64().unwrap_or(0) >= 2 {
            assert!(entry["lastHeartbeatAgeMs"].as_u64().is_some());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "healthy heartbeat not observed: {st}"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let en_hung = http_rpc(
        port,
        "plugin.enable",
        json!({
            "id": "com.test.hb-hung",
            "daemonUrl": daemon_url,
            "config": { "heartbeatTimeoutMs": "150" },
        }),
    );
    assert!(en_hung.get("error").is_none(), "{en_hung}");

    let hung_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let st = http_rpc(port, "plugin.status", json!({}));
        let entry = st["result"]["plugins"]
            .as_array()
            .and_then(|a| a.iter().find(|p| p["id"] == "com.test.hb-hung"))
            .unwrap();
        if entry["runState"]["state"] == "crashed"
            && entry["runState"]["lastError"]
                .as_str()
                .is_some_and(|e| e.contains("heartbeat timeout"))
        {
            break;
        }
        assert!(
            Instant::now() < hung_deadline,
            "hung plugin not killed by heartbeat watchdog: {st}"
        );
        thread::sleep(Duration::from_millis(30));
    }

    let _ = http_rpc(
        port,
        "plugin.disable",
        json!({ "id": "com.test.hb-healthy" }),
    );
    let _ = http_rpc(port, "plugin.disable", json!({ "id": "com.test.hb-hung" }));
    daemon.shutdown();
}

#[test]
fn builtin_channel_override_reaches_decoder() {
    let tmp = Scratch::new("builtin-channel");
    let profile = LaunchProfile::for_cache_root(&tmp.path().join("cache"));
    let runtime = V2Runtime::default_for_profile(profile, None).unwrap();
    let daemon = start_embedded_daemon(0, 0, runtime).unwrap();
    let port = daemon.http_port();
    for (method, params) in [
        (
            "source.register",
            json!({"kind":"bytes","name":"can0","channel":21}),
        ),
        (
            "plugin.attachLive",
            json!({"builtin":"can_frame_decoder","channel":21,"fromStart":true}),
        ),
        (
            "source.pushBytes",
            json!({"channel":21,"bytes":encode_can_frame(0x201, &350i16.to_le_bytes()),"hostCaptureNs":1}),
        ),
    ] {
        let reply = http_rpc(port, method, params);
        assert!(reply.get("error").is_none(), "{method} {reply}");
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let listed = http_rpc(port, "timeline.list", json!({}));
        if listed["result"]["series"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| {
                s["name"]
                    .as_str()
                    .is_some_and(|n| n.contains("can.torque_nm"))
                    && s["derived"] == true
            })
        {
            break;
        }
        assert!(Instant::now() < deadline, "{listed}");
        std::thread::sleep(Duration::from_millis(20));
    }
    for method in ["plugin.attachLive", "analyze.operator"] {
        let reply = http_rpc(
            port,
            method,
            json!({"builtin":"can_frame_decoder","runDir":tmp.path(),"channel":4294967296u64}),
        );
        assert!(reply["error"].to_string().contains("channel"), "{reply}");
    }
}
