//! Gate E: real DAP / HTTP / sampler / engine, one actor and two ARM ELFs.
use crate::p0_05_common;
use crate::stepping_common;

use std::sync::Arc;

use engine::coresight::dwt::DWT_COMP0;
use haltd_session::broker::BrokerPhase;
use probe_api::{actor::Priority, ProbeBackendExt};
use probe_mock::Op;
use sampler::BindListener;
use serde_json::{json, Value};
use stepping_common::{Fault, Point, Rig};
use symbols::{LoadOptions, SymbolDb};

const OLD: u32 = 0x2000_0100;
const NEW: u32 = 0x2000_0200;

fn watch(rig: &Rig) -> String {
    let info = rig.rpc("symbols.inspect", json!({"expr": "g_watch", "depth": 0}));
    info["node"]["address"]
        .as_str()
        .unwrap_or_else(|| panic!("{info}"))
        .to_owned()
}

fn place(rig: &mut Rig) -> Value {
    let bps = rig.ok(
        "setFunctionBreakpoints",
        json!({"breakpoints":[{"name":"leaf"}]}),
    );
    assert_eq!(bps["breakpoints"][0]["verified"], true);
    bps["breakpoints"][0]["id"].clone()
}

fn write_request(rig: &Rig, gen: u64) -> Value {
    rig.rpc("param.write", json!({"_clientId":"pid","_clientRole":"webui",
        "grantId":1, "generation":gen, "sessionId":rig.preview.broker().stamp().session_id.to_string(),
        "expectedVersion":0,"value":2.25}))
}

fn pending_reset(rig: &Rig) -> Value {
    rig.rpc(
        "control.request",
        json!({"_clientId":"agent","_clientRole":"agent",
        "intent":"reset","halt":true}),
    )
}

fn effective_writes(rig: &Rig) -> Vec<Op> {
    rig.ops()
        .into_iter()
        .filter(|op| {
            matches!(
                op,
                Op::Halt { .. }
                    | Op::Go { .. }
                    | Op::Reset { .. }
                    | Op::Step { .. }
                    | Op::WriteMem { .. }
                    | Op::WriteReg { .. }
                    | Op::SetBp { .. }
                    | Op::ClearBp { .. }
            )
        })
        .collect()
}

#[test]
fn invalid_elf_preserves_stream_grant_stop_and_breakpoints() {
    let Some((mut rig, elf)) = Rig::reload_pair(&[]) else {
        return;
    };
    rig.start_run();
    place(&mut rig);
    let stamp = rig.preview.broker().stamp();
    let writes = effective_writes(&rig);
    std::fs::write(&elf, b"not an ELF").unwrap();
    let reply = rig.request("haltd/reload", json!({"elf":elf}));
    assert_eq!(reply["success"], false, "{reply}");
    let status = rig.status();
    assert_eq!(status["activeStopId"], 1);
    assert_eq!(status["phase"], "idle");
    assert_eq!(rig.preview.broker().stamp(), stamp);
    assert_eq!(rig.preview.broker().active_grants().len(), 1);
    assert_eq!(
        rig.injection.lock().unwrap().phases,
        ["caps", "stream", "place"]
    );
    assert_eq!(watch(&rig), "0x20000100");
    assert_eq!(effective_writes(&rig), writes);
    rig.seal();
    rig.ok("disconnect", json!({"terminateDebuggee":true}));
}

