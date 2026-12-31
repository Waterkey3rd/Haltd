//! Capture on the owning controller. Decode immutable bytes off the probe thread.
use super::{Dap, Diagnostic, Handled};
use crate::disassembly::Window;
use crate::ws::Subscriptions;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
type Capture = Box<dyn FnOnce() -> Result<(Window, Option<(i64, u128)>), Diagnostic> + Send>;

use std::sync::{atomic::Ordering, Arc};

impl Dap {
    pub(super) fn disassemble(
        &mut self,
        args: &Value,
        socket: Option<Subscriptions>,
        reply: impl FnOnce(Handled) + Send + 'static,
    ) {
        let plugins = self.preview.plugins().clone();
        let Some(provider) = plugins.decoder().clone() else {
            return reply(Err("enable a decoder plugin first".into()));
        };
        if plugins.decoding.swap(true, Ordering::AcqRel) {
            return reply(Err("decoder busy".into()));
        }
        let stamp = self.preview.broker().stamp();
        let runtime = self.preview.clone();
        let snapshot_id = runtime.next_internal_request_id().0;
        let capture = match self.controller_io(|dap| {
            if let Some(socket) = &socket {
                if args["source"] == "snapshot" {
                    return dap.snapshot(args, socket.clone(), stamp);
                }
            }
            let window = dap.capture_code(args, socket.is_some())?;
            Ok(Box::new(move || Ok((window, None))) as Capture)
        }) {
            Ok(w) => w,
            Err(e) => {
                plugins.decoding.store(false, Ordering::Release);
                return reply(Err(e));
            }
        };
        let epoch = Arc::downgrade(&self.core.code_epoch);
        std::thread::spawn(move || {
            let result = capture().and_then(|(window, timing)| {
                if epoch.upgrade().is_none() {
                    return Err("stale code epoch".into());
                }
                let mut result = window.decode(&provider, socket.is_some())?;
                if let Some((start, elapsed)) = timing {
                    result["snapshotId"] = json!(snapshot_id.to_string());
                    result["capturedNs"] = json!(start.to_string());
                    result["durationNs"] = json!(elapsed.to_string());
                    result["atomic"] = json!(false);
                }
                Ok(result)
            });
            let current = epoch.upgrade().is_some()
                && runtime.broker().stamp() == stamp
                && socket.as_ref().is_none_or(connected)
                && plugins
                    .decoder()
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &provider));
            plugins.decoding.store(false, Ordering::Release);
            reply(if current {
                result
            } else {
                Err("stale disassembly window".into())
            });
        });
    }

    fn snapshot(
        &mut self,
        p: &Value,
        socket: Subscriptions,
        stamp: haltd_contracts::SessionStamp,
    ) -> Result<Capture, Diagnostic> {
        let owner = self.preview.dap_owner().ok_or("no controller")?;
        let broker = self.preview.broker().clone();
        let clock = self.app.tsdb().clone();
        let epoch = Arc::downgrade(&self.core.code_epoch);
        let session = self.session()?;
        let window = Window::plan(p, session.symbols().clone(), None, true, "snapshot")?;
        let (address, length) = (window.base, window.length);
        session.validate_flash_snapshot(address, length)?;
        let probe = session.probe_handle();
        let deadline = Instant::now() + Duration::from_millis(250);
        Ok(Box::new(move || {
            let mut pending = probe.call(
                probe_api::actor::Priority::P4,
                move |probe| -> Result<_, Diagnostic> {
                    if Instant::now() >= deadline
                        || epoch.upgrade().is_none()
                        || !connected(&socket)
                    {
                        return Err("snapshot expired".into());
                    }
                    broker
                        .try_snapshot_io(&owner, stamp, || {
                            let mut bytes = vec![0; length];
                            let start = clock.now_ns();
                            let t = Instant::now();
                            probe.read_mem(address, &mut bytes, probe_api::AccessWidth::Auto)?;
                            Ok((bytes, (start, t.elapsed().as_nanos())))
                        })
                        .map_err(|e| e.to_string())?
                },
            )?;
            loop {
                match pending.try_recv() {
                    Ok(result) => {
                        let (bytes, time) = result?;
                        return Ok((window.fill(bytes), Some(time)));
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                        if Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(1))
                    }
                    _ => return Err("snapshot expired or disconnected".into()),
                }
            }
        }))
    }

    fn capture_code(&mut self, p: &Value, web: bool) -> Result<Window, Diagnostic> {
        let source = if web {
            match p["source"].as_str() {
                Some("elf") => "elf",
                Some("target") => "target",
                _ => return Err("expected elf or target".into()),
            }
        } else {
            "target"
        };
        let stop = self.core.active_stop.map(|id| id.to_string());
        if source == "target"
            && (stop.is_none() || (web && p["stopId"].as_str() != stop.as_deref()))
        {
            return Err("expected current halted stop".into());
        }
        let session = self.session()?;
        Window::capture(
            p,
            session.symbols().clone(),
            (source == "target").then_some(session),
            stop,
            web,
        )
    }
}

fn connected(socket: &Subscriptions) -> bool {
    socket
        .try_lock()
        .is_ok_and(|s| s.live_socket && s.plugin_token.is_none() && s.operator.upgrade().is_some())
}
