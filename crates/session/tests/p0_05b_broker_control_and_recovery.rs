//! P0-05b tests: approval lifecycle, stepping/reload/recovery, cancel, and bypass audit.

mod broker_common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use haltd_session::broker::{
    ApprovalDecision, BrokerPhase, ControlIntentKind, ControlIntentRequest, DenyCode,
    FeedbackOutcome, ParamGrantSpec, ParamPlaceSpec, ParamWriteRequest, RequestId, TargetIdentity,
    UnprotectedEntry,
};

use broker_common::{agent, cli, dap, grant_pid_kp, setup_broker, webui, MMIO_ADDR, MS, RAM_BASE};

#[test]
fn agent_control_intent_approval_lifecycle_and_role_isolation() {
    let (broker, clock) = setup_broker();

    // Agent NEVER acquires primary control, even when vacant.
    let agent_claim = broker.claim_control(RequestId(1), agent(), "agent tries claim");
    assert!(matches!(
        agent_claim.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RoleForbidden,
            ..
        }
    ));
    assert_eq!(broker.owner(), None);

    // Explicit CLI control may claim when vacant, then release for DAP.
    assert_eq!(
        broker
            .claim_control(RequestId(2), cli(), "cli vacant")
            .outcome,
        FeedbackOutcome::ControlClaimed
    );
    assert_eq!(
        broker.release_control(RequestId(3), cli(), "done").outcome,
        FeedbackOutcome::ControlReleased
    );
    assert_eq!(
        broker
            .claim_control(RequestId(4), dap(), "dap attach")
            .outcome,
        FeedbackOutcome::ControlClaimed
    );
    // DAP cannot hand off primary control to Agent.
    let bad_handoff = broker.handoff_control(RequestId(5), dap(), agent(), "forbidden");
    assert!(matches!(
        bad_handoff.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RoleForbidden,
            ..
        }
    ));

    let stamp = broker.stamp();
    let hw_calls = Arc::new(AtomicUsize::new(0));

    // Request #1: PendingApproval (0 hw calls), Agent cannot self-approve, DAP denies (0 hw calls).
    let pending1 = broker.request_control_intent(ControlIntentRequest {
        request_id: RequestId(20),
        requester: agent(),
        stamp,
        intent: ControlIntentKind::Reset { halt: true },
        ttl_ns: 50_000_000,
        reason: "reset after fault".into(),
    });
    let approval1 = match pending1.outcome {
        FeedbackOutcome::PendingApproval { approval_id, .. } => approval_id,
        other => panic!("expected PendingApproval, got {other:?}"),
    };
    assert_eq!(hw_calls.load(Ordering::SeqCst), 0);

    let self_approve =
        broker.decide_approval(agent(), approval1, ApprovalDecision::Approve, |_| {
            hw_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    assert!(matches!(
        self_approve.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::NotController,
            ..
        }
    ));
    assert_eq!(hw_calls.load(Ordering::SeqCst), 0);

    let denied1 = broker.decide_approval(
        dap(),
        approval1,
        ApprovalDecision::Deny {
            reason: "motor spinning".into(),
        },
        |_| {
            hw_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert_eq!(denied1.request_id, RequestId(20));
    assert!(matches!(
        denied1.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::OperatorDenied,
            ..
        }
    ));
    assert_eq!(hw_calls.load(Ordering::SeqCst), 0);

    // Request #2: Approved -> executes ONCE and emits sync notification; replay fails.
    let pending2 = broker.request_control_intent(ControlIntentRequest {
        request_id: RequestId(21),
        requester: agent(),
        stamp,
        intent: ControlIntentKind::Reset { halt: true },
        ttl_ns: 50_000_000,
        reason: "motor stopped; safe reset".into(),
    });
    let approval2 = match pending2.outcome {
        FeedbackOutcome::PendingApproval { approval_id, .. } => approval_id,
        other => panic!("expected PendingApproval, got {other:?}"),
    };
    let approved2 = broker.decide_approval(dap(), approval2, ApprovalDecision::Approve, |intent| {
        assert_eq!(intent, ControlIntentKind::Reset { halt: true });
        hw_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_eq!(approved2.request_id, RequestId(21));
    assert_eq!(
        approved2.outcome,
        FeedbackOutcome::ControlExecuted {
            intent: ControlIntentKind::Reset { halt: true },
            approval_id: Some(approval2),
            synced_to_controller: true,
        }
    );
    assert_eq!(hw_calls.load(Ordering::SeqCst), 1);
    assert_eq!(broker.sync_notifications().len(), 1);
    assert_eq!(broker.sync_notifications()[0].request_id, RequestId(21));

    // Re-approving consumed approval -> 0 extra hw calls.
    let replay = broker.decide_approval(dap(), approval2, ApprovalDecision::Approve, |_| {
        hw_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert!(matches!(
        replay.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::ApprovalNotFound,
            ..
        }
    ));
    assert_eq!(hw_calls.load(Ordering::SeqCst), 1);

    // Request #3: Expires before DAP decides -> 0 hw calls.
    let pending3 = broker.request_control_intent(ControlIntentRequest {
        request_id: RequestId(22),
        requester: agent(),
        stamp,
        intent: ControlIntentKind::Halt,
        ttl_ns: 30_000_000,
        reason: "pause".into(),
    });
    let approval3 = match pending3.outcome {
        FeedbackOutcome::PendingApproval { approval_id, .. } => approval_id,
        other => panic!("expected PendingApproval, got {other:?}"),
    };
    clock.advance(40 * MS).unwrap();
    let expired3 = broker.decide_approval(dap(), approval3, ApprovalDecision::Approve, |_| {
        hw_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_eq!(
        expired3.outcome,
        FeedbackOutcome::Expired {
            grant_id: None,
            approval_id: Some(approval3),
        }
    );
    assert_eq!(hw_calls.load(Ordering::SeqCst), 1);

    // Request #4: Handoff to CLI revokes pending approval and rejects old generation.
    let pending4 = broker.request_control_intent(ControlIntentRequest {
        request_id: RequestId(23),
        requester: agent(),
        stamp,
        intent: ControlIntentKind::Go,
        ttl_ns: 50_000_000,
        reason: "resume".into(),
    });
    let approval4 = match pending4.outcome {
        FeedbackOutcome::PendingApproval { approval_id, .. } => approval_id,
        other => panic!("expected PendingApproval, got {other:?}"),
    };
    let handoff = broker.handoff_control(RequestId(24), dap(), cli(), "hand off to cli");
    assert!(handoff.handoff_occurred);
    assert!(broker.pending_approvals().is_empty());
    let stale_decide = broker.decide_approval(cli(), approval4, ApprovalDecision::Approve, |_| {
        hw_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert!(matches!(
        stale_decide.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::ApprovalNotFound,
            ..
        }
    ));
    let stale_intent = broker.request_control_intent(ControlIntentRequest {
        request_id: RequestId(25),
        requester: agent(),
        stamp, // old generation!
        intent: ControlIntentKind::Go,
        ttl_ns: 50_000_000,
        reason: "stale gen".into(),
    });
    assert!(matches!(
        stale_intent.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::StaleGeneration,
            ..
        }
    ));
    assert_eq!(hw_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn stepping_reload_recovery_cancel_bypass_and_audit_trail() {
    let (broker, clock) = setup_broker();
    broker.claim_control(RequestId(1), dap(), "F5");
    broker.publish_value("g_pid.kp", 1.25);
    let stamp_v1 = broker.stamp();
    let grant_v1 = grant_pid_kp(&broker, 2);

    // Forbidden placement kinds rejected at grant time (not an address whitelist!).
    for (req_id, place, expected_code) in [
        (
            3,
            ParamPlaceSpec::RawHexAddress {
                addr: RAM_BASE,
                size_bytes: 4,
            },
            DenyCode::UnsupportedPlace,
        ),
        (
            4,
            ParamPlaceSpec::Bitfield {
                addr: RAM_BASE,
                bit_offset: 2,
                bit_size: 3,
            },
            DenyCode::UnsupportedPlace,
        ),
        (
            5,
            ParamPlaceSpec::DynamicPointer {
                expr_addr: RAM_BASE + 8,
            },
            DenyCode::UnsupportedPlace,
        ),
        (
            6,
            ParamPlaceSpec::Mmio {
                addr: MMIO_ADDR,
                size_bytes: 4,
            },
            DenyCode::ForbiddenRegion,
        ),
    ] {
        let fb = broker.grant_param(
            RequestId(req_id),
            dap(),
            ParamGrantSpec {
                grantee: webui(),
                symbol: "bad".into(),
                type_name: "u32".into(),
                place,
                min_value: 0.0,
                max_value: 100.0,
                min_interval_ns: 1_000_000,
                ttl_ns: 10_000_000,
                initial_value: None,
            },
            "reject unsafe place",
        );
        assert!(matches!(
            fb.outcome,
            FeedbackOutcome::Denied { code, .. } if code == expected_code
        ));
    }

    // Conflict during Stepping -> immediately rejected (queued=false), 0 driver calls, out-of-band cancel works.
    let op_id = broker.begin_stepping(&dap()).expect("begin step");
    let driver_writes = Arc::new(AtomicUsize::new(0));
    let step_conflict = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(10),
            requester: webui(),
            stamp: stamp_v1,
            grant_id: grant_v1,
            value: 2.0,
            expected_version: 0,
            reason: "conflict during step".into(),
        },
        |_, _, _, _| {
            driver_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        step_conflict.outcome,
        FeedbackOutcome::Busy {
            phase: BrokerPhase::Stepping { .. },
            queued: false,
            ..
        }
    ));
    assert_eq!(driver_writes.load(Ordering::SeqCst), 0);

    let cancel_calls = Arc::new(AtomicUsize::new(0));
    let agent_cancel = broker.cancel_operation(RequestId(11), agent(), op_id, "hijack", |_| {
        cancel_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert!(matches!(
        agent_cancel.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::NotController,
            ..
        }
    ));
    let owner_cancel = broker.cancel_operation(RequestId(12), dap(), op_id, "user pause", |id| {
        assert_eq!(id, op_id);
        cancel_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_eq!(owner_cancel.outcome, FeedbackOutcome::Cancelled { op_id });
    assert_eq!(cancel_calls.load(Ordering::SeqCst), 1);
    broker.end_stepping(&dap(), op_id).expect("end step");
    assert_eq!(driver_writes.load(Ordering::SeqCst), 0); // zero delayed replay!

    // Reload sets flash_blocked=true and immediately revokes old grants before flash side effects.
    let op = broker.begin_reload(&dap()).expect("begin reload");
    assert_eq!(
        broker.phase(),
        BrokerPhase::Reloading {
            op_id: op,
            flash_blocked: true
        }
    );
    assert!(broker.active_grants().is_empty());
    let during_reload = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(13),
            requester: webui(),
            stamp: stamp_v1,
            grant_id: grant_v1,
            value: 3.0,
            expected_version: 0,
            reason: "write during reload".into(),
        },
        |_, _, _, _| {
            driver_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        during_reload.outcome,
        FeedbackOutcome::Busy {
            phase: BrokerPhase::Reloading {
                flash_blocked: true,
                ..
            },
            queued: false,
            ..
        }
    ));

    let stamp_v2 = broker
        .complete_reload(
            &dap(),
            op,
            TargetIdentity::new("STM32H723VG", "fw-digest-v2"),
            None,
        )
        .expect("complete reload");
    assert_ne!(stamp_v2.generation, stamp_v1.generation);

    // Old grant remains dead on new firmware; old published value is marked stale with v1 digest.
    let stale_after_reload = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(14),
            requester: webui(),
            stamp: stamp_v1,
            grant_id: grant_v1,
            value: 3.0,
            expected_version: 0,
            reason: "old grant after reload".into(),
        },
        |_, _, _, _| {
            driver_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        stale_after_reload.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::GrantNotFound,
            ..
        }
    ));
    let old_pub = broker.read_published(RequestId(15), cli(), "g_pid.kp");
    assert!(matches!(
        old_pub.outcome,
        FeedbackOutcome::PublishedRead {
            stale: true,
            ref value_firmware_digest,
            ..
        } if value_firmware_digest.as_ref() == "fw-digest-v1"
    ));

    // Bypass rejection records audit trail with zero hardware calls.
    for (req_id, entry) in [
        (16, UnprotectedEntry::RawAddressWrite),
        (17, UnprotectedEntry::BitfieldWrite),
        (18, UnprotectedEntry::RttDownlinkWrite),
    ] {
        let fb = broker.reject_unprotected_entry(RequestId(req_id), webui(), entry, "legacy call");
        assert!(matches!(
            fb.outcome,
            FeedbackOutcome::Denied {
                code: DenyCode::UnprotectedEntryDisabled,
                ..
            }
        ));
    }

    // Uncertain write failure latches RecoveryRequired with 0 automatic retries.
    let grant_v2 = grant_pid_kp(&broker, 19);
    clock.advance(20 * MS).unwrap();
    let lost_ack = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(20),
            requester: webui(),
            stamp: stamp_v2,
            grant_id: grant_v2,
            value: 2.0,
            expected_version: 0,
            reason: "lost write ACK".into(),
        },
        |_, _, _, _| {
            driver_writes.fetch_add(1, Ordering::SeqCst);
            Err("SWD transfer timeout".to_owned())
        },
    );
    assert!(matches!(
        lost_ack.outcome,
        FeedbackOutcome::RecoveryRequired { .. }
    ));
    assert_eq!(driver_writes.load(Ordering::SeqCst), 1); // no automatic retry!
    assert!(broker.active_grants().is_empty());

    // Agent cannot clear recovery; DAP with verified target identity can.
    let bad_recover = broker.complete_recovery(
        RequestId(21),
        agent(),
        broker.stamp(),
        TargetIdentity::new("STM32H723VG", "fw-digest-v2"),
        "agent recover",
    );
    assert!(matches!(
        bad_recover.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RoleForbidden,
            ..
        }
    ));
    let ok_recover = broker.complete_recovery(
        RequestId(22),
        dap(),
        broker.stamp(),
        TargetIdentity::new("STM32H723VG", "fw-digest-v2"),
        "verified MCU UID and firmware",
    );
    assert_eq!(ok_recover.outcome, FeedbackOutcome::ControlClaimed);
    assert_eq!(broker.phase(), BrokerPhase::Idle);

    // Every request is traceable in the audit log with request_id, requester, and reason.
    let audit = broker.audit_log();
    assert!(audit.iter().any(|e| e.request_id == RequestId(16)
        && e.operation.as_ref() == "raw_address_write"
        && e.reason.as_ref() == "legacy call"));
    assert!(audit.iter().any(|e| e.request_id == RequestId(20)
        && matches!(e.outcome, FeedbackOutcome::RecoveryRequired { .. })));
}

#[test]
fn pre_exec_catches_stepping_panic_fails_closed_and_owner_control_syncs() {
    let (broker, _clock) = setup_broker();
    broker.claim_control(RequestId(1), dap(), "F5");
    let stamp = broker.stamp();
    let grant_id = grant_pid_kp(&broker, 2);
    let writes = Arc::new(AtomicUsize::new(0));

    // Pre-execution re-check catches Stepping started after admission -> 0 driver writes.
    let admitted_step = broker
        .admit_param_write(ParamWriteRequest {
            request_id: RequestId(3),
            requester: webui(),
            stamp,
            grant_id,
            value: 1.5,
            expected_version: 0,
            reason: "raced with step".into(),
        })
        .expect("admitted before step");
    let op_id = broker.begin_stepping(&dap()).expect("begin step");
    let blocked_by_step = broker.execute_admitted_param_write(admitted_step, |_, _, _, _| {
        writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert!(matches!(
        blocked_by_step.outcome,
        FeedbackOutcome::Busy {
            phase: BrokerPhase::Stepping { .. },
            queued: false,
            ..
        }
    ));
    broker.end_stepping(&dap(), op_id).expect("end step");
    assert_eq!(writes.load(Ordering::SeqCst), 0);

    // Owner direct control executes once and records sync notification.
    let ctl_calls = Arc::new(AtomicUsize::new(0));
    let owner_halt = broker.execute_owner_control(
        RequestId(4),
        dap(),
        stamp,
        ControlIntentKind::Halt,
        "DAP pause",
        |intent| {
            assert_eq!(intent, ControlIntentKind::Halt);
            ctl_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert_eq!(
        owner_halt.outcome,
        FeedbackOutcome::ControlExecuted {
            intent: ControlIntentKind::Halt,
            approval_id: None,
            synced_to_controller: true,
        }
    );
    assert_eq!(ctl_calls.load(Ordering::SeqCst), 1);
    assert_eq!(broker.sync_notifications().len(), 1);

    // Driver panic inside write_param fails closed into RecoveryRequired and unlocks I/O fence.
    let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = broker.write_param(
            ParamWriteRequest {
                request_id: RequestId(7),
                requester: webui(),
                stamp,
                grant_id,
                value: 2.0,
                expected_version: 0,
                reason: "panic test".into(),
            },
            |_, _, _, _| panic!("simulated driver crash"),
        );
    }));
    assert!(panic_res.is_err());
    assert!(matches!(
        broker.phase(),
        BrokerPhase::RecoveryRequired { .. }
    ));
    assert!(broker.active_grants().is_empty());
    assert_eq!(broker.owner(), None);
}

#[test]
fn recovery_and_both_reload_receipts_are_bound_to_their_original_operation() {
    let (broker, _) = setup_broker();
    let target = broker.target().with_uid(Some([7; 12]));
    broker.bind_target(target.clone(), vec![]);
    broker.claim_control(RequestId(100), dap(), "F5");
    let grant = grant_pid_kp(&broker, 101);
    let old = broker.stamp();
    let admitted = broker
        .admit_param_write(ParamWriteRequest {
            request_id: RequestId(102),
            requester: webui(),
            stamp: old,
            grant_id: grant,
            value: 2.0,
            expected_version: 0,
            reason: "sent before loss".into(),
        })
        .unwrap();
    let lost_op = broker.begin_reload(&dap()).unwrap();
    assert!(broker.transport_lost("lost during program"));
    let loss = broker.stamp();
    let swapped = target.clone().with_uid(Some([8; 12]));
    // Neither a new attach nor a matching part number can launder an old session.
    broker.bind_target(swapped.clone(), vec![]);
    assert_eq!(broker.target(), target);
    for (stamp, identity) in [
        (old, target.clone()),
        (loss, swapped),
        (
            loss,
            TargetIdentity::new("STM32H723VG", "other").with_uid(Some([7; 12])),
        ),
        (loss, target.clone().with_uid(None)),
    ] {
        let denied =
            broker.complete_recovery(RequestId(103), dap(), stamp, identity, "wrong evidence");
        assert!(matches!(denied.outcome, FeedbackOutcome::Denied { .. }));
        assert_eq!(broker.stamp(), loss);
        assert!(broker.owner().is_none());
        assert!(matches!(
            broker.phase(),
            BrokerPhase::RecoveryRequired { .. }
        ));
    }
    let recovered = broker.complete_recovery(
        RequestId(104),
        dap(),
        loss,
        target.clone(),
        "verified original UID, halted state, image and transaction",
    );
    assert_eq!(recovered.outcome, FeedbackOutcome::ControlClaimed);
    let fresh = broker.stamp();
    // The digest can be the same after an explicit recovery. Prior samples
    // still belong to the displaced hardware generation.
    let cached = broker.read_published(RequestId(105), cli(), "g_pid.kp");
    assert!(matches!(
        cached.outcome,
        FeedbackOutcome::PublishedRead { stale: true, .. }
    ));
    let new_op = broker.begin_reload(&dap()).unwrap();
    assert_ne!(lost_op, new_op);
    assert!(!broker.fail_reload(lost_op, "delayed negative ACK"));
    assert!(matches!(
        broker.complete_reload(&dap(), lost_op, target.clone(), None),
        Err(haltd_session::SessionError::StaleOperation)
    ));
    assert_eq!(broker.stamp(), fresh);
    assert_eq!(
        broker.phase(),
        BrokerPhase::Reloading {
            op_id: new_op,
            flash_blocked: true
        }
    );
    let next = TargetIdentity::new("STM32H723VG", "next").with_uid(Some([7; 12]));
    let committed = broker
        .complete_reload(&dap(), new_op, next.clone(), None)
        .unwrap();
    assert_eq!(broker.target(), next);
    let late =
        broker.execute_admitted_param_write(admitted, |_, _, _, _| panic!("late write replayed"));
    assert!(matches!(late.outcome, FeedbackOutcome::Denied { .. }));
    assert!(!broker.fail_reload(new_op, "duplicate failure"));
    assert!(broker
        .complete_reload(&dap(), new_op, target, None)
        .is_err());
    assert_eq!(broker.stamp(), committed);
    assert_eq!(broker.phase(), BrokerPhase::Idle);
    assert!(broker.active_grants().is_empty());
}

#[test]
fn reload_cannot_commit_a_different_device_or_unverified_digest() {
    let (broker, _) = setup_broker();
    let target = broker.target().with_uid(Some([7; 12]));
    broker.bind_target(target.clone(), vec![]);
    broker.claim_control(RequestId(1), dap(), "F5");
    for replacement in [
        target.clone().with_uid(Some([9; 12])),
        TargetIdentity::new("STM32H723VG", "").with_uid(Some([7; 12])),
        TargetIdentity::new("STM32F103C8", "v2").with_uid(Some([7; 12])),
    ] {
        let op = broker.begin_reload(&dap()).unwrap();
        assert!(matches!(
            broker.complete_reload(&dap(), op, replacement, None),
            Err(haltd_session::SessionError::RecoveryRequired(_))
        ));
        assert!(broker.owner().is_none());
        assert_eq!(broker.target(), target);
        let result = broker.complete_recovery(
            RequestId(2),
            dap(),
            broker.stamp(),
            target.clone(),
            "original verified",
        );
        assert_eq!(result.outcome, FeedbackOutcome::ControlClaimed);
    }
}