#[test]
fn reload_excludes_writes_until_watch_dwt_and_sampler_are_bound_to_the_same_image() {
    let plan = [Point::Drain, Point::Program, Point::Finish, Point::Rebind];
    let Some((mut rig, elf)) = Rig::reload_pair(&plan) else {
        return;
    };
    let old = rig.preview.broker().target();
    let stamp = rig.preview.broker().stamp();
    let gen = stamp.generation.get();
    let db = SymbolDb::load(&elf, &LoadOptions::default()).unwrap();
    let digest = db.hash().to_owned();
    let new_pc = db.functions("leaf")[0].low;
    drop(db);
    assert_ne!(digest, old.firmware_digest.as_ref());
    assert_eq!(watch(&rig), "0x20000100");
    let bp = place(&mut rig);
    let data_id = rig.ok("dataBreakpointInfo", json!({"name":"g_watch"}))["dataId"].clone();
    assert!(data_id.as_str().unwrap().starts_with("0x20000100:"));
    rig.ok(
        "haltd/watchpoint",
        json!({"action":"set","address":"0x20000100",
        "size":4,"access":"write","expression":"g_watch"}),
    );
    rig.start_run();
    assert_eq!(pending_reset(&rig)["outcome"]["kind"], "pending_approval");
    rig.send("restart", json!({"arguments":{"elf":elf},"halt":true}));
    let seq = rig.seq;
    for point in plan {
        rig.barrier(point);
        let before = effective_writes(&rig);
        let status = rig.rpc("broker.status", json!({}));
        eprintln!("{point:?}: {}", status["phaseDetail"]);
        assert!(rig.preview.is_flashing());
        assert_eq!(status["phaseDetail"]["flashBlocked"], true);
        assert_eq!(status["generation"], gen);
        assert_eq!(
            status["target"]["firmwareDigest"],
            old.firmware_digest.as_ref()
        );
        assert_eq!(status["activeGrants"], json!([]));
        assert_eq!(status["pendingApprovals"], json!([]));
        for fb in [
            pending_reset(&rig),
            write_request(&rig, gen),
            rig.rpc(
                "read.ram",
                json!({"_clientId":"cli","_clientRole":"cli","addr":OLD,"len":4}),
            ),
        ] {
            assert_eq!(fb["outcome"]["kind"], "busy", "{fb}");
            assert_eq!(fb["outcome"]["queued"], false);
        }
        for cmd in ["continue", "setBreakpoints", "writeMemory", "haltd/reload"] {
            let reply = rig.request(
                cmd,
                json!({"memoryReference":"0x20000100","data":"AAAAAA=="}),
            );
            assert_eq!(reply["success"], false, "{reply}");
            assert!(reply["message"].as_str().unwrap().contains("queued=false"));
        }
        if point == Point::Drain {
            // A subsequent build replaces the input while the old stream drains.
            std::fs::write(&elf, b"a different build").unwrap();
        }
        if point == Point::Rebind {
            rig.seal();
        }
        assert_eq!(before, effective_writes(&rig));
        rig.release();
    }
    loop {
        let msg = rig.receive();
        if msg["type"] == "response" {
            assert_eq!(msg["request_seq"], seq);
            assert_eq!(msg["success"], true, "{msg}");
            break;
        }
    }
    let broker = rig.preview.broker();
    assert_eq!(broker.target().firmware_digest.as_ref(), digest);
    assert_eq!(broker.stamp().generation.get(), gen + 1);
    assert_eq!(broker.phase(), BrokerPhase::Idle);
    assert_eq!(watch(&rig), "0x20000200");
    assert_eq!(rig.stops(), [2]);
    assert_eq!(
        rig.events
            .iter()
            .filter(|e| e["event"] == "haltd/reloaded")
            .count(),
        1
    );
    assert!(rig.events.iter().any(|e| e["event"] == "breakpoint"
        && e["body"]["breakpoint"]["id"] == bp
        && e["body"]["breakpoint"]["verified"] == true));
    let slots: Vec<u32> = rig
        .ops()
        .iter()
        .filter_map(|op| match op {
            Op::SetBp { addr, .. } => Some(*addr),
            _ => None,
        })
        .collect();
    eprintln!("function BP: {slots:x?}, Watch, HSS, DWT: {OLD:#x} -> {NEW:#x}");
    assert_eq!(slots.len(), 2);
    assert_ne!(slots[0], slots[1]);
    assert_eq!(slots[1], new_pc);
    assert_eq!(rig.injection.lock().unwrap().streams, [OLD, NEW]);
    assert_eq!(
        rig.injection.lock().unwrap().phases,
        [
            "caps", "stream", "place", "drain", "begin", "unplace", "program", "reset", "place",
            "finish", "caps", "stream"
        ]
    );
    assert_eq!(
        rig.ok("haltd/watchpoint", json!({}))["watchpoints"][0]["address"],
        "0x20000200"
    );
    let writes = effective_writes(&rig);
    let stale = rig.request(
        "setDataBreakpoints",
        json!({"breakpoints":[{"dataId":data_id}]}),
    );
    assert_eq!(stale["success"], false);
    rig.ok("setDataBreakpoints", json!({"breakpoints":[]}));
    assert_eq!(
        rig.handle
            .call_blocking(Priority::P0, |probe| probe.read_u32(DWT_COMP0))
            .unwrap()
            .unwrap(),
        NEW
    );
    let new_id = rig.ok("dataBreakpointInfo", json!({"name":"g_watch"}))["dataId"].clone();
    assert!(new_id.as_str().unwrap().contains("0x20000200:"));
    for generation in [gen, gen + 1] {
        assert_eq!(
            write_request(&rig, generation)["outcome"]["code"],
            "grant_not_found"
        );
    }
    assert_eq!(effective_writes(&rig), writes);
    rig.ok("disconnect", json!({"terminateDebuggee":true}));
}

