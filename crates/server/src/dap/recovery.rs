//! The session moves to a recovery worker. Completion shares the controller's
//! FIFO with DAP and RPC requests: writes received during the gap are rejected.
use super::{binding_of, Dap, StopReason, MAIN_THREAD};
use crate::control::Incoming;
use engine::session::Session;
use probe_api::{ProbeError, ProbeKind, Recovery};
use serde_json::json;
use std::sync::{mpsc::Sender, Arc};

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
        if self.preview.is_none() || self.steps.active().is_some() {
            return false;
        }
        self.session.as_ref().is_some_and(|s| {
            s.probe_kind() == ProbeKind::XrDap
                && (s.transport() == probe_api::TransportKind::Tcp
                    || s.capabilities().link_profile == probe_api::LinkProfile::WirelessHighLatency)
        })
    }

    /// Reconcile hardware FPB slots on schedule; returns `false` when preview enters failure.
    pub(super) fn reconcile_fpb_snapshot(&mut self, tolerate_jitter: bool) -> bool {
        if self.steps.active().is_some() || Instant::now() < self.next_fpb_poll {
            return true;
        }
        self.next_fpb_poll = Instant::now() + Duration::from_millis(500);
        let Some(session) = self.session.as_mut() else {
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
            Err(e) if self.preview.is_some() => {
                self.fail_debug_operation(format!("FPB snapshot failed: {e}"));
                false
            }
            Err(e) => {
                tracing::debug!("FPB snapshot failed: {e}");
                true
            }
        }
    }

    pub(crate) fn recover_transport(&mut self, sender: &Sender<Incoming>) {
        if let Some(budget) = &self.recovery {
            if let Err(e) = budget.remaining() {
                self.stop_recovery(&e.to_string());
            }
            return;
        }
        let Some(session) = &self.session else { return };
        if self.finished
            || session.probe_kind() != ProbeKind::XrDap
            || !self.sampler.take_recovery()
        {
            return;
        }
        if self.preview.is_some() {
            // The stable reconnect worker cannot re-establish broker authority.
            self.fail_debug_operation("XR-DAP transport lost; reconnect to recover".into());
            return;
        }
        if let Err(e) = session.ensure_runnable() {
            self.client
                .console(&format!("XR-DAP recovery disabled: {e}"));
            return;
        }
        let budget = Arc::new(Recovery::for_transport(session.transport()));
        self.forget_handles();
        let mut session = self.session.take().expect("checked session");
        self.recovery = Some(budget.clone());
        self.client
            .console("XR-DAP disconnected; checking the original probe and target…");
        let sender = sender.clone();
        let worker = std::thread::Builder::new()
            .name("xrdap-recovery".into())
            .spawn(move || {
                let result = session
                    .recover_with(&budget)
                    .map(|()| Box::new(session))
                    .map_err(|e| e.to_string());
                drop(budget);
                let _ = sender.send(Incoming::Recovered(result));
            });
        if let Err(e) = worker {
            self.stop_recovery(&e.to_string());
        }
    }

    pub(super) fn stop_recovery(&mut self, reason: &str) {
        if let Some(budget) = self.recovery.take() {
            budget.cancel();
            self.finished = true;
            self.client
                .console(&format!("XR-DAP recovery stopped: {reason}; attach again"));
            self.client.event("terminated", json!({}));
        }
    }

    pub(crate) fn recovered(&mut self, result: Result<Box<Session>, String>) {
        let Some(budget) = &self.recovery else { return };
        if let Err(e) = budget.remaining() {
            self.stop_recovery(&e.to_string());
            return;
        }
        let session = match result {
            Ok(session) => session,
            Err(reason) => {
                self.stop_recovery(&reason);
                return;
            }
        };
        self.recovery = None;
        self.sampler.bind_recovered(binding_of(&session));
        self.client.event(
            "haltd/bound",
            json!({"capabilities":session.capabilities(),"reconnected":true}),
        );
        self.session = Some(*session);
        self.client
            .console("XR-DAP reconnected; fresh recording, no writes replayed");
        if self.is_running() {
            self.note_running();
            self.client.event(
                "continued",
                json!({"threadId":MAIN_THREAD,"allThreadsContinued":true}),
            );
        } else {
            self.report_stop(&StopReason::Pause);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{control::Control, dap::Client, protocol::read_message};
    use std::{
        io::BufReader,
        net::{TcpListener, TcpStream},
        sync::{atomic::AtomicBool, mpsc},
        time::Duration,
    };

    fn pending(budget: &Arc<Recovery>) -> (Dap, BufReader<TcpStream>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let client = Client::new(listener.accept().unwrap().0);
        let sampler = sampler::Sampler::new(Arc::new(tsdb::Tsdb::default()));
        let mut dap = Dap::new(client, None, Arc::new(AtomicBool::new(false)), sampler);
        dap.recovery = Some(budget.clone());
        (dap, BufReader::new(reader))
    }

    #[test]
    fn pending_session_rejects_writes_and_stop_cancels_without_waiting() {
        let budget = Arc::new(Recovery::for_transport(probe_api::TransportKind::Tcp));
        let (mut dap, mut reader) = pending(&budget);
        assert!(dap.control(Control::Go).is_err());
        assert!(dap.handle(&json!({"command":"writeMemory", "seq":1})));
        let response = read_message(&mut reader).unwrap().unwrap();
        assert_eq!(response["success"], false);
        assert!(response["message"]
            .as_str()
            .unwrap()
            .contains("not executed"));
        assert!(dap.handle(&json!({"command":"terminate","seq":2})));
        assert!(budget.remaining().is_err());
        assert_eq!(read_message(&mut reader).unwrap().unwrap()["success"], true);
        assert_eq!(
            read_message(&mut reader).unwrap().unwrap()["event"],
            "terminated"
        );
        dap.recovered(Err("late worker result".into()));
        assert!(dap.recovery.is_none() && dap.session.is_none());
    }

    #[test]
    fn deadline_terminates_even_if_the_worker_has_not_replied() {
        let budget = Arc::new(Recovery::new(Some(Duration::ZERO)));
        let (mut dap, mut reader) = pending(&budget);
        let (tx, _rx) = mpsc::channel();
        dap.recover_transport(&tx);
        assert!(dap.finished && dap.recovery.is_none());
        assert_eq!(
            read_message(&mut reader).unwrap().unwrap()["event"],
            "output"
        );
        assert_eq!(
            read_message(&mut reader).unwrap().unwrap()["event"],
            "terminated"
        );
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
