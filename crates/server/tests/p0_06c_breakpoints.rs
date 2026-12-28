//! Gate D: real optimized stepping, FlashBP and lost acknowledgements.
//! All injection points are in the test probe, never in the production path.

mod p0_05_common;
mod stepping_common;

use std::net::Shutdown;
use std::sync::Arc;

use haltd_session::broker::BrokerPhase;
use probe_api::{actor::Priority, BpKind, ProbeError};
use probe_mock::Op;
use sampler::BindListener;
use serde_json::json;
use server::protocol::read_message;
use stepping_common::{Fault, Point, Rig};

fn flash(plan: &[Point]) -> Option<Rig> {
    Rig::with_target(plan, "flash_line", None, false)
}

fn set_leaf(rig: &mut Rig) {
    let b = rig.ok(
        "setFunctionBreakpoints",
        json!({"breakpoints":[{"name":"leaf"}]}),
    );
    let bp = &b["breakpoints"][0];
    assert_eq!(bp["verified"], true, "{b}");
    assert!(bp["message"].as_str().unwrap().contains("1 using flash"));
}

fn expect_recovery(rig: &Rig, reason: &str) {
    let broker = rig.preview.broker();
    let status = rig.rpc("preview.status", json!({}));
    eprintln!(
        "after failure: {} generation={}",
        status["phaseDetail"], status["generation"]
    );
    assert_eq!(status["phase"], "recovery_required");
    assert!(
        status["phaseDetail"]["reason"]
            .as_str()
            .unwrap()
            .contains(reason),
        "{status}"
    );
    assert!(broker.owner().is_none());
    assert!(rig.preview.dap_owner().is_none());
    assert!(broker.active_grants().is_empty() && broker.pending_approvals().is_empty());
    let before = rig.ops();
    for (method, params) in [
        (
            "control.claim",
            json!({"_clientId":"cli","_clientRole":"cli"}),
        ),
        (
            "param.write",
            json!({"_clientId":"pid","_clientRole":"webui","grantId":1,
            "expectedVersion":0,"value":2.25}),
        ),
        (
            "control.request",
            json!({"_clientId":"agent","_clientRole":"agent","intent":"reset"}),
        ),
        (
            "read.ram",
            json!({"_clientId":"cli","_clientRole":"cli","addr":0x2000_0100_u32,"len":4}),
        ),
    ] {
        let reply = rig.rpc(&format!("preview.{method}"), params);
        assert_eq!(
            reply["outcome"]["kind"], "recovery_required",
            "{method}: {reply}"
        );
    }
    assert!(matches!(
        rig.handle.call_blocking(Priority::P0, |_| ()),
        Err(ProbeError::ActorStopped)
    ));
    assert_eq!(rig.ops(), before, "no hardware replay after recovery fence");
    assert!(rig.stops().is_empty());
}

fn lost_session(rig: &mut Rig, reason: &str) {
    if !rig.events.iter().any(|e| e["event"] == "terminated") {
        rig.event("terminated");
    }
    expect_recovery(rig, reason);
    let old = rig.preview.broker().stamp();
    let status = rig.status();
    assert!(status["activeStopId"].is_null());
    assert_eq!(status["phase"], "recovery_required");
    assert!(status["phaseDetail"]["reason"]
        .as_str()
        .unwrap()
        .contains(reason));
    for command in [
        "next",
        "continue",
        "pause",
        "restart",
        "setBreakpoints",
        "writeMemory",
    ] {
        assert_eq!(
            rig.request(command, json!({}))["success"],
            false,
            "{command}"
        );
    }
    rig.ok("terminate", json!({}));
    rig.ok("disconnect", json!({}));
    assert_eq!(
        rig.events
            .iter()
            .filter(|e| e["event"] == "terminated")
            .count(),
        1
    );
    assert_eq!(rig.preview.broker().stamp(), old);
    assert!(rig.stops().is_empty());
}