fn quarantined(rig: &mut Rig, gen: u64) {
    let status = rig.rpc("broker.status", json!({}));
    assert_eq!(status["phase"], "recovery_required", "{status}");
    assert_eq!(status["phaseDetail"]["flashBlocked"], true);
    assert_eq!(status["generation"], gen + 1);
    assert_eq!(status["owner"], Value::Null);
    assert!(rig.preview.dap_owner().is_none());
    assert!(rig.preview.broker().active_grants().is_empty());
    assert!(rig.preview.broker().pending_approvals().is_empty());
    assert!(!rig.preview.is_flashing());
    assert!(rig.stops().is_empty());
    for name in ["haltd/bound", "haltd/reloaded", "breakpoint", "continued"] {
        assert!(!rig.events.iter().any(|e| e["event"] == name), "{name}");
    }
    assert_eq!(
        rig.events
            .iter()
            .filter(|e| e["event"] == "terminated")
            .count(),
        1
    );
    assert!(matches!(
        rig.handle.call_blocking(Priority::P0, |_| ()),
        Err(probe_api::ProbeError::ActorStopped)
    ));
    let before = rig.ops();
    assert_eq!(rig.status()["activeStopId"], Value::Null);
    assert_eq!(
        write_request(rig, gen)["outcome"]["kind"],
        "recovery_required"
    );
    assert_eq!(pending_reset(rig)["outcome"]["kind"], "recovery_required");
    for command in ["continue", "writeMemory", "haltd/reload", "stepOut"] {
        assert_eq!(rig.request(command, json!({}))["success"], false);
    }
    rig.ok("disconnect", json!({}));
    assert_eq!(rig.ops(), before, "no attempts to resume, repair or replay");
}

#[test]
fn errors_from_drain_through_resume_never_publish_success_or_retry() {
    // Expected number of program, post-reset, and resume attempts, including lost ACKs.
    for (fault, programs, resets, resumes) in [
        (Fault::Drain, 0, 0, 0),
        (Fault::Serial, 0, 0, 0),
        (Fault::Uid, 0, 0, 0),
        (Fault::Begin, 0, 0, 0),
        (Fault::HaltAck, 0, 0, 0),
        (Fault::ClearAck, 0, 0, 0),
        (Fault::Download, 1, 0, 0),
        (Fault::Verify, 1, 0, 0),
        (Fault::Reset, 1, 1, 0),
        (Fault::Place, 1, 1, 0),
        (Fault::DwtAck, 1, 1, 0),
        (Fault::Finish, 1, 1, 0),
        (Fault::Bind, 1, 1, 0),
        (Fault::Sampling, 1, 1, 0),
        (Fault::ResumeAck, 1, 1, 1),
    ] {
        let Some((mut rig, elf)) = Rig::reload_pair(&[]) else {
            return;
        };
        place(&mut rig);
        rig.start_run();
        let generation = rig.preview.broker().stamp().generation.get();
        let original = rig.preview.broker().target();
        if fault == Fault::HaltAck {
            rig.ok("continue", json!({}));
        }
        if fault == Fault::DwtAck {
            rig.ok(
                "haltd/watchpoint",
                json!({"action":"set","address":"0x20000100",
                "size":4,"access":"write","expression":"g_watch"}),
            );
        }
        let start = rig.ops().len();
        rig.injection.lock().unwrap().fault = Some(fault);
        let reply = rig.request("haltd/reload", json!({"elf":elf}));
        let phases = rig.injection.lock().unwrap().phases.clone();
        eprintln!("fault={fault:?} {phases:?} -> {}", reply["message"]);
        assert_eq!(reply["success"], false, "{fault:?}: {reply}");
        assert_eq!(rig.preview.broker().target(), original);
        assert_eq!(phases.iter().filter(|&&v| v == "program").count(), programs);
        assert_eq!(phases.iter().filter(|&&v| v == "reset").count(), resets);
        assert_eq!(
            rig.ops()[start..]
                .iter()
                .filter(|op| matches!(op, Op::Go { .. }))
                .count(),
            resumes
        );
        assert_eq!(
            rig.ops()[start..]
                .iter()
                .filter(|op| matches!(op, Op::Halt { .. }))
                .count(),
            usize::from(fault == Fault::HaltAck)
        );
        assert!(!rig.ops()[start..]
            .iter()
            .any(|op| matches!(op, Op::WriteMem { addr: OLD, .. })));
        if matches!(
            fault,
            Fault::Drain | Fault::Uid | Fault::Serial | Fault::Begin | Fault::HaltAck
        ) {
            assert!(!phases.contains(&"unplace"));
        }
        quarantined(&mut rig, generation);
        rig.seal();
    }
}

