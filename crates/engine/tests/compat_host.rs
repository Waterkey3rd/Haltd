//! Single-actor compatibility regressions using the original source stepper.
#![cfg(has_arm_gcc)]

#[path = "compat_host/fixture.rs"]
mod fixture;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use engine::session::StopReason;
use engine::step::StepKind;
use fixture::{barrier, bounded, setup, start_session, Plan};
use haltd_session::SessionError;
use probe_mock::Op;

#[test]
fn t1_one_actor_one_connection_no_preemption() {
    bounded(|| {
        let (host, trace) = setup(Plan::default());
        let dap = host.acquire().unwrap();
        let init = trace.ops();
        assert!(matches!(init.first(), Some(Op::Connect { result: Ok(_) })));
        assert!(init.iter().any(|op| matches!(op, Op::ReadMem { .. })));
        assert!(init.iter().any(|op| matches!(op, Op::WriteMem { .. })));
        std::thread::scope(|scope| {
            let cli = scope.spawn(|| host.acquire());
            assert!(matches!(cli.join().unwrap(), Err(SessionError::Occupied)));
        });
        assert_eq!(host.stamp(), dap.stamp());
        assert_eq!(trace.ops(), init);
        assert_eq!(
            init.iter()
                .filter(|op| matches!(op, Op::Connect { .. }))
                .count(),
            1
        );
        trace.report("T1 init");
        host.shutdown().unwrap();
    });
}

#[test]
fn t2_handoff_revokes_real_p0_job_then_cli_steps() {
    bounded(|| {
        let (p0, blocked) = barrier();
        let (host, trace) = setup(Plan {
            p0,
            ..Plan::default()
        });
        blocked.wait();
        let dap = host.acquire().unwrap();
        let before = trace.ops();
        let old = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        let cli = host.handoff(&dap).unwrap();
        assert_eq!(dap.stamp().session_id, cli.stamp().session_id);
        assert_eq!(
            dap.stamp().generation.get() + 1,
            cli.stamp().generation.get()
        );
        assert!(matches!(
            host.submit(&dap, cli.stamp(), StepKind::Into),
            Err(SessionError::Identity(_))
        ));
        assert!(matches!(
            host.submit(&cli, dap.stamp(), StepKind::Into),
            Err(SessionError::Identity(_))
        ));
        drop(dap);
        blocked.release();
        assert!(matches!(old.wait(), Err(SessionError::Identity(_))));
        assert_eq!(trace.ops(), before);
        trace.report("T2 after stale request");
        let step = host.submit(&cli, cli.stamp(), StepKind::Into).unwrap();
        assert_eq!(step.wait().unwrap(), StopReason::Step);
        let calls = &trace.ops()[before.len()..];
        assert!(calls
            .iter()
            .any(|op| matches!(op, Op::Step { result: Ok(()) })));
        assert!(!calls
            .iter()
            .any(|op| matches!(op, Op::Connect { .. } | Op::Disconnect | Op::Reset { .. })));
        trace.report("T2 CLI step");
        host.shutdown().unwrap();
    });
}

#[test]
fn t2_cancel_cannot_cross_operations_in_one_generation() {
    bounded(|| {
        let (p0, blocked) = barrier();
        let (host, trace) = setup(Plan {
            p0,
            ..Plan::default()
        });
        blocked.wait();
        let dap = host.acquire().unwrap();
        let old = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        host.cancel(&dap, old.id()).unwrap();
        let next = host.submit(&dap, dap.stamp(), StepKind::Into).unwrap();
        assert_ne!(old.id(), next.id());
        assert!(matches!(
            host.cancel(&dap, old.id()),
            Err(SessionError::StaleOperation)
        ));
        blocked.release();
        assert!(matches!(old.wait(), Err(SessionError::StaleOperation)));
        assert_eq!(next.wait().unwrap(), StopReason::Step);
        assert!(!trace
            .ops()
            .iter()
            .any(|op| matches!(op, Op::SetBp { .. } | Op::Go { .. })));
        trace.report("T2 cancelled operation cannot replace its successor");
        host.shutdown().unwrap();
    });
}