#[test]
fn o2_flash_escape_is_exclusive_until_last_clear_and_does_not_clear_the_user_bp() {
    let Some(mut rig) = flash(&[Point::Running, Point::Clearing]) else {
        return;
    };
    set_leaf(&mut rig);
    set_leaf(&mut rig); // unchanged requests must not reprogram FlashBP
    rig.start_run();
    rig.ok("next", json!({}));
    rig.wait(Point::Running);
    let before = rig.ops();
    assert_eq!(
        before
            .iter()
            .filter(|op| matches!(op, Op::Step { .. }))
            .count(),
        2048
    );
    let placed = rig.injection.lock().unwrap().placed.clone();
    assert!(
        placed.len() >= 3 && placed.iter().all(|(_, kind)| *kind == BpKind::Flash),
        "{placed:?}"
    );
    rig.conflicts();
    assert_eq!(rig.ops(), before);
    rig.release();
    rig.event("continued");
    assert_eq!(rig.status()["phase"], "stepping");
    rig.ok("pause", json!({}));
    rig.wait(Point::Clearing);
    let before = rig.ops();
    rig.seal();
    rig.conflicts();
    assert_eq!(rig.ops(), before);
    rig.release();
    rig.check_stop("pause");
    let temps: Vec<_> = placed[1..].iter().map(|(h, _)| *h).collect();
    assert_eq!(rig.injection.lock().unwrap().clears, temps);
    rig.ok("disconnect", json!({}));
    let log = rig.injection.lock().unwrap();
    assert_eq!(log.clears.last(), Some(&placed[0].0));
    assert_eq!(log.clears.len(), placed.len());
    eprintln!("2048 instructions, {placed:?} -> clears {:?}", log.clears);
}

#[test]
fn lost_flash_clear_ack_after_pause_never_resumes_or_invents_a_stop() {
    let Some(mut rig) = flash(&[Point::Running, Point::Clearing]) else {
        return;
    };
    rig.start_run();
    let initial = rig.preview.broker().stamp();
    rig.ok("next", json!({}));
    rig.wait(Point::Running);
    rig.ok("pause", json!({}));
    rig.release();
    rig.wait(Point::Clearing);
    rig.conflicts();
    rig.injection.lock().unwrap().fault = Some(Fault::ClearAck);
    rig.release();
    lost_session(&mut rig, "temporary breakpoint cleanup uncertain");
    assert_eq!(
        rig.preview.broker().stamp().generation.get(),
        initial.generation.get() + 1
    );
    assert_eq!(rig.injection.lock().unwrap().clears.len(), 1);
    assert!(matches!(
        rig.controls().as_slice(),
        [.., Op::Go { .. }, Op::Halt { .. }, Op::ClearBp { .. }]
    ));
    rig.seal();
}

#[test]
fn persistent_flashbp_teardown_is_fenced_even_with_explicit_run_keepalive() {
    for eof in [false, true] {
        let Some(mut rig) = flash(&[Point::Clearing]) else {
            return;
        };
        set_leaf(&mut rig);
        rig.start_run();
        rig.ok("continue", json!({}));
        let generation = rig.preview.broker().stamp().generation;
        if eof {
            rig.socket.get_mut().shutdown(Shutdown::Write).unwrap();
        } else {
            rig.send("disconnect", json!({}));
        }
        rig.barrier(Point::Clearing);
        assert!(matches!(
            rig.preview.broker().phase(),
            BrokerPhase::Breakpoints { .. }
        ));
        let before = rig.ops();
        rig.conflicts();
        assert_eq!(rig.ops(), before);
        assert_eq!(rig.preview.broker().stamp().generation, generation);
        if eof {
            rig.injection.lock().unwrap().fault = Some(Fault::ClearAck);
        }
        rig.release();
        if !eof {
            assert_eq!(rig.response()["body"]["explicitRunKeptAlive"], true);
        }
        assert!(read_message(&mut rig.socket).unwrap().is_none());
        assert_eq!(rig.injection.lock().unwrap().clears.len(), 1);
        assert!(rig.preview.has_explicit_run_keepalive());
        if eof {
            expect_recovery(&rig, "disconnect cleanup uncertain");
            assert!(matches!(rig.controls().last(), Some(Op::ClearBp { .. })));
        } else {
            assert!(matches!(
                rig.controls().as_slice(),
                [.., Op::Halt { .. }, Op::ClearBp { .. }, Op::Go { .. }]
            ));
            assert_eq!(rig.preview.broker().phase(), BrokerPhase::Idle);
            assert!(rig.preview.broker().owner().is_none());
        }
        rig.seal();
    }
}

