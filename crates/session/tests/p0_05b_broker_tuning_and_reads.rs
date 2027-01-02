//! P0-05b tests: zero-handoff PID tuning, double-checked writes, and reads.

mod broker_common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use haltd_session::broker::{
    BrokerPhase, DenyCode, FeedbackOutcome, ParamWriteRequest, RamReadRequest, ReadOrigin,
    RequestId,
};

use broker_common::{agent, cli, dap, grant_pid_kp, setup_broker, webui, MMIO_ADDR, MS, RAM_BASE};

#[test]
fn dap_holds_control_webui_tunes_pid_without_handoff_and_double_checks() {
    let (broker, clock) = setup_broker();
    assert_eq!(
        broker
            .claim_control(RequestId(1), dap(), "F5 launch")
            .outcome,
        FeedbackOutcome::ControlClaimed
    );
    let initial_stamp = broker.stamp();

    // Competing WebUI / CLI / Agent cannot steal active DAP ownership.
    for (req_id, who, expected) in [
        (2, webui(), DenyCode::RoleForbidden),
        (3, agent(), DenyCode::RoleForbidden),
        (4, cli(), DenyCode::Occupied),
    ] {
        let fb = broker.claim_control(RequestId(req_id), who, "compete");
        assert!(matches!(
            fb.outcome,
            FeedbackOutcome::Denied { code, .. } if code == expected
        ));
    }

    let grant_id = grant_pid_kp(&broker, 10);
    let writes = Arc::new(AtomicUsize::new(0));

    // Write #1: valid 0.0 must succeed with ZERO handoffs.
    let w1 = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(11),
            requester: webui(),
            stamp: initial_stamp,
            grant_id,
            value: 0.0,
            expected_version: 0,
            reason: "zero Kp safely".into(),
        },
        |addr, size, ty, val| {
            assert_eq!(addr, RAM_BASE + 0x100);
            assert_eq!(size, 4);
            assert_eq!(ty, "f32");
            assert_eq!(val, 0.0);
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(!w1.handoff_occurred);
    assert_eq!(broker.stamp(), initial_stamp);
    assert_eq!(broker.owner(), Some(dap()));
    assert_eq!(
        w1.outcome,
        FeedbackOutcome::ParamConfirmed {
            grant_id,
            symbol: "g_pid.kp".into(),
            value: 0.0,
            version: 1,
        }
    );

    // Rate limit within 10 ms -> 0 driver writes.
    clock.advance(5 * MS).unwrap();
    let rate_limited = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(12),
            requester: webui(),
            stamp: initial_stamp,
            grant_id,
            value: 2.5,
            expected_version: 1,
            reason: "too fast".into(),
        },
        |_, _, _, _| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(matches!(
        rate_limited.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RateLimited,
            ..
        }
    ));
    assert_eq!(writes.load(Ordering::SeqCst), 1);

    // Advance past rate limit; Write #2 succeeds with version 1 -> 2, still 0 handoffs.
    clock.advance(10 * MS).unwrap();
    let w2 = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(13),
            requester: webui(),
            stamp: initial_stamp,
            grant_id,
            value: 3.5,
            expected_version: 1,
            reason: "raise Kp".into(),
        },
        |_, _, _, _| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert!(!w2.handoff_occurred);
    assert_eq!(broker.stamp(), initial_stamp);
    assert_eq!(
        w2.outcome,
        FeedbackOutcome::ParamConfirmed {
            grant_id,
            symbol: "g_pid.kp".into(),
            value: 3.5,
            version: 2,
        }
    );
    assert_eq!(writes.load(Ordering::SeqCst), 2);

    // Optimistic version conflict, out-of-range, NaN, wrong grantee -> 0 driver writes.
    clock.advance(15 * MS).unwrap();
    let conflict = broker.write_param(
        ParamWriteRequest {
            request_id: RequestId(14),
            requester: webui(),
            stamp: initial_stamp,
            grant_id,
            value: 4.0,
            expected_version: 1,
            reason: "stale version".into(),
        },
        |_, _, _, _| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    assert_eq!(
        conflict.outcome,
        FeedbackOutcome::Conflict {
            grant_id,
            expected_version: 1,
            actual_version: 2,
        }
    );
    for (req_id, who, val, expected_code) in [
        (15, webui(), 10.5, DenyCode::OutOfRange),
        (16, webui(), f64::NAN, DenyCode::OutOfRange),
        (17, cli(), 4.0, DenyCode::GranteeMismatch),
    ] {
        let fb = broker.write_param(
            ParamWriteRequest {
                request_id: RequestId(req_id),
                requester: who,
                stamp: initial_stamp,
                grant_id,
                value: val,
                expected_version: 2,
                reason: "invalid write".into(),
            },
            |_, _, _, _| {
                writes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(matches!(
            fb.outcome,
            FeedbackOutcome::Denied { code, .. } if code == expected_code
        ));
    }
    assert_eq!(writes.load(Ordering::SeqCst), 2);

    // Two-stage double-check: admitted while valid, then TTL expires before execution -> 0 writes!
    let admitted = broker
        .admit_param_write(ParamWriteRequest {
            request_id: RequestId(18),
            requester: webui(),
            stamp: initial_stamp,
            grant_id,
            value: 5.0,
            expected_version: 2,
            reason: "admitted before expiry".into(),
        })
        .expect("should admit while grant is valid");
    clock.advance(200 * MS).unwrap();
    let pre_exec_expired = broker.execute_admitted_param_write(admitted, |_, _, _, _| {
        writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_eq!(
        pre_exec_expired.outcome,
        FeedbackOutcome::Expired {
            grant_id: Some(grant_id),
            approval_id: None,
        }
    );
    assert_eq!(writes.load(Ordering::SeqCst), 2);
}

#[test]
fn published_and_ram_reads_enforce_freshness_budget_mmio_rate_and_busy_staleness() {
    let (broker, clock) = setup_broker();
    broker.claim_control(RequestId(1), dap(), "F5");
    broker.publish_value("g_iq", 1.75);

    let reads = Arc::new(AtomicUsize::new(0));
    clock.advance(5 * MS).unwrap();
    let pub_ok = broker.read_published(RequestId(2), cli(), "g_iq");
    assert_eq!(
        pub_ok.outcome,
        FeedbackOutcome::PublishedRead {
            symbol: "g_iq".into(),
            value: 1.75,
            captured_at_ns: 1_000_000_000,
            age_ns: 5_000_000,
            stale: false,
            phase: BrokerPhase::Idle,
            value_firmware_digest: "fw-digest-v1".into(),
        }
    );

    // Oversized reads are rejected with 0 driver calls; MMIO/register reads execute live without caching.
    let too_big = broker.read_ram(
        RamReadRequest {
            request_id: RequestId(4),
            requester: cli(),
            addr: RAM_BASE,
            len: 128,
            prefer_cache: false,
            reason: "oversized".into(),
        },
        |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0; 128])
        },
    );
    assert!(matches!(
        too_big.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::BudgetExceeded,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    let mmio = broker.read_ram(
        RamReadRequest {
            request_id: RequestId(3),
            requester: cli(),
            addr: MMIO_ADDR,
            len: 4,
            prefer_cache: false,
            reason: "peripheral".into(),
        },
        |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0x12, 0x34, 0x56, 0x78])
        },
    );
    assert!(matches!(
        mmio.outcome,
        FeedbackOutcome::RamRead {
            origin: ReadOrigin::LiveRam,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    clock.advance(25 * MS).unwrap();
    reads.store(0, Ordering::SeqCst);

    // Valid plain-RAM read executes live once, then serves fresh cache on second read.
    let live = broker.read_ram(
        RamReadRequest {
            request_id: RequestId(5),
            requester: cli(),
            addr: RAM_BASE + 0x20,
            len: 4,
            prefer_cache: false,
            reason: "inspect counter".into(),
        },
        |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0x11, 0x22, 0x33, 0x44])
        },
    );
    assert!(matches!(
        live.outcome,
        FeedbackOutcome::RamRead {
            origin: ReadOrigin::LiveRam,
            stale: false,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // Rapid read to a different address hits per-requester rate budget -> 0 extra calls.
    clock.advance(5 * MS).unwrap();
    let rate_limited = broker.read_ram(
        RamReadRequest {
            request_id: RequestId(50),
            requester: cli(),
            addr: RAM_BASE + 0x24,
            len: 4,
            prefer_cache: false,
            reason: "too fast different addr".into(),
        },
        |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0; 4])
        },
    );
    assert!(matches!(
        rate_limited.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RateLimited,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    clock.advance(5 * MS).unwrap();
    let cached = broker.read_ram(
        RamReadRequest {
            request_id: RequestId(6),
            requester: cli(),
            addr: RAM_BASE + 0x20,
            len: 4,
            prefer_cache: false,
            reason: "cache hit".into(),
        },
        |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0; 4])
        },
    );
    assert!(matches!(
        cached.outcome,
        FeedbackOutcome::RamRead {
            origin: ReadOrigin::RamCache,
            stale: false,
            age_ns: 10_000_000,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // During Stepping: published read returns stale value; RAM read returns Busy + timed stale snapshot.
    let op_id = broker.begin_stepping(&dap()).expect("begin step");
    clock.advance(15 * MS).unwrap();
    let pub_during_step = broker.read_published(RequestId(7), cli(), "g_iq");
    assert!(matches!(
        pub_during_step.outcome,
        FeedbackOutcome::PublishedRead {
            stale: true,
            phase: BrokerPhase::Stepping { .. },
            ..
        }
    ));
    let ram_during_step = broker.read_ram(
        RamReadRequest {
            request_id: RequestId(8),
            requester: cli(),
            addr: RAM_BASE + 0x20,
            len: 4,
            prefer_cache: false,
            reason: "read during step".into(),
        },
        |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0; 4])
        },
    );
    match ram_during_step.outcome {
        FeedbackOutcome::Busy {
            phase: BrokerPhase::Stepping { op_id: active },
            queued,
            stale_read: Some(snap),
        } => {
            assert_eq!(active, op_id);
            assert!(!queued);
            assert_eq!(snap.bytes, vec![0x11, 0x22, 0x33, 0x44]);
            assert_eq!(snap.age_ns, 25_000_000);
        }
        other => panic!("expected Busy with stale snapshot, got {other:?}"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn p0_05b_ram_read_session_allows_multi_hop_within_one_tick_and_enforces_next_session_rate_limit() {
    let (broker, clock) = setup_broker();
    let stamp = broker.stamp();
    let fw = broker.target().firmware_digest;
    let reads = Arc::new(AtomicUsize::new(0));

    // One session can execute multiple dependent hops without sleeping or tripping rate limit.
    {
        let mut session = broker.ram_read_session(RequestId(100), cli(), stamp, fw.as_ref());
        let hop1 = session.read(RAM_BASE + 0x10, 4, |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![1, 2, 3, 4])
        });
        assert!(matches!(hop1.outcome, FeedbackOutcome::RamRead { .. }));
        let hop2 = session.read(RAM_BASE + 0x40, 4, |_, _| {
            reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![5, 6, 7, 8])
        });
        assert!(matches!(hop2.outcome, FeedbackOutcome::RamRead { .. }));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    // An immediate new session from the same requester still hits the per-client rate limit.
    clock.advance(5 * MS).unwrap();
    let mut next = broker.ram_read_session(RequestId(101), cli(), stamp, fw.as_ref());
    let limited = next.read(RAM_BASE + 0x80, 4, |_, _| {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![0; 4])
    });
    assert!(matches!(
        limited.outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RateLimited,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    // After rate-limit window, a cached Hop 1 (40ms old) + live Hop 2 (15ms later) must NOT
    // falsely fail with StaleOperation even though Hop 1's cache entry turned 55ms old.
    clock.advance(35 * MS).unwrap(); // hop1 cached at t=0 is now 40ms old (still fresh <= 50ms)
    let mut cached_then_live = broker.ram_read_session(RequestId(102), cli(), stamp, fw.as_ref());
    let h1 = cached_then_live.read(RAM_BASE + 0x10, 4, |_, _| {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![1, 2, 3, 4])
    });
    assert!(matches!(
        h1.outcome,
        FeedbackOutcome::RamRead {
            origin: ReadOrigin::RamCache,
            stale: false,
            ..
        }
    ));
    clock.advance(15 * MS).unwrap();
    let h2 = cached_then_live.read(RAM_BASE + 0xc0, 4, |_, _| {
        reads.fetch_add(1, Ordering::SeqCst);
        Ok(vec![9, 8, 7, 6])
    });
    assert!(matches!(
        h2.outcome,
        FeedbackOutcome::RamRead {
            origin: ReadOrigin::LiveRam,
            stale: false,
            ..
        }
    ));
    assert_eq!(reads.load(Ordering::SeqCst), 3);
}

