//! P0-06b: real DAP reader + controller + HTTP broker + engine + one actor.
//! A Cortex-M3 -O2 DWARF image supplies the lines and return address. MockProbe
//! advances NOPs; the test supplies a return PC for a natural detached hit.

mod p0_05_common;

mod stepping_common;

use haltd_session::broker::{BrokerPhase, FeedbackOutcome};
use probe_api::{actor::Priority, Reg};
use probe_mock::Op;
use serde_json::json;
use server::protocol::read_message;
use std::net::Shutdown;
use stepping_common::{Point, Rig};

#[test]
fn synchronous_cancel_and_seal_do_not_wait_for_the_actor_or_replay() {
    let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
        return;
    };
    rig.start_run();
    rig.ok("stepOut", json!({}));
    let step = rig.seq;
    rig.wait(Point::Running);
    let before = rig.ops();
    let phase = rig.preview.broker().phase();
    rig.conflicts();
    rig.seal();
    for command in [
        "next",
        "stepIn",
        "continue",
        "restart",
        "haltd/reload",
        "writeMemory",
        "setVariable",
        "setBreakpoints",
    ] {
        let reply = rig.request(command, json!({}));
        assert_eq!(reply["success"], false);
        assert!(
            reply["message"].as_str().unwrap().contains("queued=false"),
            "{reply}"
        );
    }
    assert_eq!(
        rig.request("cancel", json!({"requestId":step-1}))["success"],
        false
    );
    let accepted = rig.ok("cancel", json!({"requestId":step}));
    assert_eq!(accepted["haltdCancelRequested"], true);
    assert_eq!(rig.ops(), before);
    rig.release();
    rig.wait(Point::Clearing);
    let before = rig.ops();
    rig.conflicts();
    rig.ok("pause", json!({}));
    assert_eq!(rig.ops(), before);
    assert_eq!(rig.preview.broker().phase(), phase);
    assert!(rig.stops().is_empty());
    rig.release();
    rig.check_stop("pause");
    let calls = rig.controls();
    assert!(
        matches!(calls.as_slice(), [Op::Connect{..},Op::SetBp{addr,result:Ok(set)},Op::Go{..},
        Op::Halt{..},Op::ClearBp{handle,result:Ok(())}] if set==handle && *addr==rig.ret)
    );
    assert_eq!(rig.preview.broker().active_grants()[0].version, 0);
    assert!(rig.preview.broker().audit_log().iter().any(|e|
        matches!(e.outcome, FeedbackOutcome::Cancelled{op_id} if phase==BrokerPhase::Stepping{op_id})));
    rig.ok("disconnect", json!({}));
}

#[test]
fn pause_after_placement_skips_resume_and_does_not_poison_the_next_step() {
    let Some(mut rig) = Rig::new(&[Point::Placed]) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.wait(Point::Placed);
    rig.ok("pause", json!({}));
    rig.release();
    rig.check_stop("pause");
    assert!(
        matches!(rig.controls().as_slice(),[Op::Connect{..},Op::SetBp{result:Ok(set),..},
        Op::ClearBp{handle,..}] if set==handle)
    );
    for (cmd, id) in [("next", 3), ("stepIn", 4)] {
        rig.ok(cmd, json!({}));
        assert_eq!(rig.event("stopped")["reason"], "step");
        assert_eq!(rig.status()["activeStopId"], id);
    }
    assert_eq!(rig.stops(), [2, 3, 4]);
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|op| matches!(op, Op::Step { .. }))
            .count(),
        2
    );
    rig.ok("disconnect", json!({}));
}

