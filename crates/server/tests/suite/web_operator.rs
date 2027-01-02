//! Standard DAP attach + data-channel operations against the real daemon.
use crate::p0_05_common;
use crate::stepping_common;

use p0_05_common::http_rpc;
use probe_mock::Op;
use serde_json::{json, Value};
use tungstenite::Message;

fn client(port: u16) -> impl FnMut(&str, Value) -> Value {
    let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let (mut ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}/ws"), tcp).unwrap();
    move |method, p| {
        ws.send(Message::text(
            json!({"id":1,"method":method,"params":p}).to_string(),
        ))
        .unwrap();
        loop {
            if let Message::Text(text) = ws.read().unwrap() {
                let msg: Value = serde_json::from_str(&text).unwrap();
                if msg["id"] == 1 {
                    return msg;
                }
            }
        }
    }
}
use stepping_common::Rig;

#[test]
fn paired_operator_is_scoped_to_the_controller_and_firmware() {
    let Some(mut rig) = Rig::with_rtt() else {
        return;
    };
    let port = rig.daemon.http_port();
    let svd = rig.input_image().with_extension("svd");
    std::fs::write(
        &svd,
        r#"<device><name>Mock</name><peripherals><peripheral><name>USART1</name>
    <baseAddress>0x20000100</baseAddress><registers>
    <register><name>CR</name><addressOffset>0</addressOffset><fields>
    <field><name>EN</name><bitOffset>0</bitOffset><bitWidth>1</bitWidth></field></fields></register>
    <register><name>DR</name><addressOffset>4</addressOffset></register>
    </registers></peripheral></peripherals></device>"#,
    )
    .unwrap();
    let mut args =
        json!({"device":"STM32F103C8","elf":rig.input_image(),"svd":svd,"webControl":true});
    rig.ok("attach", args.clone());
    rig.ok("configurationDone", json!({}));
    let output = rig.event("output");
    let key = output["output"]
        .as_str()
        .unwrap()
        .trim()
        .split_once("#operator=")
        .unwrap()
        .1;
    let mut rpc = client(port);
    let mut other = client(port);
    let pair = json!({"key":key});
    assert!(http_rpc(port, "operator.pair", pair.clone())["error"].is_object());
    assert!(other("operator.pair", json!({"key":"invalid"}))["error"].is_object());
    let mut p = rpc("operator.pair", pair.clone())["result"].clone();
    assert!(p["generation"].is_u64());
    assert!(other("operator.pair", pair)["error"].is_object());
    p["symbol"] = json!("g_gain");
    p["value"] = json!(1.5);
    p["peripheral"] = json!("USART1");
    assert!(other("param.tune", p.clone())["error"].is_object());
    for (name, value) in [
        ("generation", json!(0)),
        ("firmwareDigest", json!("bad")),
        ("symbol", json!("0x20000104")),
    ] {
        let mut bad = p.clone();
        bad[name] = value;
        assert!(rpc("param.tune", bad)["error"].is_object());
    }
    assert_eq!(
        rpc("svd.list", p.clone())["result"].clone()["peripherals"][0]["name"],
        "USART1"
    );
    let read = rpc("svd.read", p.clone())["result"].clone();
    assert_eq!(read["registers"][0]["fields"][0]["value"], "0");
    assert_eq!(read["registers"][1]["sideEffects"], true);
    assert_eq!(read["registers"][1]["known"], false);
    rig.ok("continue", json!({"threadId":1}));
    let mut send = p.clone();
    send["source"] = json!("rtt");
    send["channel"] = json!(1);
    send["bytes"] = json!("测试\n".as_bytes());
    assert_eq!(
        rpc("stream.send", send.clone())["result"].clone()["written"],
        7
    );
    send["bytes"] = json!([0, 128, 255]);
    assert_eq!(
        rpc("stream.send", send.clone())["result"].clone()["written"],
        3
    );
    send["source"] = json!("uart");
    assert!(rpc("stream.send", send.clone())["error"].is_object());
    send["source"] = json!("rtt");
    send.as_object_mut().unwrap().remove("bytes");
    send["bytesBase64"] = json!("AP8=");
    assert_eq!(
        rpc("stream.send", send.clone())["result"].clone()["written"],
        2
    );
    send["bytesBase64"] = json!("X".repeat(5464));
    assert!(rpc("stream.send", send)["error"].is_object());
    let before = rig.ops().len();
    let result = rpc("param.tune", p.clone())["result"].clone();
    assert_eq!(result["outcome"]["kind"], "param_confirmed", "{result}");
    assert!(rig.preview.broker().active_grants().is_empty());
    let ops = rig.ops();
    assert!(ops[before..].iter().any(|op| matches!(
        op,
        Op::WriteMem {
            addr: 0x20000104,
            ..
        }
    )));
    assert!(!ops[before..].iter().any(|op| matches!(op, Op::Halt { .. })));
    let mut integer = p.clone();
    integer["symbol"] = json!("g_watch");
    integer["value"] = json!(4660);
    let result = rpc("param.tune", integer)["result"].clone();
    assert_eq!(result["outcome"]["kind"], "param_confirmed", "{result}");
    assert!(rig.ops()[ops.len()..].iter().any(|op| matches!(
        op,
        Op::WriteMem { addr: 0x20000100, data, .. } if data == &0x1234_u32.to_le_bytes()
    )));
    for (expr, path, value, expected) in [
        ("g_mode", json!([]), "Mode::High", "0xf0"),
        (
            "g_wide",
            json!([]),
            "18446744073709551615",
            "0xffffffffffffffff",
        ),
        ("g_flags", json!(["first"]), "5", "0x5"),
    ] {
        let inspect = |path: Value| {
            json!({
                "live":true,"sessionId":p["sessionId"],"generation":p["generation"],
                "firmwareDigest":p["firmwareDigest"],"items":[{"expr":expr,"path":path}],
            })
        };
        let lookup = rig.rpc("symbols.inspect", inspect(path.clone()));
        let node = &lookup["items"][0]["node"];
        assert_eq!(node["writable"], true, "{lookup}");
        let mut edit = p.clone();
        edit["expr"] = json!(expr);
        edit["path"] = path.clone();
        edit["value"] = json!(value);
        edit["address"] = node["address"].clone();
        assert!(other("symbols.write", edit.clone())["error"].is_object());
        let mut moved = edit.clone();
        moved["address"] = json!("0x20000000");
        assert!(rpc("symbols.write", moved)["error"].is_object());
        let written = rpc("symbols.write", edit);
        assert_eq!(written["result"]["written"], true, "{written}");
        std::thread::sleep(std::time::Duration::from_millis(22));
        let readback = rig.rpc("symbols.inspect", inspect(path.clone()));
        assert_eq!(
            readback["items"][0]["node"]["rawHex"], expected,
            "{readback}"
        );
        std::thread::sleep(std::time::Duration::from_millis(22));
    }
    // Resolve a pointee again at commit time. A changed pointer must not edit
    // either its original target or its current destination using the old row.
    for (addr, edit_address, accepted) in [
        (0x2000_1000, "0x20001008", true),
        (0x2000_1200, "0x20001008", false),
    ] {
        use probe_api::{actor::Priority, ProbeBackendExt};
        rig.handle
            .call_blocking(Priority::P0, move |probe| {
                probe.write_u32(0x2000_0108, addr)
            })
            .unwrap()
            .unwrap();
        let mut edit = p.clone();
        edit["expr"] = json!("g_encoder");
        edit["path"] = json!(["counts", "[2]"]);
        edit["address"] = json!(edit_address);
        edit["value"] = json!("42");
        let before = rig.ops().len();
        let result = rpc("symbols.write", edit);
        assert_eq!(
            result["result"]["written"].as_bool(),
            accepted.then_some(true),
            "{result}"
        );
        let writes = rig.ops()[before..]
            .iter()
            .filter(|op| matches!(op, Op::WriteMem { .. }))
            .count();
        assert_eq!(writes, usize::from(accepted));
    }
    p["intent"] = json!("halt");
    let decision = rpc("control.execute", p.clone())["result"].clone();
    assert_eq!(
        decision["outcome"]["kind"], "control_executed",
        "{decision}"
    );
    let status = rpc("debug.status", p.clone());
    assert!(status["result"]["pc"].is_string(), "{status}");
    let mut locals = p.clone();
    let stop = rig.rpc("session.status", json!({}))["stopId"].clone();
    assert!(stop.is_u64());
    locals["stopId"] = stop;
    let scope = rpc("debug.locals", locals.clone());
    assert!(scope["result"]["variablesReference"].is_u64(), "{scope}");
    locals["stopId"] = json!(0);
    assert!(rpc("debug.locals", locals)["error"].is_object());
    let mut step = p.clone();
    step["kind"] = json!("into");
    step["stopId"] = status["result"]["stopId"].clone();
    assert!(other("debug.step", step.clone())["error"].is_object());
    let result = rpc("debug.step", step.clone());
    assert_eq!(result["result"]["accepted"], true, "{result}");
    assert_ne!(result["result"]["stopId"], step["stopId"]);
    assert!(rpc("debug.step", step)["error"].is_object());
    args["webControl"] = json!(false);
    rig.ok("attach", args.clone());
    assert!(rpc("param.tune", p.clone())["error"].is_object());
    let host_key = "A".repeat(64);
    args["webControl"] = json!(host_key);
    rig.ok("attach", args);
    rig.ok("configurationDone", json!({}));
    assert!(rpc("svd.list", p)["error"].is_object());
    for socket in [&mut rpc, &mut other] {
        let binding = socket("operator.pair", json!({"key":host_key}))["result"].clone();
        assert!(socket("svd.list", binding)["result"]["peripherals"].is_array());
    }
}

