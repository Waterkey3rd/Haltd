//! Public contracts at the boundary between a session owner and its clients.

use std::sync::Arc;
use std::time::Duration;

use haltd_contracts::{
    Clock, ClockError, Generation, IdentityError, ManualClock, RunId, SessionId, SessionStamp,
    StopId, SystemClock,
};

#[test]
fn ids_preserve_all_bits_and_cannot_be_swapped_in_text() {
    for value in [1, 1 << 53, (1 << 53) + 1, u128::MAX] {
        let session = SessionId::new(value).unwrap();
        let run = RunId::new(value).unwrap();
        assert_eq!(session.to_string().parse(), Ok(session));
        assert_eq!(run.to_string().parse(), Ok(run));
        assert!(session.to_string().parse::<RunId>().is_err());
        assert!(run.to_string().parse::<SessionId>().is_err());
    }
    assert_eq!(
        RunId::new(10).unwrap().to_string(),
        "run_0000000000000000000000000000000a"
    );
}

#[test]
fn zero_and_noncanonical_ids_are_rejected() {
    assert!(SessionId::new(0).is_none());
    assert!(RunId::new(0).is_none());
    for bad in [
        "",
        "run_1",
        "run_00000000000000000000000000000000",
        "run_0000000000000000000000000000000A",
        "run_+0000000000000000000000000000001",
        "run_000000000000000000000000000000001",
        "run_00000000000000000000000000000001 ",
    ] {
        assert_eq!(bad.parse::<RunId>(), Err(IdentityError::InvalidId("RunId")));
    }
}

#[test]
fn minted_ids_can_be_reopened_without_a_clock() {
    let session = SessionId::generate().unwrap();
    let run = RunId::generate().unwrap();
    assert_eq!(SessionId::new(session.get()), Some(session));
    assert_eq!(RunId::new(run.get()), Some(run));
}

#[test]
fn queued_command_becomes_invalid_after_handoff() {
    let mut owner = SessionStamp::initial(SessionId::new(7).unwrap());
    let queued = owner;
    assert_eq!(owner.validate(queued), Ok(()));
    owner.generation.advance().unwrap();
    assert_eq!(owner.generation.get(), 2);
    assert_eq!(
        owner.validate(queued),
        Err(IdentityError::GenerationMismatch {
            current: owner.generation,
            received: Generation::INITIAL,
        })
    );
    // Strict equality, not just a lower bound: a future stamp is invalid too.
    assert!(queued.validate(owner).is_err());
    assert_eq!(owner.validate(owner), Ok(()));
}

#[test]
fn same_generation_cannot_cross_sessions() {
    let owner = SessionStamp::initial(SessionId::new(1).unwrap());
    let other = SessionStamp::initial(SessionId::new(2).unwrap());
    assert_eq!(
        owner.validate(other),
        Err(IdentityError::WrongSession {
            current: owner.session_id,
            received: other.session_id,
        })
    );
}

#[test]
fn generation_cannot_wrap_or_restart_at_zero() {
    assert!(Generation::new(0).is_none());
    let mut last = Generation::new(u64::MAX).unwrap();
    assert_eq!(last.advance(), Err(IdentityError::GenerationExhausted));
    assert_eq!(last.get(), u64::MAX);
}

#[test]
fn stop_id_is_monotonic_non_zero_and_cannot_wrap() {
    assert!(StopId::new(0).is_none());
    let mut stop = StopId::INITIAL;
    assert_eq!(stop.get(), 1);
    assert_eq!(stop.to_string(), "1");
    stop.advance().unwrap();
    assert_eq!(stop.get(), 2);

    let mut last = StopId::new(u64::MAX).unwrap();
    assert_eq!(last.advance(), Err(IdentityError::StopIdExhausted));
    assert_eq!(last.get(), u64::MAX);
}

#[test]
fn manual_time_is_explicit_non_decreasing_and_checked() {
    let clock = ManualClock::new(99);
    let view: &dyn Clock = &clock;
    assert_eq!(view.now_ns(), 99);
    clock.advance(Duration::from_nanos(1)).unwrap();
    clock.advance_to(100).unwrap();
    assert_eq!(view.now_ns(), 100);
    assert_eq!(
        clock.advance_to(99),
        Err(ClockError::WouldRewind {
            current_ns: 100,
            requested_ns: 99,
        })
    );
    assert_eq!(view.now_ns(), 100);
    assert_eq!(clock.advance(Duration::MAX), Err(ClockError::Overflow));
    assert_eq!(view.now_ns(), 100);
    clock.advance_to(i64::MAX).unwrap();
    assert_eq!(
        clock.advance(Duration::from_nanos(1)),
        Err(ClockError::Overflow)
    );
    assert_eq!(view.now_ns(), i64::MAX);
}

#[test]
fn concurrent_advances_do_not_lose_ticks() {
    let clock = Arc::new(ManualClock::default());
    let view: Arc<dyn Clock> = clock.clone();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..250 {
                    clock.advance(Duration::from_nanos(1)).unwrap();
                }
            });
        }
    });
    assert_eq!(view.now_ns(), 1000);
}

#[test]
fn host_clock_does_not_require_sleep_between_observations() {
    let clock = SystemClock::default();
    let start = clock.now_ns();
    assert!(start > 0);
    assert!(clock.now_ns() >= start);
}
