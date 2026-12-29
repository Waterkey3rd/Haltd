//! M4 / P1-02 integration tests for official controlled Tool transactions,
//! explicit approval, bounded steps, out-of-band cancel, process-exit quarantine,
//! disconnect/target-change zero-retry, and offline help consistency.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use haltd_contracts::ManualClock;
use haltd_session::broker::{
    ApprovalDecision, BrokerPhase, ClientRole, ControlBroker, DenyCode, FeedbackOutcome,
    ParamPlaceSpec, RamRange, ReadBudget, RequestId, Requester, TargetIdentity, ToolApprovalId,
    ToolOutcome, ToolStepRequest, ToolTransactionRequest,
};
use haltd_session::tool_spec::{official_safe_param_sweep_manifest, OFFICIAL_SAFE_PARAM_SWEEP_ID};

fn setup_broker() -> (ControlBroker, Arc<ManualClock>, Requester, Requester) {
    let clock = Arc::new(ManualClock::new(1_000_000_000));
    let target = TargetIdentity::new("STM32F103C8", "fw-blake3-v1").with_uid(Some([7u8; 12]));
    let broker = ControlBroker::with_clock(
        target,
        vec![RamRange::new(0x2000_0000, 20 * 1024)],
        ReadBudget::default(),
        Arc::clone(&clock) as Arc<dyn haltd_contracts::Clock>,
    )
    .unwrap();
    let dap = Requester::new("dap-1", ClientRole::Dap);
    let cli = Requester::new("cli-tool", ClientRole::Cli);
    let claim = broker.claim_control(RequestId(1), dap.clone(), "dap attach");
    assert_eq!(claim.outcome, FeedbackOutcome::ControlClaimed);
    (broker, clock, dap, cli)
}

fn valid_req(
    broker: &ControlBroker,
    requester: &Requester,
    req_id: u64,
    place: ParamPlaceSpec,
) -> ToolTransactionRequest {
    ToolTransactionRequest {
        request_id: RequestId(req_id),
        requester: requester.clone(),
        stamp: broker.stamp(),
        tool_id: Arc::from(OFFICIAL_SAFE_PARAM_SWEEP_ID),
        symbol: Arc::from("g_pid.kp"),
        type_name: Arc::from("f32"),
        place,
        min_value: 0.0,
        max_value: 10.0,
        min_interval_ns: 10_000_000,
        max_steps: 5,
        ttl_ns: 5_000_000_000,
        safe_restore_value: Some(1.0),
        reason: Arc::from("controlled PID step sweep"),
    }
}

#[test]
fn p1_02_manifest_and_offline_help_consistency_and_no_raw_write() {
    let manifest = official_safe_param_sweep_manifest();
    assert!(manifest.raw_memory_write_disabled);
    assert!(manifest.controller_bypass_disabled);
    let help = manifest.render_help();
    manifest.verify_help_text(&help).unwrap();

    // Tampered help advertising arbitrary address writes or omitting non-guarantees must fail check.
    let bad = format!("{help}\nTip: write arbitrary address 0x20000000 directly.");
    let errs = manifest.verify_help_text(&bad).unwrap_err();
    assert!(!errs.is_empty());
}