#[test]
fn target_swap_during_download_or_after_backend_finish_is_not_a_new_binding() {
    for point in [Point::Program, Point::Finish, Point::Rebind] {
        let Some((mut rig, elf)) = Rig::reload_pair(&[point]) else {
            return;
        };
        let gen = rig.preview.broker().stamp().generation.get();
        rig.send("haltd/reload", json!({"elf":elf}));
        rig.barrier(point);
        rig.injection.lock().unwrap().fault = Some(Fault::Uid);
        let before = effective_writes(&rig);
        rig.release();
        let reply = rig.response();
        assert_eq!(reply["success"], false);
        assert!(
            reply["message"].as_str().unwrap().contains("UID changed"),
            "{reply}"
        );
        assert_eq!(effective_writes(&rig), before);
        quarantined(&mut rig, gen);
    }
}

#[test]
fn external_loss_wins_over_a_late_success_and_fences_the_old_actor() {
    for point in [Point::Program, Point::Finish, Point::Rebind] {
        let Some((mut rig, elf)) = Rig::reload_pair(&[point]) else {
            return;
        };
        let gen = rig.preview.broker().stamp().generation.get();
        rig.send("haltd/reload", json!({"elf":elf}));
        rig.barrier(point);
        let BrokerPhase::Reloading { op_id, .. } = rig.preview.broker().phase() else {
            panic!()
        };
        let before = effective_writes(&rig);
        BindListener::disconnected(Arc::clone(rig.daemon.app()), "link down during reload");
        assert!(!rig.preview.is_flashing());
        assert!(!rig.preview.fail_reload(op_id, "late negative ACK"));
        assert!(rig
            .preview
            .complete_reload(op_id, rig.preview.broker().target(), vec![])
            .is_err());
        rig.release();
        assert_eq!(rig.response()["success"], false);
        assert_eq!(
            rig.rpc("broker.status", json!({}))["phaseDetail"]["reason"],
            "link down during reload"
        );
        assert_eq!(effective_writes(&rig), before);
        quarantined(&mut rig, gen);
    }
}

#[test]
fn controller_disconnect_between_program_and_reset_is_not_permission_to_go() {
    let Some((mut rig, elf)) = Rig::reload_pair(&[Point::Program]) else {
        return;
    };
    rig.send("haltd/reload", json!({"elf":elf}));
    let seq = rig.seq;
    rig.barrier(Point::Program);
    let before = effective_writes(&rig);
    rig.send("disconnect", json!({}));
    // A second request is rejected in the reader and proves the earlier disconnect arrived.
    let rejected = rig.request("continue", json!({}));
    assert_eq!(rejected["success"], false);
    assert!(matches!(
        rig.preview.broker().phase(),
        BrokerPhase::RecoveryRequired { .. }
    ));
    rig.release();
    let mut responses = vec![];
    while let Some(msg) = server::protocol::read_message(&mut rig.socket).unwrap() {
        if msg["type"] == "response" {
            responses.push((
                msg["request_seq"].as_u64().unwrap(),
                msg["success"].as_bool().unwrap(),
            ));
        }
        assert_ne!(msg["event"], "haltd/reloaded");
    }
    assert_eq!(responses, [(seq, false), (seq + 1, true)]);
    assert_eq!(effective_writes(&rig), before);
}