#[test]
fn replacing_a_live_flashbp_loses_clear_ack_and_must_not_restart() {
    let Some(mut rig) = flash(&[Point::Clearing]) else {
        return;
    };
    set_leaf(&mut rig);
    rig.start_run();
    rig.ok("continue", json!({}));
    rig.send("setFunctionBreakpoints", json!({"breakpoints":[]}));
    rig.barrier(Point::Clearing);
    assert_eq!(rig.rpc("preview.status", json!({}))["phase"], "breakpoints");
    rig.conflicts();
    let clear_seq = rig.seq;
    let refused = rig.request("continue", json!({}));
    assert_eq!(refused["success"], false);
    assert!(refused["message"]
        .as_str()
        .unwrap()
        .contains("queued=false"));
    rig.injection.lock().unwrap().fault = Some(Fault::ClearAck);
    rig.release();
    loop {
        let reply = rig.receive();
        if reply["type"] == "response" {
            assert_eq!(reply["request_seq"], clear_seq);
            assert_eq!(reply["success"], false);
            break;
        }
    }
    lost_session(&mut rig, "breakpoint update uncertain");
    assert!(matches!(
        rig.controls().as_slice(),
        [.., Op::Go { .. }, Op::Halt { .. }, Op::ClearBp { .. }]
    ));
    rig.seal();
}

#[test]
fn lost_go_ack_suppresses_every_subsequent_target_operation() {
    let Some(mut rig) = Rig::new(&[Point::Running]) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.wait(Point::Running);
    let before = rig.ops();
    rig.injection.lock().unwrap().fault = Some(Fault::ResumeAck);
    rig.release();
    lost_session(&mut rig, "lost ACK");
    assert_eq!(rig.ops(), before);
}

#[test]
fn external_loss_fences_queued_io_and_late_clear_completion() {
    let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.wait(Point::Running);
    rig.ok("pause", json!({}));
    rig.release();
    rig.wait(Point::Clearing);
    let pending = rig.handle.call(Priority::P0, |probe| probe.info()).unwrap();
    Arc::clone(rig.daemon.app()).disconnected("test: SWD removed during clear");
    let retired = rig.preview.broker().stamp();
    rig.release();
    assert!(pending.blocking_recv().is_err());
    lost_session(&mut rig, "SWD removed during clear");
    assert_eq!(retired, rig.preview.broker().stamp());
    assert!(matches!(rig.ops().last(), Some(Op::ClearBp { .. })));
}

#[test]
fn poll_link_loss_while_halted_running_or_detached_is_not_a_stop() {
    for state in ["halted", "running", "detached"] {
        let Some(mut rig) = Rig::new(&[]) else { return };
        if state == "running" {
            rig.ok("continue", json!({}));
        } else if state == "detached" {
            rig.ok("stepOut", json!({}));
            rig.event("continued");
        }
        rig.injection.lock().unwrap().fault = Some(Fault::LinkDown);
        lost_session(&mut rig, "not connected");
        let calls = rig.controls();
        assert!(!calls
            .iter()
            .any(|op| matches!(op, Op::ClearBp { .. } | Op::Halt { .. } | Op::Reset { .. })));
    }
}