#[test]
fn scatter_coalesces_per_stage_and_shares_only_the_current_snapshot() {
    let (broker, clock) = setup_broker();
    let fw = broker.target().firmware_digest;
    let session = || broker.ram_read_session(RequestId(100), cli(), broker.stamp(), &fw);
    let mut batch = session();
    let spans: Vec<_> = (0..40).rev().map(|i| (RAM_BASE + 4 * i, 4)).collect();
    let replies = batch.scatter(&spans, |blocks| {
        assert_eq!(
            blocks,
            &[(RAM_BASE, 64), (RAM_BASE + 64, 64), (RAM_BASE + 128, 32)]
        );
        blocks
            .iter()
            .map(|&(_, n)| Ok((0..n as u8).collect()))
            .collect()
    });
    assert_eq!(replies.len(), 3);
    let cached = session().read(RAM_BASE + 4, 4, |_, _| panic!("contained"));
    assert!(
        matches!(cached.outcome, FeedbackOutcome::RamRead{origin:ReadOrigin::RamCache,bytes,..} if bytes==[4,5,6,7])
    );
    assert!(matches!(
        session().scatter(&spans, |_| panic!("limited"))[0].outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::RateLimited,
            ..
        }
    ));
    clock.advance(25 * MS).unwrap();
    let fresh = session().scatter(&[(RAM_BASE + 4, 4)], |_| vec![Ok(vec![9; 4])]);
    assert!(
        matches!(&fresh[0].outcome,FeedbackOutcome::RamRead{origin:ReadOrigin::LiveRam,bytes,..} if bytes==&[9;4])
    );
}

