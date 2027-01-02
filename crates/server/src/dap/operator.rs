//! Narrow, opt-in delegation on the controller thread. Never forward a
//! caller-supplied DAP command or grant specification.
use super::{Dap, Handled};
use crate::control::OperatorRequest;
use crate::rpc::entry_gate::feedback_to_json;
use haltd_session::broker::{
    BrokerPhase, ParamGrantSpec, ParamPlaceSpec, Requester, TargetIdentity,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct WebControl {
    browser: bool,
    open_once: bool,
    workspace: Option<std::path::PathBuf>,
    workbench: Option<Arc<crate::workbench::Slot>>,
    key: Option<String>,
    issued: Option<Instant>,
    // Rotation invalidates every socket without keeping a connection registry.
    binding: Arc<()>,
}

impl WebControl {
    pub(super) fn configure(&mut self, args: &Value) {
        let option = &args["webControl"];
        self.browser = option == true;
        self.open_once = self.browser && args["openWebUI"] == true;
        if self.browser && args["workbenchActions"] == true {
            self.workspace = args["workspaceFolder"].as_str().map(Into::into);
        }
        // Embedded hosts provide a fresh random secret for their own views.
        self.key = option
            .as_str()
            .filter(|key| key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(str::to_owned);
    }
}

// Only a locally constructed loopback URL is passed to the OS, never DAP
// arguments. Keep the controller responsive even if the browser runs in foreground.
fn open_workbench(url: String) {
    use std::process::{Command, Stdio};
    let _ = std::thread::Builder::new()
        .name("open-webui".into())
        .spawn(move || {
            #[cfg(target_os = "windows")]
            let mut command = Command::new("rundll32.exe");
            #[cfg(target_os = "windows")]
            command.arg("url.dll,FileProtocolHandler");
            #[cfg(target_os = "macos")]
            let mut command = Command::new("/usr/bin/open");
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            let mut command = Command::new("xdg-open");

            // Launcher diagnostics may contain the private URL.
            let _ = command
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
}

impl Dap {
    pub(super) fn enable_web_control(&mut self) {
        let web = &mut self.web_control;
        web.workbench = None;
        web.binding = Arc::new(());
        web.issued = Some(Instant::now());
        if web.browser {
            web.key = None;
            let mut bytes = [0u8; 32];
            if getrandom::fill(&mut bytes).is_err() {
                self.client.console("Cannot create WebUI link");
                return;
            }
            let key = blake3::hash(&bytes).to_hex().to_string();
            let port = self.preview.profile().http_port;
            let url = format!("http://127.0.0.1:{port}/timeline#operator={key}");
            web.key = Some(key);
            self.client
                .console(&format!("Haltd WebUI (private, 120s): {url}"));
            // Reload rotates the key but must not spawn another browser tab.
            if std::mem::take(&mut web.open_once) {
                open_workbench(url);
            }
        }
    }

    pub(crate) fn operator(
        &mut self,
        request: OperatorRequest,
        reply: crate::control::ControlReply,
    ) {
        let mut reply = Some(reply);
        let result = self.route_operator(request, &mut reply);
        if let Some(tx) = reply {
            let _ = tx.send(result);
        }
    }

    fn route_operator(
        &mut self,
        request: OperatorRequest,
        reply: &mut Option<crate::control::ControlReply>,
    ) -> Handled {
        let p = &request.params;
        let runtime = self.preview.clone();
        let broker = runtime.broker();
        let stamp = broker.stamp();
        let target = broker.target();
        let owner = runtime.dap_owner().ok_or("no controller")?;
        if self.finished
            || self.core.steps.closing()
            || self.core.session.is_none()
            // configurationDone replies before run-to-main. A handshake can wait
            // for the bind, but an old hardware command must never execute.
            || (request.method!="operator.pair" && request.queued.elapsed() > Duration::from_secs(1))
            || broker.phase() != BrokerPhase::Idle
            || broker.owner().as_ref() != Some(&owner)
        {
            return Err("controller unavailable or busy".into());
        }
        if request.method == "workbench.add" {
            let slot = self
                .web_control
                .workbench
                .as_ref()
                .ok_or("pair the workbench first")?;
            return slot
                .lock()
                .expect("workbench link")
                .as_ref()
                .ok_or("browser closed")?
                .send(p);
        }
        {
            let web = &mut self.web_control;
            let mut socket = request.socket.lock().expect("subscription lock");
            if !socket.live_socket || socket.plugin_token.is_some() {
                return Err("invalid operator connection".into());
            }
            if request.method == "operator.pair" {
                let issued = web.issued.ok_or("web control disabled")?;
                if p["key"] != web.key.as_deref().ok_or("link expired or already used")?
                    || (web.browser && issued.elapsed() > Duration::from_secs(120))
                {
                    return Err("invalid or expired operator link".into());
                }
                if web.browser {
                    web.key = None;
                }
                socket.operator = Arc::downgrade(&web.binding);
                let binding = json!({"sessionId":stamp.session_id.to_string(),"generation":stamp.generation.get(),"firmwareDigest":target.firmware_digest.as_ref()});
                if let Some(root) = &web.workspace {
                    match crate::workbench::Link::pair(
                        root,
                        runtime.profile(),
                        &mut socket,
                        binding.clone(),
                    ) {
                        Ok(link) => web.workbench = Some(link),
                        Err(e) => self
                            .client
                            .console(&format!("Haltd workbench actions unavailable: {e}")),
                    }
                }
                return Ok(binding);
            }
            if !socket.operator.ptr_eq(&Arc::downgrade(&web.binding))
                || p["sessionId"] != stamp.session_id.to_string()
                || p["generation"] != stamp.generation.get()
                || p["firmwareDigest"] != target.firmware_digest.as_ref()
            {
                return Err("unpaired or stale operator connection".into());
            }
        }
        match request.method.as_str() {
            "disassembly.window" => {
                let tx = reply.take().ok_or("missing workbench reply channel")?;
                self.disassemble(p, Some(request.socket), move |result| {
                    let _ = tx.send(result);
                });
                Ok(Value::Null)
            }
            "debug.status" => self.controller_io(|dap| {
                let stop = dap.core.active_stop.map(|id| id.to_string());
                if p.get("knownStopId")
                    .is_some_and(|known| *known == json!(stop))
                {
                    return Ok(json!({"unchanged":true}));
                }
                let pc = if stop.is_some() {
                    Some(format!("{:#010x}", dap.session()?.halted_pc()?))
                } else {
                    None
                };
                let decoder = dap.preview.plugins().decoder().is_some();
                Ok(json!({"decoder":decoder,"stopId":stop,"pc":pc}))
            }),
            "debug.locals" => self.controller_io(|dap| dap.operator_locals(p)),
            "debug.setLocal" => self.controller_io(|dap| dap.operator_set_local(p)),
            "debug.watchpoint" => self.custom_watchpoint(p),
            "debug.step" => {
                use engine::step::{StepGranularity, StepKind};
                let kind = match p["kind"].as_str() {
                    Some("into") => StepKind::Into,
                    Some("over") => StepKind::Over,
                    Some("out") => StepKind::Out,
                    _ => return Err("expected into, over or out".into()),
                };
                if p["stopId"] != self.core.active_stop.ok_or("core is running")?.to_string() {
                    return Err("stale stop".into());
                }
                if let Some(result) =
                    self.core
                        .steps
                        .reserve(&runtime, crate::controller::Ingress::Step, None)
                {
                    result?;
                    return Err("step unavailable".into());
                }
                if let Err(error) = self.core.prepare_step(&runtime, None) {
                    self.core.steps.take();
                    return Err(error);
                }
                self.forget_handles();
                self.execute_step(kind, StepGranularity::Instruction)?;
                Ok(json!({"accepted":true,"stopId":self.core.active_stop.map(|id|id.to_string())}))
            }
            "stream.send" => {
                if p["source"] != "rtt" {
                    return Err("unsupported stream output".into());
                }
                let channel = p["channel"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or("invalid down channel")?;
                if p.get("bytes").is_some() == p.get("bytesBase64").is_some()
                    || p["bytes"].as_array().is_some_and(|b| b.len() > 4096)
                    || p["bytesBase64"].as_str().is_some_and(|b| b.len() > 5464)
                {
                    return Err("supply 1–4096 bytes as bytes or bytesBase64".into());
                }
                let data = crate::rpc::parse_bytes_payload(p).map_err(|e| e.message)?;
                if data.is_empty() || data.len() > 4096 {
                    return Err("expected 1–4096 bytes".into());
                }
                self.controller_io(|dap| {
                    let written = dap.app.rtt().write(channel, data)?;
                    Ok(json!({"written":written}))
                })
            }
            "control.execute" => {
                let intent = crate::rpc::broker_rpc::parse_intent(p).map_err(|e| e.message)?;
                let fb = broker.execute_owner_control(
                    runtime.next_internal_request_id(),
                    owner,
                    stamp,
                    intent,
                    "paired WebUI",
                    |intent| self.control(intent).map(|_| ()).map_err(|e| e.message),
                );
                Ok(feedback_to_json(&fb))
            }
            "symbols.write" => self.edit_symbol(p, &owner, stamp),
            "param.tune" => self.tune(p, owner, stamp, target),
            "svd.list" => self.controller_io(|dap| dap.peripheral_list()),
            "svd.read" => self.controller_io(|dap| dap.peripheral_read(p)),
            _ => Err("unsupported operator request".into()),
        }
    }

    fn tune(
        &self,
        p: &Value,
        owner: Requester,
        stamp: haltd_contracts::SessionStamp,
        identity: TargetIdentity,
    ) -> Handled {
        let runtime = &self.preview;
        let broker = runtime.broker();
        let target = self.sampler.capture_target().ok_or("no target bound")?;
        if p["firmwareDigest"] != target.symbols.hash() {
            return Err("stale firmware".into());
        }
        let symbol = p["symbol"].as_str().ok_or("missing symbol")?;
        let value = p["value"].as_f64().ok_or("invalid value")?;
        let visualizers = target
            .visualizers
            .as_ref()
            .map(|v| v as &dyn symbols::VirtualMembers);
        let (addr, size, ty) =
            runtime.resolve_parameter(&target.symbols, visualizers, symbol, value)?;
        let hw = runtime.hardware();
        let result = broker.tune_once(
            runtime.next_internal_request_id(),
            (stamp, identity),
            ParamGrantSpec {
                grantee: owner,
                symbol: symbol.into(),
                type_name: ty.into(),
                place: ParamPlaceSpec::FixedPlainRam {
                    addr,
                    size_bytes: size as u8,
                },
                min_value: value,
                max_value: value,
                min_interval_ns: 1,
                ttl_ns: 1_000_000_000,
                initial_value: None,
            },
            |addr, size, ty, value| hw.write_param(addr, size, ty, value),
        );
        Ok(feedback_to_json(&result))
    }
}

#[cfg(test)]
mod browser_tests {
    use super::*;

    #[test]
    fn opening_requires_explicit_browser_delegation() {
        for control in [
            json!(false),
            Value::Null,
            json!("a".repeat(64)),
            json!(true),
        ] {
            for open in [Value::Null, json!(false), json!("true"), json!(true)] {
                let mut web = WebControl::default();
                web.configure(&json!({"webControl":control,"openWebUI":open}));
                assert_eq!(web.open_once, control == true && open == true);
                assert_eq!(web.key.as_deref(), control.as_str());
            }
        }
    }
}
