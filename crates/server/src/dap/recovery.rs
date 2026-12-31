//! XR-DAP tolerates bounded passive snapshot jitter, never replays target writes.
use super::Dap;
use probe_api::{ProbeError, ProbeKind};
use std::time::{Duration, Instant};

/// Match the XR TCP transport's three consecutive timeout threshold. Separate
/// counters prevent successful status polls from masking persistent FPB failures.
pub(super) fn missed_snapshot(misses: &mut u8, error: &ProbeError) -> bool {
    if !matches!(
        error,
        ProbeError::Timeout { .. } | ProbeError::ProbeBusy { .. }
    ) {
        return false;
    }
    *misses = misses.saturating_add(1);
    *misses < 3
}

impl Dap {
    /// True only for preview wireless/TCP XR-DAP passive status/FPB snapshots outside stepping.
    pub(super) fn should_tolerate_snapshot_jitter(&self) -> bool {
        if self.core.steps.active().is_some() {
            return false;
        }
        self.core.session.as_ref().is_some_and(|s| {
            s.probe_kind() == ProbeKind::XrDap
                && (s.transport() == probe_api::TransportKind::Tcp
                    || s.capabilities().link_profile == probe_api::LinkProfile::WirelessHighLatency)
        })
    }

    /// Reconcile hardware FPB slots on schedule; returns `false` when preview enters failure.
    pub(super) fn reconcile_fpb_snapshot(&mut self, tolerate_jitter: bool) -> bool {
        if self.core.steps.active().is_some() || Instant::now() < self.next_fpb_poll {
            return true;
        }
        self.next_fpb_poll = Instant::now() + Duration::from_millis(500);
        let Some(session) = self.core.session.as_mut() else {
            return true;
        };
        match session.reconcile_hardware_breakpoints() {
            Ok(changed) => {
                self.fpb_misses = 0;
                self.report_breakpoint_changes(&changed);
                true
            }
            Err(engine::session::EngineError::Probe(ref e))
                if tolerate_jitter && missed_snapshot(&mut self.fpb_misses, e) =>
            {
                true
            }
            Err(e) => {
                self.fail_debug_operation(format!("FPB snapshot failed: {e}"));
                false
            }
        }
    }

    pub(crate) fn check_transport(&mut self) {
        if !self.finished
            && self
                .core
                .session
                .as_ref()
                .is_some_and(|s| s.probe_kind() == ProbeKind::XrDap)
            && self.sampler.take_recovery()
        {
            self.fail_debug_operation("XR-DAP transport lost; reconnect to recover".into());
        }
    }
}

#[cfg(test)]
#[test]
fn wireless_snapshot_grace_is_bounded_and_never_masks_disconnect() {
    let mut misses = 0;
    let timeout = ProbeError::Timeout {
        op: "poll".into(),
        detail: "late".into(),
    };
    assert!(missed_snapshot(&mut misses, &timeout));
    assert!(!missed_snapshot(&mut misses, &ProbeError::NotConnected));
    assert!(!missed_snapshot(&mut misses, &ProbeError::ActorStopped));
    assert!(missed_snapshot(
        &mut misses,
        &ProbeError::ProbeBusy {
            detail: "busy".into()
        }
    ));
    assert!(!missed_snapshot(&mut misses, &timeout));
}