#[test]
fn t3_step_excludes_writes_and_handoff_until_cancel_cleanup() {
    bounded(|| {
        let (after_resume, running) = barrier();
        let (before_clear, cleaning) = barrier();
        let (host, trace) = setup(Plan {
            after_resume,
            before_clear,
            ..Plan::default()
        });
        let dap = host.acquire().unwrap();
        let step = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        running.wait();
        let before = trace.ops();
        assert!(matches!(before.last(), Some(Op::Go { result: Ok(()) })));
        assert!(matches!(host.handoff(&dap), Err(SessionError::InFlight)));
        assert!(matches!(
            host.submit(&dap, dap.stamp(), StepKind::Into),
            Err(SessionError::InFlight)
        ));

        // Read-only sink for an already published prefix, not a Run or disk API.
        let mut published = vec![10, 20, 30];
        let (pin, sink) = std::sync::mpsc::channel();
        pin.send(1..published.len()).unwrap();
        published.push(40);
        let window = sink.try_recv().unwrap();
        assert_eq!(published.get(window), Some([20, 30].as_slice()));
        host.cancel(&dap, step.id()).unwrap();
        assert_eq!(trace.ops(), before);
        trace.report("T3 pin + cancel");
        running.release();
        cleaning.wait();
        assert!(matches!(host.handoff(&dap), Err(SessionError::InFlight)));
        assert!(matches!(
            host.submit(&dap, dap.stamp(), StepKind::Over),
            Err(SessionError::InFlight)
        ));
        cleaning.release();
        assert_eq!(step.wait().unwrap(), StopReason::Pause);
        let _cli = host.handoff(&dap).unwrap();
        host.shutdown().unwrap();
        let ops = trace.ops();
        let control: Vec<_> = ops
            .iter()
            .filter(|op| {
                !matches!(
                    op,
                    Op::ReadRegs { .. } | Op::ReadMem { .. } | Op::WriteMem { .. }
                )
            })
            .collect();
        assert!(
            matches!(control.as_slice(), [
            Op::Connect { .. }, Op::SetBp { result: Ok(set), .. }, Op::Go { result: Ok(()) },
            Op::IsHalted { result: Ok(false) }, Op::Halt { result: Ok(()) },
            Op::ClearBp { handle, result: Ok(()) }, Op::Disconnect
        ] if set == handle),
            "{control:?}"
        );
        trace.report("T3 cleaned");
    });
}

#[test]
fn t3_owner_release_drains_before_a_new_claim() {
    bounded(|| {
        let (after_resume, running) = barrier();
        let (before_clear, cleaning) = barrier();
        let (host, trace) = setup(Plan {
            after_resume,
            before_clear,
            ..Plan::default()
        });
        let dap = host.acquire().unwrap();
        let original = dap.stamp();
        let step = host.submit(&dap, original, StepKind::Out).unwrap();
        running.wait();
        drop(dap);
        assert_ne!(host.stamp(), original);
        assert!(matches!(host.acquire(), Err(SessionError::InFlight)));
        running.release();
        cleaning.wait();
        assert!(matches!(host.acquire(), Err(SessionError::InFlight)));
        cleaning.release();
        assert!(matches!(step.wait(), Err(SessionError::Identity(_))));
        let cli = host.acquire().unwrap();
        assert_eq!(cli.stamp(), host.stamp());
        assert!(trace
            .ops()
            .iter()
            .any(|op| matches!(op, Op::ClearBp { result: Ok(()), .. })));
        trace.report("T3 released owner drained");
        host.shutdown().unwrap();
    });
}

#[test]
fn t3_blocking_step_cancel_stays_latched_and_restores_session() {
    bounded(|| {
        let (after_resume, running) = barrier();
        let (mut session, trace) = start_session(Plan {
            after_resume,
            ..Plan::default()
        });
        let pre_cancelled = Arc::new(AtomicBool::new(true));
        assert_eq!(
            session
                .step_blocking(StepKind::Out, Arc::clone(&pre_cancelled))
                .unwrap(),
            StopReason::Pause
        );
        assert!(pre_cancelled.load(Ordering::SeqCst));

        let cancel = Arc::new(AtomicBool::new(false));
        let stop = std::thread::scope(|scope| {
            let signal = Arc::clone(&cancel);
            scope.spawn(move || {
                running.wait();
                signal.store(true, Ordering::SeqCst);
                running.release();
            });
            session
                .step_blocking(StepKind::Out, Arc::clone(&cancel))
                .unwrap()
        });
        assert_eq!(stop, StopReason::Pause);
        assert!(cancel.load(Ordering::SeqCst));
        assert!(trace
            .ops()
            .iter()
            .any(|op| matches!(op, Op::ClearBp { result: Ok(()), .. })));
        assert_eq!(session.step(StepKind::Into).unwrap(), StopReason::Step);
        assert!(cancel.load(Ordering::SeqCst));
        trace.report("T3 latched cancel");
    });
}