#[test]
fn three_commits_rebind_the_same_expression_and_function_back_to_a() {
    let Some((mut rig, alt)) = Rig::reload_pair(&[]) else {
        return;
    };
    // Optional local F103 ELF pair. Never open a physical probe or alter these files.
    let (a, b, symbol, function) = match (
        std::env::var_os("HALTD_TEST_ELF_A"),
        std::env::var_os("HALTD_TEST_ELF_B"),
    ) {
        (Some(a), Some(b)) => (a.into(), b.into(), "g_watched", "jlinkd_test_run"),
        (None, None) => (rig.input_image(), alt, "g_watch", "leaf"),
        _ => panic!("provide both ELF fixtures"),
    };
    let mut addresses = Vec::new();
    let mut code = Vec::new();
    let first = rig.preview.broker().stamp().generation.get();
    for (index, path) in [&a, &b, &a].into_iter().enumerate() {
        let db = SymbolDb::load(path, &LoadOptions::default()).unwrap();
        let addr = db.elf_symbol(symbol).unwrap().0;
        let body = rig.ok("haltd/reload", json!({"elf":path,"halt":true}));
        assert_eq!(body["halted"], true);
        assert_eq!(
            rig.preview.broker().target().firmware_digest.as_ref(),
            db.hash()
        );
        assert_eq!(
            rig.preview.broker().stamp().generation.get(),
            first + index as u64 + 1
        );
        if index == 0 {
            let set = rig.ok(
                "setFunctionBreakpoints",
                json!({"breakpoints":[{"name":function}]}),
            );
            assert_eq!(set["breakpoints"][0]["verified"], true, "{set}");
            rig.ok(
                "haltd/watchpoint",
                json!({"action":"set","address":format!("{addr:#010x}"),
                "size":4,"access":"write","expression":symbol}),
            );
        }
        let inspected = rig.rpc("symbols.inspect", json!({"expr": symbol, "depth": 0}));
        assert_eq!(
            inspected["node"]["address"],
            format!("{addr:#010x}"),
            "{inspected}"
        );
        let dwt = rig
            .handle
            .call_blocking(Priority::P0, |probe| probe.read_u32(DWT_COMP0))
            .unwrap()
            .unwrap();
        assert_eq!(dwt, addr);
        let pc = rig
            .ops()
            .into_iter()
            .rev()
            .find_map(|op| match op {
                Op::SetBp { addr, .. } => Some(addr),
                _ => None,
            })
            .unwrap();
        assert!(db
            .functions(function)
            .iter()
            .any(|f| f.low <= pc && pc < f.high));
        eprintln!(
            "A/B/A {index} digest={} {symbol}={addr:#010x} {function}={pc:#010x}",
            db.hash()
        );
        addresses.push(addr);
        code.push(pc);
    }
    for values in [addresses, code] {
        assert_ne!(values[0], values[1]);
        assert_eq!(values[0], values[2]);
    }
    assert_eq!(rig.stops(), [2, 3, 4]);
    rig.ok("disconnect", json!({"terminateDebuggee":true}));
}