#[test]
fn detached_pause_and_targeted_cancel_are_scoped_to_one_operation() {
    let Some(mut rig) = Rig::new(&[Point::Clearing]) else {
        return;
    };
    rig.start_run();
    rig.ok("stepOut", json!({}));
    let first = rig.seq;
    let phase = rig.preview.broker().phase();
    rig.event("continued");
    let status = rig.status();
    assert_eq!(status["phase"], "stepping");
    assert!(status["activeStopId"].is_null());
    assert_eq!(rig.preview.broker().phase(), phase);
    rig.conflicts();
    assert_eq!(rig.request("continue", json!({}))["success"], false);
    rig.ok("pause", json!({}));
    rig.wait(Point::Clearing);
    let before = rig.ops();
    rig.ok("cancel", json!({"requestId":first}));
    rig.seal();
    rig.conflicts();
    assert_eq!(rig.ops(), before);
    rig.release();
    rig.check_stop("pause");
    rig.ok("stepOut", json!({}));
    let second = rig.seq;
    assert_ne!(rig.preview.broker().phase(), phase);
    rig.event("continued");
    assert_eq!(
        rig.request("cancel", json!({"requestId":first}))["success"],
        false
    );
    assert_eq!(rig.status()["phase"], "stepping");
    rig.ok("cancel", json!({"requestId":second}));
    assert_eq!(rig.event("stopped")["reason"], "pause");
    rig.ok("pause", json!({}));
    assert_eq!(rig.status()["phase"], "idle");
    assert_eq!(rig.stops(), [2, 3]);
    assert_eq!(
        rig.controls()
            .iter()
            .filter(|op| matches!(op, Op::ClearBp { .. }))
            .count(),
        2
    );
    rig.ok("disconnect", json!({}));
}

#[test]
fn detached_natural_hit_racing_pause_reports_one_step() {
    let Some(mut rig) = Rig::new(&[Point::Clearing]) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.event("continued");
    let ret = rig.ret;
    rig.handle
        .call_blocking(Priority::P0, move |p| {
            p.write_core_reg(Reg::PC, ret)?;
            p.halt()
        })
        .unwrap()
        .unwrap();
    rig.wait(Point::Clearing);
    rig.ok("pause", json!({}));
    rig.release();
    rig.check_stop("step");
    assert!(matches!(
        rig.controls().as_slice(),
        [
            Op::Connect { .. },
            Op::SetBp { .. },
            Op::Go { .. },
            Op::Halt { .. },
            Op::ClearBp { .. }
        ]
    ));
    rig.ok("disconnect", json!({}));
}

#[test]
fn disconnect_and_eof_hold_ownership_through_cleanup_including_keepalive() {
    for eof in [false, true] {
        let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
            return;
        };
        rig.start_run();
        let stamp = rig.preview.broker().stamp();
        rig.ok("stepOut", json!({}));
        rig.wait(Point::Running);
        if eof {
            rig.socket.get_mut().shutdown(Shutdown::Write).unwrap();
            rig.release();
        } else {
            rig.release();
            rig.event("continued");
            rig.send("disconnect", json!({}));
        }
        rig.wait(Point::Clearing);
        assert_eq!(rig.preview.broker().stamp(), stamp);
        assert!(rig.preview.broker().owner().is_some());
        rig.conflicts();
        if eof {
            rig.seal();
        }
        rig.release();
        if !eof {
            let response = rig.response();
            assert_eq!(response["body"]["explicitRunKeptAlive"], true, "{response}");
        }
        assert!(read_message(&mut rig.socket).unwrap().is_none());
        assert!(rig.preview.broker().owner().is_none());
        assert_ne!(rig.preview.broker().stamp(), stamp);
        assert!(rig.preview.broker().active_grants().is_empty());
        assert_eq!(rig.preview.broker().phase(), BrokerPhase::Idle);
        assert!(rig.stops().is_empty());
        let ops = rig.controls();
        assert_eq!(
            ops.iter()
                .filter(|op| matches!(op, Op::ClearBp { .. }))
                .count(),
            1
        );
        assert!(matches!(ops.last(), Some(Op::Go { .. })));
        if !eof {
            assert!(rig.preview.has_explicit_run_keepalive());
            rig.seal();
        }
    }
}

