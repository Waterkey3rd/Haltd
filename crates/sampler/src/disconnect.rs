//! Probe disconnect classification and debounced error streak tracking.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use probe_api::ProbeError;
use serde_json::json;
use tsdb::{EventKind, Tsdb};

use crate::Sampler;

const DISCONNECT_ERROR_STREAK: u32 = 10;
const DISCONNECT_ERROR_WINDOW: Duration = Duration::from_millis(300);

pub(crate) fn is_fatal_probe_error(error: &ProbeError) -> bool {
    match error {
        ProbeError::NotConnected | ProbeError::ActorStopped | ProbeError::ProbeNotFound { .. } => {
            true
        }
        // A target access fault (even a "cannot read" diagnostic) is not
        // evidence of losing the transport. Apply the normal streak debounce.
        ProbeError::Memory { .. } => false,
        ProbeError::Call { detail, .. } => {
            let lower = detail.to_ascii_lowercase();
            lower.contains("not connected")
                || lower.contains("usb")
                || lower.contains("communication")
                || lower.contains("emulator")
                || lower.contains("cannot read")
        }
        ProbeError::Other(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("not connected")
                || lower.contains("usb")
                || lower.contains("communication")
                || lower.contains("disconnected")
        }
        ProbeError::LibraryLoad { .. }
        | ProbeError::PermissionDenied { .. }
        | ProbeError::ProbeBusy { .. }
        | ProbeError::ConnectFailed { .. }
        | ProbeError::FlashFailed { .. }
        | ProbeError::BreakpointLimit { .. }
        | ProbeError::Timeout { .. }
        | ProbeError::Unsupported(_) => false,
    }
}

pub(crate) struct DisconnectTracker {
    sampler: Weak<Sampler>,
    tsdb: Arc<Tsdb>,
    generation: u64,
    fired: Arc<AtomicBool>,
    consecutive_errors: u32,
    first_error_at: Option<Instant>,
    streak_limit: u32,
    window: Duration,
    transport_only: bool,
}

