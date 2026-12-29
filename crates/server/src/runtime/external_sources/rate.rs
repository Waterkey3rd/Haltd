//! Per-stream admission with one second of burst capacity. Never sleep on a producer.
use std::time::{Duration, Instant};

pub(super) struct RateBudget {
    units_per_sec: usize,
    debt: Duration,
    previous: Instant,
}

impl RateBudget {
    pub fn new(units_per_sec: usize) -> Self {
        Self {
            units_per_sec,
            debt: Duration::ZERO,
            previous: Instant::now(),
        }
    }

    /// Preview whether `units` fits within the budget without mutating debt on failure.
    pub fn check_and_cost(&mut self, units: usize, now: Instant) -> Result<Duration, String> {
        self.debt = self
            .debt
            .saturating_sub(now.saturating_duration_since(self.previous));
        self.previous = now;
        let cost = Duration::from_secs_f64(units.max(1) as f64 / self.units_per_sec as f64);
        if self.debt + cost > Duration::from_secs(1) {
            return Err(format!(
                "stream rate exceeds {} units/sec",
                self.units_per_sec
            ));
        }
        Ok(cost)
    }

    pub fn commit(&mut self, cost: Duration) {
        self.debt += cost;
    }

    #[cfg(test)]
    fn charge_at(&mut self, units: usize, now: Instant) -> Result<(), String> {
        let cost = self.check_and_cost(units, now)?;
        self.commit(cost);
        Ok(())
    }
}

/// Charge both a per-stream and a per-owner budget atomically so a rejection on
/// either leaves both budgets untouched.
pub(super) fn charge_pair(
    stream: &mut RateBudget,
    owner: &mut RateBudget,
    units: usize,
) -> Result<(), String> {
    let now = Instant::now();
    let stream_cost = stream.check_and_cost(units, now)?;
    let owner_cost = owner.check_and_cost(units, now)?;
    stream.commit(stream_cost);
    owner.commit(owner_cost);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejecting_a_batch_does_not_charge_it_or_block_other_streams() {
        let mut a = RateBudget::new(100);
        let mut b = RateBudget::new(100);
        let now = Instant::now();
        a.charge_at(99, now).unwrap();
        assert!(a.charge_at(2, now).is_err());
        a.charge_at(1, now).unwrap();
        assert!(a.charge_at(0, now).is_err());
        b.charge_at(100, now).unwrap();
        a.charge_at(50, now + Duration::from_millis(500)).unwrap();
    }
}