#[test]
fn p1_02_tool_explicit_approval_bounded_steps_safe_restore_and_denial_zero_calls() {
    let (broker, clock, dap, cli) = setup_broker();
    let hw_writes = AtomicUsize::new(0);

    // 1. Reject raw hex address, MMIO, bitfield, dynamic pointer, and unknown tools (0 HW calls).
    for bad_place in [
        ParamPlaceSpec::RawHexAddress {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
        ParamPlaceSpec::Mmio {
            addr: 0x4001_0000,
            size_bytes: 4,
        },
        ParamPlaceSpec::Bitfield {
            addr: 0x2000_0010,
            bit_offset: 0,
            bit_size: 3,
        },
        ParamPlaceSpec::DynamicPointer {
            expr_addr: 0x2000_0020,
        },
    ] {
        let fb = broker.request_tool_transaction(valid_req(&broker, &cli, 10, bad_place));
        assert!(matches!(fb.outcome, ToolOutcome::Denied { .. }), "{fb:?}");
    }

    let mut unknown = valid_req(
        &broker,
        &cli,
        11,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    );
    unknown.tool_id = Arc::from("thirdparty.unregistered_writer");
    let fb = broker.request_tool_transaction(unknown);
    assert!(matches!(
        fb.outcome,
        ToolOutcome::Denied {
            code: DenyCode::InvalidRequest,
            ..
        }
    ));

    // 2. Denied request executes zero hardware calls.
    let pending = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        12,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval { approval_id, .. } = pending.outcome else {
        panic!("expected pending approval, got {pending:?}");
    };
    let denied = broker.decide_tool_transaction(
        dap.clone(),
        approval_id,
        ApprovalDecision::Deny {
            reason: Arc::from("not safe now"),
        },
    );
    assert!(matches!(
        denied.outcome,
        ToolOutcome::Denied {
            code: DenyCode::OperatorDenied,
            ..
        }
    ));
    assert_eq!(broker.phase(), BrokerPhase::Idle);

    // 3. Explicit approval enters ToolTransaction, blocks competing claims without queueing.
    let pending2 = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        13,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval { approval_id, .. } = pending2.outcome else {
        panic!("expected pending approval");
    };
    let started =
        broker.decide_tool_transaction(dap.clone(), approval_id, ApprovalDecision::Approve);
    let ToolOutcome::TransactionStarted { op_id, .. } = started.outcome else {
        panic!("expected started, got {started:?}");
    };
    assert!(matches!(
        broker.phase(),
        BrokerPhase::ToolTransaction { op_id: active } if active == op_id
    ));

    // Competing handoff is rejected immediately (queued = false).
    let competing = broker.handoff_control(RequestId(14), dap.clone(), cli.clone(), "busy check");
    assert!(matches!(
        competing.outcome,
        FeedbackOutcome::Busy { queued: false, .. }
    ));

    // Out-of-range value rejected with zero hardware write.
    let oor = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(15),
            requester: cli.clone(),
            stamp: broker.stamp(),
            op_id,
            value: 99.0,
            reason: Arc::from("out of range"),
        },
        |_, _, _, _| {
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        oor.outcome,
        ToolOutcome::Denied {
            code: DenyCode::OutOfRange,
            ..
        }
    ));
    assert_eq!(hw_writes.load(Ordering::SeqCst), 0);

    // Bounded valid step commits once.
    let step1 = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(16),
            requester: cli.clone(),
            stamp: broker.stamp(),
            op_id,
            value: 2.5,
            reason: Arc::from("step 1"),
        },
        |addr, sz, ty, val| {
            assert_eq!(addr, 0x2000_0010);
            assert_eq!(sz, 4);
            assert_eq!(ty, "f32");
            assert!((val - 2.5).abs() < 1e-9);
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        step1.outcome,
        ToolOutcome::StepCommitted { step_index: 1, .. }
    ));
    assert_eq!(hw_writes.load(Ordering::SeqCst), 1);

    // Immediate second step within min_interval_ns is rate-limited (0 HW write).
    let rate_lim = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(17),
            requester: cli.clone(),
            stamp: broker.stamp(),
            op_id,
            value: 3.0,
            reason: Arc::from("too fast"),
        },
        |_, _, _, _| {
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        rate_lim.outcome,
        ToolOutcome::Denied {
            code: DenyCode::RateLimited,
            ..
        }
    ));
    assert_eq!(hw_writes.load(Ordering::SeqCst), 1);

    // Advance clock past interval, step 2 commits, then clean finish restores safe_restore_value=1.0.
    clock.advance(Duration::from_millis(20)).unwrap();
    let step2 = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(18),
            requester: cli.clone(),
            stamp: broker.stamp(),
            op_id,
            value: 3.0,
            reason: Arc::from("step 2"),
        },
        |_, _, _, _| {
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        step2.outcome,
        ToolOutcome::StepCommitted { step_index: 2, .. }
    ));

    let finished =
        broker.finish_tool_transaction(RequestId(19), cli, op_id, true, |_addr, _sz, _ty, val| {
            assert!((val - 1.0).abs() < 1e-9);
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    assert_eq!(
        finished.outcome,
        ToolOutcome::TransactionFinished {
            op_id,
            steps_executed: 2,
            restored_safe_value: Some(1.0),
        }
    );
    assert_eq!(hw_writes.load(Ordering::SeqCst), 3);
    assert_eq!(broker.phase(), BrokerPhase::Idle);
}

#[test]
fn p1_02_tool_cancel_stops_future_steps_and_reports_started_writes_not_undone() {
    let (broker, clock, dap, cli) = setup_broker();
    let hw_writes = AtomicUsize::new(0);

    let pending = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        20,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval { approval_id, .. } = pending.outcome else {
        panic!("expected pending");
    };
    let ToolOutcome::TransactionStarted { op_id, .. } = broker
        .decide_tool_transaction(dap.clone(), approval_id, ApprovalDecision::Approve)
        .outcome
    else {
        panic!("expected started");
    };

    let _ = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(21),
            requester: cli.clone(),
            stamp: broker.stamp(),
            op_id,
            value: 4.0,
            reason: Arc::from("step 1"),
        },
        |_, _, _, _| {
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );

    // Out-of-band cancel by primary controller explicitly states started writes were NOT undone.
    let cancelled =
        broker.cancel_tool_transaction(RequestId(22), dap.clone(), op_id, "operator abort");
    assert_eq!(
        cancelled.outcome,
        ToolOutcome::Cancelled {
            op_id,
            steps_executed: 1,
            mutations_started: 1,
            already_started_actions_not_undone: true,
        }
    );

    // Subsequent step must fail cleanly with 0 additional HW writes.
    clock.advance(Duration::from_millis(20)).unwrap();
    let blocked = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(23),
            requester: cli,
            stamp: broker.stamp(),
            op_id,
            value: 5.0,
            reason: Arc::from("post-cancel step"),
        },
        |_, _, _, _| {
            hw_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        blocked.outcome,
        ToolOutcome::Denied {
            code: DenyCode::StaleOperation,
            ..
        }
    ));
    assert_eq!(hw_writes.load(Ordering::SeqCst), 1);

    // Clean finish exits back to Idle without claiming undo.
    let done =
        broker.finish_tool_transaction(RequestId(24), dap, op_id, false, |_, _, _, _| Ok(()));
    assert!(matches!(
        done.outcome,
        ToolOutcome::TransactionFinished { .. }
    ));
    assert_eq!(broker.phase(), BrokerPhase::Idle);
}