#[test]
fn t4_lost_write_ack_requires_recovery_without_retry() {
    bounded(|| {
        let (host, trace) = setup(Plan {
            lose_resume_ack: true,
            ..Plan::default()
        });
        let dap = host.acquire().unwrap();
        let step = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        assert!(
            matches!(step.wait(), Err(SessionError::RecoveryRequired(reason)) if reason.contains("lost ACK"))
        );
        assert_ne!(host.stamp(), dap.stamp());
        assert!(matches!(
            host.handoff(&dap),
            Err(SessionError::RecoveryRequired(_))
        ));
        assert!(matches!(
            host.submit(&dap, dap.stamp(), StepKind::Into),
            Err(SessionError::RecoveryRequired(_))
        ));
        host.shutdown().unwrap();
        let ops = trace.ops();
        assert_eq!(
            ops.iter().filter(|op| matches!(op, Op::Go { .. })).count(),
            1
        );
        assert!(matches!(
            &ops[..],
            [.., Op::Go { result: Ok(()) }, Op::Disconnect]
        ));
        trace.report("T4 lost resume ACK");
    });
}

#[test]
fn t4_link_loss_suppresses_the_next_driver_call() {
    bounded(|| {
        let (after_resume, running) = barrier();
        let (host, trace) = setup(Plan {
            after_resume,
            ..Plan::default()
        });
        let dap = host.acquire().unwrap();
        let step = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        running.wait();
        let before = trace.ops();
        host.transport_lost();
        assert!(matches!(
            host.acquire(),
            Err(SessionError::RecoveryRequired(_))
        ));
        running.release();
        assert!(matches!(
            step.wait(),
            Err(SessionError::RecoveryRequired(_))
        ));
        assert_eq!(trace.ops(), before);
        trace.report("T4 no post-loss I/O");
        host.shutdown().unwrap();
    });
}

#[test]
fn t4_late_success_cannot_replace_recovery_state() {
    bounded(|| {
        let (before_commit, done) = barrier();
        let (host, trace) = setup(Plan {
            before_commit,
            ..Plan::default()
        });
        let dap = host.acquire().unwrap();
        let step = host.submit(&dap, dap.stamp(), StepKind::Into).unwrap();
        done.wait();
        let before = trace.ops();
        assert!(before
            .iter()
            .any(|op| matches!(op, Op::Step { result: Ok(()) })));
        host.transport_lost();
        let retired = host.stamp();
        assert_ne!(retired, dap.stamp());
        done.release();
        assert!(matches!(
            step.wait(),
            Err(SessionError::RecoveryRequired(_))
        ));
        assert_eq!(host.stamp(), retired);
        assert!(matches!(
            host.acquire(),
            Err(SessionError::RecoveryRequired(_))
        ));
        assert_eq!(trace.ops(), before);
        trace.report("T4 late success rejected");
        host.shutdown().unwrap();
    });
}

#[test]
fn t4_link_loss_before_dispatch_invalidates_the_queue() {
    bounded(|| {
        let (p0, blocked) = barrier();
        let (host, trace) = setup(Plan {
            p0,
            ..Plan::default()
        });
        blocked.wait();
        let dap = host.acquire().unwrap();
        let before = trace.ops();
        let step = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        host.transport_lost();
        assert_ne!(host.stamp(), dap.stamp());
        blocked.release();
        assert!(matches!(
            step.wait(),
            Err(SessionError::RecoveryRequired(_))
        ));
        assert_eq!(trace.ops(), before);
        trace.report("T4 revoked before P0");
        host.shutdown().unwrap();
    });
}

#[test]
fn t5_shutdown_joins_and_disconnects_once() {
    bounded(|| {
        let (after_resume, running) = barrier();
        let (host, trace) = setup(Plan {
            after_resume,
            ..Plan::default()
        });
        let dap = host.acquire().unwrap();
        let step = host.submit(&dap, dap.stamp(), StepKind::Out).unwrap();
        running.wait();
        running.release();
        host.shutdown().unwrap();
        assert!(matches!(step.wait(), Err(SessionError::Retired)));
        drop(dap);
        let ops = trace.ops();
        assert!(ops
            .iter()
            .any(|op| matches!(op, Op::ClearBp { result: Ok(()), .. })));
        assert!(matches!(ops.last(), Some(Op::Disconnect)));
        assert_eq!(
            ops.iter().filter(|op| matches!(op, Op::Disconnect)).count(),
            1
        );
        trace.report("T5 closed");
    });
}
