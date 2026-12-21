//! One cancellation token and clock for an entire transport replacement.
use crate::{ProbeError, Result, TransportKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct Recovery {
    deadline: Option<Instant>,
    cancelled: AtomicBool,
}

impl Recovery {
    pub fn for_transport(kind: TransportKind) -> Self {
        Self::new((kind == TransportKind::Tcp).then_some(Duration::from_secs(8)))
    }

    pub fn new(limit: Option<Duration>) -> Self {
        Self {
            deadline: limit.map(|d| Instant::now() + d),
            cancelled: AtomicBool::new(false),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn remaining(&self) -> Result<Duration> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(ProbeError::Other("transport recovery cancelled".into()));
        }
        let Some(deadline) = self.deadline else {
            return Ok(Duration::MAX);
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ProbeError::Timeout {
                op: "transport recovery".into(),
                detail: "total reconnect deadline exceeded".into(),
            });
        }
        Ok(left)
    }
}