#[test]
fn scatter_allows_mmio_without_gap_coalescing_and_rejects_overflow_or_oversize() {
    let (broker, _) = setup_broker();
    let fw = broker.target().firmware_digest;
    let mut batch = broker.ram_read_session(RequestId(1), cli(), broker.stamp(), &fw);
    assert!(matches!(
        batch.scatter(&[(RAM_BASE, 4), (u32::MAX - 1, 4)], |_| panic!())[0].outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::InvalidRequest,
            ..
        }
    ));
    let mut issued = Vec::new();
    let mmio = batch.scatter(&[(MMIO_ADDR, 4), (MMIO_ADDR + 8, 4)], |blocks| {
        issued.extend_from_slice(blocks);
        blocks.iter().map(|&(_, n)| Ok(vec![0xAA; n])).collect()
    });
    assert_eq!(issued, [(MMIO_ADDR, 4), (MMIO_ADDR + 8, 4)]);
    assert!(matches!(mmio[0].outcome, FeedbackOutcome::RamRead { .. }));
    let spans: Vec<_> = (0..65).map(|i| (RAM_BASE + 64 * i, 64)).collect();
    assert!(matches!(
        batch.scatter(&spans, |_| panic!())[0].outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::BudgetExceeded,
            ..
        }
    ));
    batch.scatter(&spans[..63], |s| vec![Ok(vec![0; 64]); s.len()]);
    assert!(matches!(
        batch.scatter(&spans[63..], |_| panic!())[0].outcome,
        FeedbackOutcome::Denied {
            code: DenyCode::BudgetExceeded,
            ..
        }
    ));
}

