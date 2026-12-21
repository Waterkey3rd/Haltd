//! The session moves to a recovery worker. Completion shares the controller's
//! FIFO with DAP and RPC requests: writes received during the gap are rejected.
use super::{binding_of, Dap, StopReason, MAIN_THREAD};
use crate::control::Incoming;
use engine::session::Session;
use probe_api::{ProbeKind, Recovery};
use serde_json::json;
use std::sync::{mpsc::Sender, Arc};

impl Dap {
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