impl DisconnectTracker {
    pub(crate) fn new(
        sampler: Weak<Sampler>,
        tsdb: Arc<Tsdb>,
        generation: u64,
        fired: Arc<AtomicBool>,
    ) -> Self {
        Self {
            sampler,
            tsdb,
            generation,
            fired,
            consecutive_errors: 0,
            first_error_at: None,
            streak_limit: DISCONNECT_ERROR_STREAK,
            window: DISCONNECT_ERROR_WINDOW,
            transport_only: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_thresholds(
        sampler: Weak<Sampler>,
        tsdb: Arc<Tsdb>,
        generation: u64,
        fired: Arc<AtomicBool>,
        streak_limit: u32,
        window: Duration,
    ) -> Self {
        Self {
            streak_limit,
            window,
            ..Self::new(sampler, tsdb, generation, fired)
        }
    }

    pub(crate) fn for_probe(mut self, probe: &probe_api::ProbeInfo) -> Self {
        self.transport_only = probe.kind == probe_api::ProbeKind::XrDap
            && probe.transport == probe_api::TransportKind::Tcp;
        self
    }

    pub(crate) fn record_success(&mut self) {
        self.consecutive_errors = 0;
        self.first_error_at = None;
    }

    pub(crate) fn record_error(&mut self, error: &ProbeError) {
        if self.fired.load(Ordering::SeqCst) {
            return;
        }
        // The TCP driver counts failures across all requests, including DAP
        // and Live Watch. A repeatedly invalid SWD address is not a lost link.
        if self.transport_only
            && !matches!(
                error,
                ProbeError::NotConnected
                    | ProbeError::ActorStopped
                    | ProbeError::ProbeNotFound { .. }
            )
        {
            return;
        }
        // Contention does not mean the link died; do not count it toward disconnect.
        if matches!(error, ProbeError::ProbeBusy { .. }) {
            return;
        }
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        let first = *self.first_error_at.get_or_insert_with(Instant::now);
        let fatal = is_fatal_probe_error(error);
        let streak_elapsed =
            self.consecutive_errors >= self.streak_limit && first.elapsed() >= self.window;
        if !(fatal || streak_elapsed) {
            return;
        }
        if self.fired.swap(true, Ordering::SeqCst) {
            return;
        }
        let reason = error.to_string();
        self.tsdb
            .push_event(EventKind::Disconnected, json!({ "reason": reason }));
        let sampler = self.sampler.clone();
        let generation = self.generation;
        let _ = std::thread::Builder::new()
            .name("sampler-disconnect".to_owned())
            .spawn(move || {
                if let Some(sampler) = sampler.upgrade() {
                    sampler.handle_probe_disconnected(generation, reason);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracker_for_test(
        streak_limit: u32,
        window: Duration,
    ) -> (DisconnectTracker, Arc<Tsdb>, Arc<AtomicBool>) {
        let tsdb = Arc::new(Tsdb::default());
        let fired = Arc::new(AtomicBool::new(false));
        let tracker = DisconnectTracker::with_thresholds(
            Weak::new(),
            tsdb.clone(),
            1,
            fired.clone(),
            streak_limit,
            window,
        );
        (tracker, tsdb, fired)
    }

    #[test]
    fn not_connected_and_probe_not_found_trigger_disconnect_immediately() {
        for err in [
            ProbeError::NotConnected,
            ProbeError::ProbeNotFound {
                selector: Some("SN-123".to_owned()),
                detail: "unplugged".to_owned(),
            },
        ] {
            let (mut tracker, tsdb, fired) = tracker_for_test(10, Duration::from_millis(300));
            tracker.record_error(&err);
            assert!(fired.load(Ordering::SeqCst), "expected fatal for {err}");
            assert!(tsdb
                .events_since(0)
                .iter()
                .any(|e| e.kind == EventKind::Disconnected));
        }
    }

    #[test]
    fn one_target_memory_fault_is_not_a_disconnect() {
        let (mut tracker, _, fired) = tracker_for_test(3, Duration::ZERO);
        tracker.record_error(&ProbeError::Memory {
            addr: 0x2000_0000,
            len: 4,
            detail: "cannot read via USB".into(),
        });
        assert!(!fired.load(Ordering::SeqCst));
    }

    #[test]
    fn probe_busy_never_triggers_disconnect_or_increments_streak() {
        let (mut tracker, tsdb, fired) = tracker_for_test(2, Duration::ZERO);
        for _ in 0..20 {
            tracker.record_error(&ProbeError::ProbeBusy {
                detail: "target busy".to_owned(),
            });
        }
        assert!(!fired.load(Ordering::SeqCst));
        assert_eq!(tracker.consecutive_errors, 0);
        assert!(tracker.first_error_at.is_none());
        assert!(tsdb.events_since(0).is_empty());
    }

    #[test]
    fn timeout_does_not_disconnect_once_but_disconnects_on_sustained_streak() {
        let (mut tracker, tsdb, fired) = tracker_for_test(3, Duration::from_millis(20));
        let timeout = ProbeError::Timeout {
            op: "poll_samples".to_owned(),
            detail: "timed out".to_owned(),
        };

        tracker.record_error(&timeout);
        assert!(!fired.load(Ordering::SeqCst));
        assert_eq!(tracker.consecutive_errors, 1);

        tracker.record_success();
        assert_eq!(tracker.consecutive_errors, 0);
        assert!(tracker.first_error_at.is_none());

        tracker.record_error(&timeout);
        tracker.record_error(&timeout);
        assert!(!fired.load(Ordering::SeqCst));
        std::thread::sleep(Duration::from_millis(25));
        tracker.record_error(&timeout);
        assert!(fired.load(Ordering::SeqCst));
        assert!(tsdb
            .events_since(0)
            .iter()
            .any(|e| e.kind == EventKind::Disconnected));
    }

    #[test]
    fn tcp_only_disconnects_on_transport_loss_not_swd_or_single_timeout() {
        let (tracker, tsdb, fired) = tracker_for_test(1, Duration::ZERO);
        let mut tracker = tracker.for_probe(&probe_api::ProbeInfo {
            kind: probe_api::ProbeKind::XrDap,
            transport: probe_api::TransportKind::Tcp,
            ..Default::default()
        });
        for _ in 0..12 {
            tracker.record_error(&ProbeError::Memory {
                addr: 42,
                len: 4,
                detail: "SWD fault".into(),
            });
            tracker.record_error(&ProbeError::Timeout {
                op: "read".into(),
                detail: "delayed".into(),
            });
            tracker.record_error(&ProbeError::ProbeBusy {
                detail: "busy".into(),
            });
        }
        assert!(!fired.load(Ordering::SeqCst));
        for _ in 0..2 {
            tracker.record_error(&ProbeError::ProbeNotFound {
                selector: None,
                detail: "TCP reset".into(),
            });
        }
        assert!(fired.load(Ordering::SeqCst));
        assert_eq!(tsdb.events_since(0).len(), 1);
    }
}