#[test]
fn p1_02_tool_process_exit_before_vs_after_mutation_and_recovery_reverification() {
    let (broker, _clock, dap, cli) = setup_broker();

    // Case A: Tool process exits BEFORE any hardware mutation -> clean Idle.
    let p1 = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        30,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval {
        approval_id: a1, ..
    } = p1.outcome
    else {
        panic!("expected pending");
    };
    let ToolOutcome::TransactionStarted { op_id: op1, .. } = broker
        .decide_tool_transaction(dap.clone(), a1, ApprovalDecision::Approve)
        .outcome
    else {
        panic!("expected started");
    };
    assert!(broker
        .on_tool_requester_exit(&dap, "other process exited")
        .is_none());
    assert_eq!(broker.active_tool_summary().unwrap().op_id, op1);
    let clean_exit = broker
        .on_tool_requester_exit(&cli, "client EOF before step")
        .unwrap();
    assert!(matches!(
        clean_exit.outcome,
        ToolOutcome::ProcessExitClean { .. }
    ));
    assert_eq!(broker.phase(), BrokerPhase::Idle);

    // Case B: Tool process crashes AFTER 1 hardware mutation -> MUST latch RecoveryRequired!
    let p2 = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        32,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval {
        approval_id: a2, ..
    } = p2.outcome
    else {
        panic!("expected pending");
    };
    let ToolOutcome::TransactionStarted { op_id: op2, .. } = broker
        .decide_tool_transaction(dap.clone(), a2, ApprovalDecision::Approve)
        .outcome
    else {
        panic!("expected started");
    };
    let _ = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(33),
            requester: cli.clone(),
            stamp: broker.stamp(),
            op_id: op2,
            value: 3.5,
            reason: Arc::from("mutation started"),
        },
        |_, _, _, _| Ok(()),
    );

    let crash = broker.on_tool_process_exit(RequestId(34), op2, "SIGKILL mid-sweep");
    assert!(matches!(
        crash.outcome,
        ToolOutcome::RecoveryRequired { .. }
    ));
    assert!(matches!(
        broker.phase(),
        BrokerPhase::RecoveryRequired { .. }
    ));

    // Any retry attempt while quarantined is refused with zero HW calls.
    let retry_writes = AtomicUsize::new(0);
    let retry = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(35),
            requester: cli,
            stamp: broker.stamp(),
            op_id: op2,
            value: 1.0,
            reason: Arc::from("must not retry"),
        },
        |_, _, _, _| {
            retry_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        retry.outcome,
        ToolOutcome::RecoveryRequired { .. }
    ));
    assert_eq!(retry_writes.load(Ordering::SeqCst), 0);

    // Recovery fails with wrong UID, succeeds only with exact verified device + UID + firmware.
    let wrong_target = TargetIdentity::new("STM32F103C8", "fw-blake3-v1").with_uid(Some([9u8; 12]));
    let bad_rec = broker.complete_recovery(
        RequestId(36),
        dap.clone(),
        broker.stamp(),
        wrong_target,
        "wrong board",
    );
    assert!(matches!(bad_rec.outcome, FeedbackOutcome::Denied { .. }));

    let exact_target = TargetIdentity::new("STM32F103C8", "fw-blake3-v1").with_uid(Some([7u8; 12]));
    let good_rec = broker.complete_recovery(
        RequestId(37),
        dap,
        broker.stamp(),
        exact_target,
        "verified board & firmware",
    );
    assert_eq!(good_rec.outcome, FeedbackOutcome::ControlClaimed);
    assert_eq!(broker.phase(), BrokerPhase::Idle);
}