#[test]
fn live_snapshot_accepts_slow_dependent_reads_but_rejects_an_expired_batch() {
    let (broker, clock) = setup_broker();
    let fw = broker.target().firmware_digest;
    let mut batch = broker.ram_read_session(RequestId(1), cli(), broker.stamp(), &fw);
    let pointer = batch.scatter(&[(RAM_BASE, 4)], |_| {
        clock.advance(1_253 * MS).unwrap();
        vec![Ok(vec![1; 4])]
    });
    assert!(matches!(
        pointer[0].outcome,
        FeedbackOutcome::RamRead { .. }
    ));
    let field = batch.scatter(&[(RAM_BASE + 4, 4)], |_| vec![Ok(vec![2; 4])]);
    assert!(matches!(field[0].outcome, FeedbackOutcome::RamRead { .. }));

    let late = batch.scatter(&[(RAM_BASE + 8, 4)], |_| {
        clock.advance(4_000 * MS).unwrap();
        vec![Ok(vec![3; 4])]
    });
    for result in [
        late,
        batch.scatter(&[(RAM_BASE + 12, 4)], |_| {
            panic!("expired before admission")
        }),
    ] {
        assert!(matches!(
            result[0].outcome,
            FeedbackOutcome::Denied {
                code: DenyCode::StaleOperation,
                ..
            }
        ));
    }
}