#[test]
fn decoder_windows_share_elf_and_target_rules_with_dap() {
    let Some(mut rig) = Rig::with_rtt() else {
        return;
    };
    let port = rig.daemon.http_port();
    let key = "a".repeat(64);
    rig.ok(
        "attach",
        json!({"device":"STM32F103C8","elf":rig.input_image(),"webControl":key}),
    );
    rig.ok("configurationDone", json!({}));
    let mut rpc = client(port);
    let mut p = rpc("operator.pair", json!({"key":key}))["result"].clone();
    p["intent"] = json!("halt");
    rpc("control.execute", p.clone());
    let args = json!({"memoryReference":"0x08000000","instructionCount":4,"resolveSymbols":true});
    assert_eq!(rig.request("disassemble", args.clone())["success"], false);
    rig.preview.plugins().add_search_dir(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../optional-plugins"),
    );
    let plugin = json!({"id":"haltd.decoder.thumb"});
    rig.rpc("plugin.enable", plugin.clone());
    let status = rpc("debug.status", p.clone());
    p["stopId"] = status["result"]["stopId"].clone();
    p["source"] = json!("elf");
    p["memoryReference"] = args["memoryReference"].clone();
    p["instructionCount"] = json!(4);
    let elf = rpc("disassembly.window", p.clone());
    assert_eq!(
        elf["result"]["instructions"][0]["address"], "0x08000000",
        "{elf}"
    );
    p["source"] = json!("target");
    let live = rpc("disassembly.window", p.clone());
    assert!(live["result"]["instructions"].is_array(), "{live}");
    assert_ne!(
        live["result"]["instructions"][0]["instructionBytes"],
        elf["result"]["instructions"][0]["instructionBytes"]
    );
    let dap = rig.ok("disassemble", args.clone());
    assert_eq!(dap["instructions"], live["result"]["instructions"]);
    assert_eq!(dap["instructions"].as_array().unwrap().len(), 4);
    let mut offset = args.clone();
    offset["offset"] = json!(4);
    offset["instructionOffset"] = json!(-1);
    let back = rig.ok("disassemble", offset);
    assert_eq!(back["instructions"][0], dap["instructions"][0]);
    let mut snapshot = p.clone();
    snapshot["source"] = json!("snapshot");
    snapshot["stopId"] = Value::Null;
    assert!(rpc("disassembly.window", snapshot.clone())["error"].is_object());
    rig.ok("continue", json!({"threadId":1}));
    let before = rig.ops().len();
    for (field, value) in [
        ("memoryReference", json!("0x20000000")),
        ("memoryReference", json!("0x0800fffe")),
        ("instructionCount", json!(65)),
        ("instructionOffset", json!(-1)),
        ("stopId", json!("1")),
    ] {
        let mut bad = snapshot.clone();
        bad[field] = value;
        assert!(rpc("disassembly.window", bad)["error"].is_object());
    }
    let snap = rpc("disassembly.window", snapshot);
    assert_eq!(
        snap["result"]["instructions"], dap["instructions"],
        "{snap}"
    );
    assert_eq!(snap["result"]["atomic"], false);
    assert!(snap["result"]["snapshotId"].is_string());
    assert!(snap["result"]["capturedNs"].is_string());
    assert!(snap["result"]["durationNs"].is_string());
    let ops = rig.ops();
    let ops = &ops[before..];
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(
                op,
                Op::ReadMem {
                    addr: 0x08000000,
                    len: 16,
                    ..
                }
            ))
            .count(),
        1
    );
    assert!(!ops.iter().any(|op| matches!(
        op,
        Op::Halt { .. }
            | Op::Step { .. }
            | Op::ReadMem {
                addr: 0x0800fffe,
                ..
            }
    )));
    p["memoryReference"] = json!("0xe000ed00");
    assert!(rpc("disassembly.window", p)["error"].is_object());
    rig.rpc("plugin.disable", plugin);
    assert_eq!(rig.request("disassemble", args)["success"], false);
}