#[test]
fn p1_02_tool_write_error_disconnect_and_target_change_never_retry() {
    let (broker, _clock, dap, cli) = setup_broker();

    // 1. Target identity change invalidates pending tool approval before execution.
    let p1 = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        40,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval {
        approval_id: a1, ..
    } = p1.outcome
    else {
        panic!("expected pending");
    };
    broker.bind_target(
        TargetIdentity::new("STM32F103C8", "fw-blake3-v2").with_uid(Some([7u8; 12])),
        vec![RamRange::new(0x2000_0000, 20 * 1024)],
    );
    let after_swap = broker.decide_tool_transaction(dap.clone(), a1, ApprovalDecision::Approve);
    assert!(matches!(
        after_swap.outcome,
        ToolOutcome::Denied {
            code: DenyCode::ApprovalNotFound,
            ..
        }
    ));

    // 2. Write failure / link loss mid-step latches RecoveryRequired with zero retries.
    let p2 = broker.request_tool_transaction(valid_req(
        &broker,
        &cli,
        41,
        ParamPlaceSpec::FixedPlainRam {
            addr: 0x2000_0010,
            size_bytes: 4,
        },
    ));
    let ToolOutcome::PendingApproval {
        approval_id: a2, ..
    } = p2.outcome
    else {
        panic!("expected pending");
    };
    let ToolOutcome::TransactionStarted { op_id, .. } = broker
        .decide_tool_transaction(dap, a2, ApprovalDecision::Approve)
        .outcome
    else {
        panic!("expected started");
    };
    let calls = AtomicUsize::new(0);
    let failed = broker.execute_tool_step(
        ToolStepRequest {
            request_id: RequestId(42),
            requester: cli,
            stamp: broker.stamp(),
            op_id,
            value: 2.0,
            reason: Arc::from("swd link drop"),
        },
        |_, _, _, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("SWD transfer timeout".to_owned())
        },
    );
    assert!(matches!(
        failed.outcome,
        ToolOutcome::RecoveryRequired { .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        broker.phase(),
        BrokerPhase::RecoveryRequired { .. }
    ));
    assert!(broker.pending_tool_approvals().is_empty());
    assert!(broker.active_tool_summary().is_none());
    let _ = ToolApprovalId(0); // ensure public export compiles cleanly
}