#[test]
fn rejected_admission_keeps_the_stop_and_never_enters_the_engine() {
    let Some(mut rig) = Rig::new(&[]) else {
        return;
    };
    let reload = rig.preview.begin_reload().unwrap();
    let reply = rig.request("stepOut", json!({}));
    assert_eq!(reply["success"], false);
    assert_eq!(rig.status()["activeStopId"], 1);
    assert!(rig.stops().is_empty());
    assert!(matches!(rig.controls().as_slice(), [Op::Connect { .. }]));
    rig.preview
        .complete_reload(reload, rig.preview.broker().target(), vec![])
        .unwrap();
    rig.ok("disconnect", json!({}));
}

#[test]
fn o2_long_line_partial_escape_placement_unwinds_the_successful_prefix() {
    let Some(mut rig) = Rig::with_target(&[], "long_line", Some(1), false) else {
        return;
    };
    rig.ok("next", json!({}));
    rig.check_stop("pause");
    assert!(matches!(rig.controls().as_slice(), [Op::Connect{..},
        Op::SetBp{result:Ok(set),..},Op::ClearBp{handle,result:Ok(())}] if set==handle));
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|op| matches!(op, Op::Step { .. }))
            .count(),
        64
    );
    rig.ok("disconnect", json!({}));
}

#[test]
fn detached_cleanup_preserves_a_replaced_raw_comparator() {
    use engine::coresight::fpb::FP_COMP0;
    use probe_api::ProbeBackendExt;
    let Some(mut rig) = Rig::with_target(&[], "leaf", None, true) else {
        return;
    };
    rig.ok("stepOut", json!({}));
    rig.event("continued");
    let ret = rig.ret;
    let foreign = 0x0800_0f01;
    rig.handle
        .call_blocking(Priority::P0, move |p| {
            assert_eq!(p.read_u32(FP_COMP0)?, ret | 1);
            p.write_u32(FP_COMP0, foreign)
        })
        .unwrap()
        .unwrap();
    rig.ok("pause", json!({}));
    rig.check_stop("pause");
    let remaining = rig
        .handle
        .call_blocking(Priority::P0, |p| p.read_u32(FP_COMP0))
        .unwrap()
        .unwrap();
    assert_eq!(remaining, foreign);
    rig.ok("disconnect", json!({}));
}

#[test]
fn terminate_then_disconnect_does_not_repeat_cleanup_or_stop() {
    let Some(mut rig) = Rig::new(&[Point::Running, Point::Clearing]) else {
        return;
    };
    rig.start_run();
    rig.ok("stepOut", json!({}));
    rig.wait(Point::Running);
    rig.send("terminate", json!({}));
    rig.release();
    rig.wait(Point::Clearing);
    rig.conflicts();
    rig.release();
    assert_eq!(rig.response()["success"], true);
    rig.event("terminated");
    rig.ok("terminate", json!({}));
    rig.ok("disconnect", json!({}));
    assert_eq!(
        rig.events
            .iter()
            .filter(|m| m["event"] == "terminated")
            .count(),
        1
    );
    assert!(rig.stops().is_empty());
    assert_eq!(
        rig.controls()
            .iter()
            .filter(|op| matches!(op, Op::ClearBp { .. }))
            .count(),
        1
    );
    assert!(rig.preview.has_explicit_run_keepalive());
    rig.seal();
}

#[test]
fn instruction_step_enters_once_and_rejects_unknown_granularity() {
    let Some(mut rig) = Rig::new(&[]) else { return };
    let bad = rig.request("stepIn", json!({"granularity":"unknown"}));
    assert_eq!(bad["success"], false);
    assert!(!rig.ops().iter().any(|op| matches!(op, Op::Step { .. })));
    rig.ok("stepIn", json!({"granularity":"instruction"}));
    rig.event("stopped");
    rig.check_stop("step");
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|op| matches!(op, Op::Step { .. }))
            .count(),
        1
    );
}