#[test]
fn run_after_reload_waits_for_rebind_and_holds_exclusivity_through_resume_ack() {
    let Some((mut rig, image)) = Rig::reload_pair(&[Point::Rebind, Point::Running]) else {
        return;
    };
    let before = rig.preview.broker().stamp();
    rig.send("haltd/reload", json!({"elf":image, "halt":false}));
    rig.barrier(Point::Rebind);
    assert!(!rig.ops().iter().any(|op| matches!(op, Op::Go { .. })));
    rig.release();
    rig.barrier(Point::Running);
    assert_eq!(watch(&rig), "0x20000200");
    assert_eq!(pending_reset(&rig)["outcome"]["kind"], "busy");
    assert_eq!(rig.preview.broker().stamp(), before);
    assert!(rig.preview.is_flashing());
    rig.release();
    let reply = rig.response();
    assert_eq!(reply["success"], true, "{reply}");
    assert_eq!(reply["body"]["halted"], false);
    assert_eq!(
        rig.preview.broker().stamp().generation.get(),
        before.generation.get() + 1
    );
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|op| matches!(op, Op::Go { .. }))
            .count(),
        1
    );
    assert!(rig.stops().is_empty());
    rig.ok("disconnect", json!({"terminateDebuggee":true}));
}

#[test]
fn preview_live_poll_uses_binding_and_rejects_mismatched_or_stale_plans_before_install() {
    let Some((mut rig, elf)) = Rig::reload_pair(&[]) else {
        return;
    };
    let dir = elf.parent().unwrap().join("poll-runs");
    let mut params = json!({
        "probeKind":"jlink", "speedKhz":123, "pollOnly":true,
        "plan":{
            "signals":[{"id":1,"name":"g_watch","expr":"g_watch","rateHz":50,"priority":0,
                "constraint":{"allowRateDowngrade":false,"allowPollFallback":true,"noImplicitHalt":true}}],
            "rttChannels":[], "storageBudget":{"onFull":"stopRecording"}
        }
    });
    let admission = rig.rpc("plan.admit", params.clone());
    let plan = &admission["plan"];
    assert_eq!(plan["probeKind"], "mock", "{admission}");
    assert_ne!(plan["speedKhz"], 123);
    assert_eq!(plan["streamRateHz"], 0);
    assert_eq!(plan["signals"][0]["actualRateHz"], 50);
    let start = |plan: &Value| json!({"resolvedPlan":plan,"dir":dir,"attachLive":true});
    let port = rig.daemon.http_port();
    let reject = |args| {
        let response = p0_05_common::http_rpc(port, "run.start", args);
        assert!(response["error"].is_object(), "{response}");
    };

    params["plan"]["signals"][0]["explicitAddr"] = json!(NEW);
    params["plan"]["signals"][0]["explicitSize"] = json!(4);
    let mismatch = rig.rpc("plan.admit", params);
    assert_eq!(mismatch["status"], "admitted");
    reject(start(&mismatch["plan"]));
    let mut bad_dir = start(plan);
    bad_dir["dir"] = json!(elf);
    reject(bad_dir);
    assert_eq!(rig.rpc("run.status", json!({}))["active"], false);
    assert_eq!(rig.injection.lock().unwrap().streams, [OLD]);

    let run = rig.rpc("run.start", start(plan));
    assert_eq!(run["series"][0]["actualMode"], "poll");
    assert_eq!(run["series"][0]["rateHz"], 50.0);
    reject(start(plan));
    rig.ok("haltd/runStop", json!({"runId":run["runId"]}));
    assert_eq!(rig.rpc("timeline.list", json!({}))["series"], json!([]));
    rig.ok("haltd/reload", json!({"elf":elf,"halt":true}));
    reject(start(plan));
    assert_eq!(rig.rpc("run.status", json!({}))["active"], false);
}