#[test]
fn decoder_pin_timeout_and_exit_status_are_enforced() {
    let tmp = p0_05_common::Scratch::new("decoder-pin");
    let path = tmp.path().join("haltd-plugin.yaml");
    std::fs::write(
        &path,
        include_str!("../../../../optional-plugins/thumb/haltd-plugin.yaml"),
    )
    .unwrap();
    let script = tmp.path().join("decode.py");
    std::fs::write(&script, "import time; time.sleep(10)").unwrap();
    let manifest = haltd_operator::PluginManifest::load(&path).unwrap();
    let digest = manifest.trust_digest(&path).unwrap();
    let decode = |pin: &str| manifest.decode(&path, pin, 0, &[0, 0]).err().unwrap();
    assert!(decode(&digest).contains("timed out"));
    std::fs::write(&script,r#"print('{"contract":"disassembly.v1","rows":[{"offset":0,"size":2,"mnemonic":"nop","operands":""}]}')
raise SystemExit(1)"#).unwrap();
    assert!(decode(&digest).contains("changed"));
    assert!(decode(&manifest.trust_digest(&path).unwrap()).contains("unsuccessfully"));
}

#[test]
fn workbench_add_is_scoped_to_one_browser_and_does_not_forward_credentials() {
    let Some(mut rig) = Rig::with_rtt() else {
        return;
    };
    let port = rig.daemon.http_port();
    let root = rig.input_image().parent().unwrap().to_owned();
    let args = json!({"device":"STM32F103C8","elf":rig.input_image(),"workspaceFolder":root,"webControl":true,"workbenchActions":true});
    rig.ok("attach", args.clone());
    rig.ok("configurationDone", json!({}));
    let event = rig.event("output");
    let key = event["output"]
        .as_str()
        .unwrap()
        .trim()
        .split_once("#operator=")
        .unwrap()
        .1;
    let path = root.join(format!(
        "workbench-{}.json",
        rig.preview.profile().http_port
    ));
    assert!(!path.exists());
    let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let (mut ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}/ws"), tcp).unwrap();
    ws.send(Message::text(
        json!({"id":1,"method":"operator.pair","params":{"key":key}}).to_string(),
    ))
    .unwrap();
    let mut next = || loop {
        if let Message::Text(msg) = ws.read().unwrap() {
            break serde_json::from_str::<Value>(&msg).unwrap();
        }
    };
    let binding = next()["result"].clone();
    assert!(binding["generation"].is_u64());
    let info: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(info["workspace"], json!(root));
    let mut p = json!({"expr":"g_gain","view":"watch","ticket":key});
    assert!(http_rpc(port, "workbench.add", p.clone())["error"].is_object());
    p["ticket"] = info["ticket"].clone();
    p["view"] = json!("control.execute");
    assert!(http_rpc(port, "workbench.add", p.clone())["error"].is_object());
    for view in ["watch", "timeline"] {
        p["view"] = json!(view);
        assert_eq!(
            http_rpc(port, "workbench.add", p.clone())["result"]["queued"],
            true
        );
        let msg = next();
        assert_eq!(msg["method"], "workbench.add");
        assert_eq!(
            msg["params"],
            json!({"expr":"g_gain","view":view,"binding":binding})
        );
    }
    rig.ok("attach", args);
    assert!(!path.exists());
    assert!(http_rpc(port, "workbench.add", p)["error"].is_object());
}

#[test]
fn paired_operator_handles_approvals_and_broker_messages_and_dap_commands_are_removed() {
    let Some(mut rig) = Rig::with_rtt() else {
        return;
    };
    let port = rig.daemon.http_port();
    rig.ok(
        "attach",
        json!({"device":"STM32F103C8","elf":rig.input_image(),"webControl":true}),
    );
    rig.ok("configurationDone", json!({}));
    let output = rig.event("output");
    let key = output["output"]
        .as_str()
        .unwrap()
        .trim()
        .split_once("#operator=")
        .unwrap()
        .1;
    let mut rpc = client(port);
    let mut other = client(port);
    let binding = rpc("operator.pair", json!({"key": key}))["result"].clone();

    // Custom DAP approval commands are removed.
    for cmd in [
        "haltd/grantParam",
        "haltd/decideApproval",
        "haltd/toolDecide",
    ] {
        assert_eq!(rig.request(cmd, json!({}))["success"], false, "{cmd}");
    }

    // 1. Control approval over paired WS (unpaired HTTP/WS rejected).
    let ctrl_req = http_rpc(
        port,
        "control.request",
        json!({
            "_clientId": "agent-1",
            "_clientRole": "agent",
            "sessionId": binding["sessionId"],
            "generation": binding["generation"],
            "intent": "halt",
            "ttlNs": 10_000_000_000_u64,
            "reason": "test halt",
        }),
    );
    let approval_id = ctrl_req["result"]["outcome"]["approvalId"]
        .as_u64()
        .unwrap();
    let mut ctrl_p = binding.clone();
    ctrl_p["approvalId"] = json!(approval_id);
    ctrl_p["approve"] = json!(true);
    assert!(http_rpc(port, "approval.decideControl", ctrl_p.clone())["error"].is_object());
    assert!(other("approval.decideControl", ctrl_p.clone())["error"].is_object());
    let decided = rpc("approval.decideControl", ctrl_p)["result"].clone();
    assert_eq!(decided["outcome"]["kind"], "control_executed", "{decided}");

    // 2. Parameter ticket approval over paired WS.
    let param_req = http_rpc(
        port,
        "param.request",
        json!({
            "_clientId": "viewer",
            "sessionId": binding["sessionId"],
            "generation": binding["generation"],
            "firmwareDigest": binding["firmwareDigest"],
            "symbol": "g_gain",
            "value": 0.5,
        }),
    );
    let ticket = param_req["result"]["ticket"].as_u64().unwrap();
    let mut param_p = binding.clone();
    param_p["ticket"] = json!(ticket);
    param_p["approve"] = json!(true);
    param_p["minValue"] = json!(0.0);
    param_p["maxValue"] = json!(2.0);
    param_p["minIntervalNs"] = json!(1_000_000_u64);
    param_p["ttlNs"] = json!(10_000_000_000_u64);
    let granted = rpc("approval.grantParam", param_p)["result"].clone();
    assert_eq!(granted["outcome"]["kind"], "param_granted", "{granted}");

    // 3. Tool denial over paired WS.
    let tool_req = http_rpc(
        port,
        "tool.request",
        json!({
            "_clientId": "tool-1",
            "_clientRole": "cli",
            "toolId": "official.safe_param_sweep",
            "symbol": "g_gain",
            "typeName": "f32",
            "placeKind": "fixed_plain_ram",
            "addr": "0x20000104",
            "sizeBytes": 4,
            "minValue": 0.0,
            "maxValue": 1.0,
            "maxSteps": 3,
            "safeRestoreValue": 0.5,
            "ttlNs": 10_000_000_000_u64,
            "reason": "test tool",
        }),
    );
    assert_eq!(
        tool_req["result"]["outcome"]["kind"], "pending_approval",
        "{tool_req}"
    );
    let tool_id = tool_req["result"]["outcome"]["approvalId"]
        .as_u64()
        .unwrap();
    let mut tool_p = binding.clone();
    tool_p["approvalId"] = json!(tool_id);
    tool_p["approve"] = json!(false);
    tool_p["reason"] = json!("nope");
    let tool_denied = rpc("approval.decideTool", tool_p)["result"].clone();
    assert_eq!(
        tool_denied["outcome"]["code"], "operator_denied",
        "{tool_denied}"
    );

    // 4. broker.messages returns ordered, bounded, non-read entries and honors sinceSeq.
    let all = http_rpc(port, "broker.messages", json!({"limit": 50}))["result"].clone();
    let latest = all["latestSeq"].as_u64().unwrap();
    let messages = all["messages"].as_array().unwrap();
    assert!(messages.len() >= 4, "{all}");
    assert!(
        messages
            .iter()
            .any(|m| m["operation"] == "control.execute"
                && m["outcome"]["kind"] == "control_executed")
    );
    assert!(messages.iter().any(|m| m["operation"] == "param.grant"));
    assert!(messages.iter().any(|m| m["operation"] == "tool.decide"));
    let delta = http_rpc(
        port,
        "broker.messages",
        json!({"sinceSeq": latest, "limit": 50}),
    )["result"]
        .clone();
    assert_eq!(delta["messages"], json!([]));

    // 5. read.stackDump, read.tasks, read.fault, and flash all queue into pendingActions
    //    and execute only after paired WebUI `approval.decideAction`.
    let dump_req = http_rpc(
        port,
        "read.stackDump",
        json!({"_clientId": "cli", "_clientRole": "cli"}),
    )["result"]
        .clone();
    assert_eq!(dump_req["kind"], "pending_approval", "{dump_req}");
    assert_eq!(dump_req["executed"], false);
    let dump_ticket = dump_req["ticket"].as_u64().unwrap();
    let mut dump_approve = binding.clone();
    dump_approve["ticket"] = json!(dump_ticket);
    dump_approve["approve"] = json!(true);
    let dump_res = rpc("approval.decideAction", dump_approve)["result"].clone();
    assert_eq!(dump_res["outcome"]["kind"], "action_executed", "{dump_res}");
    assert!(dump_res["result"]["dump"]["registers"]["r"].is_array());
    let dump_status =
        http_rpc(port, "action.status", json!({"ticket": dump_ticket}))["result"].clone();
    assert_eq!(dump_status["status"], "executed", "{dump_status}");

    let tasks_req = http_rpc(
        port,
        "read.tasks",
        json!({"_clientId": "cli", "_clientRole": "cli", "backtrace": true}),
    )["result"]
        .clone();
    let tasks_ticket = tasks_req["ticket"].as_u64().unwrap();
    let mut tasks_approve = binding.clone();
    tasks_approve["ticket"] = json!(tasks_ticket);
    tasks_approve["approve"] = json!(true);
    let tasks_res = rpc("approval.decideAction", tasks_approve)["result"].clone();
    assert_eq!(
        tasks_res["outcome"]["kind"], "action_executed",
        "{tasks_res}"
    );
    assert_eq!(tasks_res["result"]["tasks"], json!([]));

    let fault_req = http_rpc(
        port,
        "read.fault",
        json!({"_clientId": "cli", "_clientRole": "cli"}),
    )["result"]
        .clone();
    let fault_ticket = fault_req["ticket"].as_u64().unwrap();
    let mut fault_deny = binding.clone();
    fault_deny["ticket"] = json!(fault_ticket);
    fault_deny["approve"] = json!(false);
    let fault_denied = rpc("approval.decideAction", fault_deny)["result"].clone();
    assert_eq!(fault_denied["outcome"]["code"], "operator_denied");

    // Denied flash action leaves status = denied (unpaired HTTP rejected on approval.decideAction).
    let flash_req = http_rpc(
        port,
        "action.request",
        json!({
            "_clientId": "cli",
            "_clientRole": "cli",
            "sessionId": binding["sessionId"],
            "generation": binding["generation"],
            "kind": "flash",
            "halt": true,
        }),
    )["result"]
        .clone();
    let flash_ticket = flash_req["ticket"].as_u64().unwrap();
    assert!(http_rpc(
        port,
        "approval.decideAction",
        json!({"ticket": flash_ticket, "approve": true})
    )["error"]
        .is_object());
    let deny_p = json!({
        "sessionId": binding["sessionId"],
        "generation": binding["generation"],
        "firmwareDigest": binding["firmwareDigest"],
        "ticket": flash_ticket,
        "approve": false,
        "reason": "skip flash",
    });
    let denied = rpc("approval.decideAction", deny_p)["result"].clone();
    assert_eq!(denied["outcome"]["code"], "operator_denied", "{denied}");
    let status = http_rpc(port, "action.status", json!({"ticket": flash_ticket}))["result"].clone();
    assert_eq!(status["status"], "denied", "{status}");
}
