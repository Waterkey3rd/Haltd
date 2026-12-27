use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Nondecreasing host observation time in nanoseconds, with a stable origin.
/// Equal readings are allowed. This is neither a probe's event time nor a
/// replacement for real transport deadlines.
pub trait Clock: Send + Sync {
    fn now_ns(&self) -> i64;
}

/// Anchor to Unix time once and advance using elapsed monotonic time only.
#[derive(Debug)]
pub struct SystemClock {
    origin: Duration,
    started: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            origin: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
            started: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now_ns(&self) -> i64 {
        let elapsed = self.origin.saturating_add(self.started.elapsed());
        i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClockError {
    #[error("cannot rewind host time from {current_ns} to {requested_ns} ns")]
    WouldRewind { current_ns: i64, requested_ns: i64 },
    #[error("clock advance exceeds the nanosecond range")]
    Overflow,
}

/// Explicitly driven clock for deterministic tests. Share one instance across
/// observers with an Arc. Time does not advance when read.
#[derive(Debug, Default)]
pub struct ManualClock {
    now: AtomicI64,
}

impl ManualClock {
    pub const fn new(start_ns: i64) -> Self {
        Self {
            now: AtomicI64::new(start_ns),
        }
    }

    /// Advance by a nonnegative duration. Overflow leaves the clock unchanged.
    pub fn advance(&self, delta: Duration) -> Result<(), ClockError> {
        // A Duration has u64 seconds; even its maximum fits in i128 nanoseconds.
        let delta_ns = delta.as_nanos() as i128;
        let mut now = self.now_ns();
        loop {
            let next =
                i64::try_from(i128::from(now) + delta_ns).map_err(|_| ClockError::Overflow)?;
            match self
                .now
                .compare_exchange_weak(now, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return Ok(()),
                Err(current) => now = current,
            }
        }
    }

    pub fn advance_to(&self, requested_ns: i64) -> Result<(), ClockError> {
        let current_ns = self.now.fetch_max(requested_ns, Ordering::Relaxed);
        if requested_ns < current_ns {
            return Err(ClockError::WouldRewind {
                current_ns,
                requested_ns,
            });
        }
        Ok(())
    }
}

impl Clock for ManualClock {
    fn now_ns(&self) -> i64 {
        self.now.load(Ordering::Relaxed)
    }
}