#[test]
fn live_watch_approval_is_not_a_write_and_old_addresses_cannot_cross_reload() {
    let Some((mut rig, elf)) = Rig::reload_pair(&[]) else {
        return;
    };
    let status = rig.rpc("broker.status", json!({}));
    let port = rig.daemon.http_port();
    let mut req = json!({"_clientId":"viewer","sessionId":status["sessionId"],
        "generation":status["generation"],"firmwareDigest":status["target"]["firmwareDigest"],
        "symbol":"g_gain","value":0.0,"addr":0x20000104_u32,"len":4});
    let before = effective_writes(&rig);
    let pending = rig.rpc("param.request", req.clone());
    assert_eq!(pending["kind"], "pending_approval");
    assert_eq!(pending["executed"], false);
    let status = rig.rpc("broker.status", json!({}));
    assert_eq!(status["pendingParams"][0]["addr"], "0x20000104");
    assert_eq!(status["pendingParams"][0]["ticket"], pending["ticket"]);
    let ticket = pending["ticket"].as_u64().unwrap();
    let grant = json!({"ticket":ticket,"approve":true,"minValue":0.0,
        "maxValue":2.0,"ttlNs":30_000_000_000_u64,"minIntervalNs":1});
    let (stamp, target, spec) = rig
        .preview
        .take_param_request(ticket, &grant)
        .unwrap()
        .expect("param spec");
    let granted = rig.preview.broker().grant_param_at(
        haltd_session::broker::RequestId(ticket),
        rig.preview.dap_owner().expect("dap owner"),
        spec,
        "test approval",
        Some((stamp, target)),
    );
    let haltd_session::broker::FeedbackOutcome::ParamGranted { grant_id, .. } = granted.outcome
    else {
        panic!("expected ParamGranted: {granted:?}");
    };
    assert!(rig.preview.take_param_request(ticket, &grant).is_err());
    assert_eq!(effective_writes(&rig), before);
    req["grantId"] = json!(grant_id.0);
    req["expectedVersion"] = json!(0);
    req["value"] = json!(3.0);
    assert_eq!(
        rig.rpc("param.write", req.clone())["outcome"]["code"],
        "out_of_range"
    );
    assert_eq!(effective_writes(&rig), before);
    req["value"] = json!(0.0);
    let zero = rig.rpc("param.write", req.clone());
    assert_eq!(zero["outcome"]["value"], 0.0);
    assert_eq!(zero["outcome"]["kind"], "param_confirmed");
    assert_eq!(
        rig.rpc("param.write", req.clone())["outcome"]["kind"],
        "conflict"
    );
    let next = rig.rpc("param.request", req.clone());
    rig.ok("haltd/reload", json!({"elf":elf,"halt":true}));
    assert_eq!(
        rig.rpc("broker.status", json!({}))["pendingParams"],
        json!([])
    );
    let after = effective_writes(&rig);
    assert!(rig
        .preview
        .take_param_request(
            next["ticket"].as_u64().unwrap(),
            &json!({"approve":true,"minValue":0.0,"maxValue":2.0,"ttlNs":1000,"minIntervalNs":1})
        )
        .is_err());
    assert_eq!(
        rig.rpc("read.ram", req.clone())["outcome"]["code"],
        "stale_generation"
    );
    assert!(p0_05_common::http_rpc(port, "param.request", req)["error"].is_object());
    assert_eq!(effective_writes(&rig), after);
}