#[test]
fn failed_disconnect_clear_returns_error_and_does_not_retry_on_reconnect() {
    let Some(mut rig) = flash(&[]) else { return };
    set_leaf(&mut rig);
    rig.start_run();
    rig.ok("continue", json!({}));
    rig.injection.lock().unwrap().fault = Some(Fault::ClearRejected);
    let reply = rig.request("disconnect", json!({}));
    assert_eq!(reply["success"], false, "{reply}");
    assert!(read_message(&mut rig.socket).unwrap().is_none());
    expect_recovery(&rig, "injected rejection");
    assert_eq!(rig.injection.lock().unwrap().clears.len(), 1);
    assert!(matches!(rig.controls().last(), Some(Op::Halt { .. })));
    let before = rig.ops();
    let mut retry = p0_05_common::DapTestClient::connect(rig.daemon.dap_port());
    let denied = retry.request("initialize", json!({}));
    assert_eq!(denied["success"], false);
    assert!(
        denied["message"]
            .as_str()
            .unwrap()
            .contains("Recovery required"),
        "{denied}"
    );
    assert_eq!(rig.ops(), before);
    let status = rig.rpc("preview.run.status", json!({}));
    assert_eq!(
        status["summary"]["sources"][0]["captureGaps"]["kind"], "unknown",
        "{status}"
    );
    rig.seal();
}

#[test]
fn foreign_fpb_and_dwt_survive_disconnect_with_run_keepalive() {
    use engine::coresight::{
        dwt::{DWT_COMP0, DWT_FUNCTION_OFFSET, DWT_FUNCTION_READ},
        fpb::FP_COMP0,
    };
    use probe_api::ProbeBackendExt;
    let Some(mut rig) = Rig::with_target(&[], "leaf", None, true) else {
        return;
    };
    let placed = rig.ok(
        "setFunctionBreakpoints",
        json!({"breakpoints":[{"name":"leaf"}]}),
    );
    assert_eq!(placed["breakpoints"][0]["verified"], true);
    rig.ok(
        "haltd/watchpoint",
        json!({"action":"set","address":"0x20000100","size":4,"access":"write"}),
    );
    rig.start_run();
    rig.handle
        .call_blocking(Priority::P0, |p| {
            assert_ne!(p.read_u32(FP_COMP0)?, 0);
            assert_eq!(p.read_u32(DWT_COMP0)?, 0x2000_0100);
            // Simulated external debugger replaces both live slots after our last poll.
            p.write_u32(FP_COMP0, 0x0800_fc01)?;
            p.write_u32(DWT_COMP0, 0x2000_0200)?;
            p.write_u32(DWT_COMP0 + DWT_FUNCTION_OFFSET, DWT_FUNCTION_READ)
        })
        .unwrap()
        .unwrap();
    let disconnected = rig.ok("disconnect", json!({}));
    assert_eq!(disconnected["explicitRunKeptAlive"], true);
    let slots = rig
        .handle
        .call_blocking(Priority::P0, |p| {
            Ok::<_, ProbeError>((
                p.read_u32(FP_COMP0)?,
                p.read_u32(DWT_COMP0)?,
                p.read_u32(DWT_COMP0 + DWT_FUNCTION_OFFSET)?,
            ))
        })
        .unwrap()
        .unwrap();
    assert_eq!(slots, (0x0800_fc01, 0x2000_0200, DWT_FUNCTION_READ));
    eprintln!("preserved FPB and DWT {slots:x?}");
    rig.seal();
}

#[test]
fn pipelined_dap_configuration_is_serialized_but_run_control_is_not_queued() {
    let Some(mut rig) = flash(&[Point::Placed]) else {
        return;
    };
    rig.send(
        "setFunctionBreakpoints",
        json!({"breakpoints":[{"name":"leaf"}]}),
    );
    let first = rig.seq;
    rig.barrier(Point::Placed);
    rig.send("setExceptionBreakpoints", json!({"filters":[]}));
    let second = rig.seq;
    // Still blocked inside the actor: a queued continue must not run later.
    let reply = rig.request("continue", json!({}));
    assert_eq!(reply["success"], false);
    assert!(reply["message"].as_str().unwrap().contains("queued=false"));
    rig.release();
    for expected in [first, second] {
        let msg = rig.receive();
        assert_eq!(msg["request_seq"], expected, "{msg}");
        assert_eq!(msg["success"], true);
    }
    assert_eq!(rig.status()["phase"], "idle");
    assert!(!rig.ops().iter().any(|op| matches!(op, Op::Go { .. })));
    rig.ok("disconnect", json!({}));
}
