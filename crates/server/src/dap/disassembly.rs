//! Capture on the owning controller. Decode immutable bytes off the probe thread.
use super::{Dap, Diagnostic, Handled};
use crate::disassembly::Window;
use serde_json::Value;
use std::sync::{atomic::Ordering, Arc};

impl Dap {
    pub(super) fn disassemble(
        &mut self,
        args: &Value,
        web: bool,
        reply: impl FnOnce(Handled) + Send + 'static,
    ) {
        let plugins = self.preview.plugins().clone();
        let Some(provider) = plugins.decoder.lock().unwrap().clone() else {
            return reply(Err("enable a decoder plugin first".into()));
        };
        if plugins.decoding.swap(true, Ordering::AcqRel) {
            return reply(Err("decoder busy".into()));
        }
        let window = match self.controller_io(|dap| dap.capture_code(args, web)) {
            Ok(w) => w,
            Err(e) => {
                plugins.decoding.store(false, Ordering::Release);
                return reply(Err(e));
            }
        };
        let epoch = Arc::downgrade(&self.core.code_epoch);
        std::thread::spawn(move || {
            let result = window.decode(&provider, web);
            let current = epoch.upgrade().is_some()
                && plugins
                    .decoder
                    .lock()
                    .unwrap()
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
            && (stop.is_none() || (web && p["stopId"] != stop.as_deref().unwrap()))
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