#[test]
fn preview_plan_apply_streams_live_without_keepalive_and_enforces_broker_guards() {
    let Some((mut rig, elf)) = Rig::reload_pair(&[]) else {
        return;
    };
    let port = rig.daemon.http_port();
    let mut params = json!({
        "pollOnly": true,
        "plan": {
            "signals": [{"id": 1, "name": "g_watch", "expr": "g_watch", "rateHz": 50, "priority": 0,
                "constraint": {"allowRateDowngrade": false, "allowPollFallback": true, "noImplicitHalt": true}}],
            "rttChannels": [], "storageBudget": {"onFull": "stopRecording"}
        }
    });
    let plan = rig.rpc("plan.admit", params.clone())["plan"].clone();
    // Forged digest and mismatched explicit address are rejected before touching sampler.
    let mut forged = plan.clone();
    forged["planDigest"] = json!("deadbeef");
    assert!(
        p0_05_common::http_rpc(port, "plan.apply", json!({"resolvedPlan": forged}))["error"]
            .is_object()
    );
    params["plan"]["signals"][0]["explicitAddr"] = json!(NEW);
    params["plan"]["signals"][0]["explicitSize"] = json!(4);
    let mismatch = rig.rpc("plan.admit", params)["plan"].clone();
    assert!(
        p0_05_common::http_rpc(port, "plan.apply", json!({"resolvedPlan": mismatch}))["error"]
            .is_object()
    );

    // Valid admitted plan installs live series with group/color and zero Run keepalive.
    let applied = rig.rpc(
        "plan.apply",
        json!({
            "resolvedPlan": plan,
            "signalMeta": [{"expr": "g_watch", "group": "FOC", "color": "#22c55e"}],
        }),
    );
    assert_eq!(applied["series"][0]["actualMode"], "poll");
    assert_eq!(applied["series"][0]["rateHz"], 50.0);
    assert_eq!(applied["series"][0]["group"], "FOC");
    assert_eq!(applied["series"][0]["color"], "#22c55e");
    assert_eq!(rig.rpc("run.status", json!({}))["active"], false);

    // Pausing rate keeps series in place; clearing removes them cleanly.
    let paused = rig.rpc("plan.apply", json!({"rateHz": 0}));
    assert_eq!(paused["series"][0]["actualMode"], "off");
    assert_eq!(paused["rate"]["rateHz"], 0);
    let cleared = rig.rpc("plan.apply", json!({"clear": true}));
    assert_eq!(cleared["series"], json!([]));

    // Re-apply, start an explicit Run (blocked from live edit while active), stop Run while DAP
    // is connected -> live waveforms keep streaming, then DAP disconnect unbinds cleanly.
    let _ = rig.rpc("plan.apply", json!({"resolvedPlan": plan}));
    let dir = elf.parent().unwrap().join("apply-runs");
    let run = rig.rpc(
        "run.start",
        json!({
            "resolvedPlan": plan,
            "dir": dir,
            "attachLive": true,
            "signalMeta": [{"expr": "g_watch", "group": "FOC", "color": "#22c55e"}],
        }),
    );
    assert_eq!(run["series"][0]["group"], "FOC");
    assert!(
        p0_05_common::http_rpc(port, "plan.apply", json!({"clear": true}))["error"].is_object()
    );
    let stopped = rig.rpc("run.stop", json!({"runId": run["runId"]}));
    assert_eq!(stopped["keepalive"], false);
    assert_eq!(
        rig.rpc("timeline.list", json!({}))["series"][0]["actualMode"],
        "poll"
    );

    let disc = rig.ok("disconnect", json!({"terminateDebuggee": false}));
    assert!(disc["body"].get("explicitRunKeptAlive").is_none());
}

#[test]
fn live_batch_follows_pointer_once_then_reads_all_thirty_fields_together() {
    let Some((rig, _)) = Rig::reload_pair(&[]) else {
        return;
    };
    let stamp = rig.preview.broker().stamp();
    let mut items: Vec<_> = (0..30)
        .map(|i| json!({"expr":"g_encoder","path":["counts",format!("[{i}]")]}))
        .collect();
    items.push(json!({"expr":"missing_symbol"}));
    items.extend((0..40).map(|i| json!({"expr":format!("g_static[{i}]")})));
    let request = json!({"live":true,"valuesOnly":true,"items":items,"_clientId":"live-test",
        "sessionId":stamp.session_id.to_string(),"generation":stamp.generation.get(),
        "firmwareDigest":rig.preview.broker().target().firmware_digest.as_ref()});
    for (base, value) in [(0x20001000, 42), (0x20001200, 81)] {
        rig.handle
            .call_blocking(Priority::P0, move |probe| {
                probe.write_u32(OLD + 8, base)?;
                probe.write_u32(base + 116, value)
            })
            .unwrap()
            .unwrap();
        let start = rig.ops().len();
        let jobs = || rig.handle.stats()[Priority::P3 as usize].executed;
        let before = jobs();
        let reply = rig.rpc("symbols.inspect", request.clone());
        assert_eq!(jobs() - before, 2, "one pointer read, one scatter");
        assert_eq!(
            reply["items"][29]["node"]["value"],
            value.to_string(),
            "{reply}"
        );
        assert_eq!(reply["items"][29]["node"]["dynamic"], true);
        assert!(reply["items"][30]["error"].is_string());
        assert_eq!(reply["items"][70][0], "0");
        let reads: Vec<_> = rig
            .ops()
            .into_iter()
            .skip(start)
            .filter_map(|op| match op {
                Op::ReadMem { addr, len, .. } if (OLD..0x20002000).contains(&addr) => {
                    Some((addr, len))
                }
                _ => None,
            })
            .collect();
        assert_eq!(reads, [(OLD + 8, 4), (OLD + 12, 160), (base, 120)]);
        std::thread::sleep(std::time::Duration::from_millis(21));
    }
}
