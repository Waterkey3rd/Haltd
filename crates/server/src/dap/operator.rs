//! Narrow, opt-in delegation on the controller thread. Never forward a
//! caller-supplied DAP command or grant specification.
use super::{Dap, Handled};
use crate::control::OperatorRequest;
use crate::rpc::entry_gate::feedback_to_json;
use haltd_session::broker::{
    BrokerPhase, FeedbackOutcome, ParamGrantSpec, ParamPlaceSpec, ParamWriteRequest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct WebControl {
    browser: bool,
    key: Option<String>,
    issued: Option<Instant>,
    // Rotation invalidates every socket without keeping a connection registry.
    binding: Arc<()>,
}

impl WebControl {
    pub(super) fn configure(&mut self, option: &Value) {
        self.browser = option == true;
        // Embedded hosts provide a fresh random secret for their own views.
        self.key = option
            .as_str()
            .filter(|key| key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(str::to_owned);
    }
}

impl Dap {
    pub(super) fn enable_web_control(&mut self) {
        let web = &mut self.web_control;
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
            self.client.console(&format!(
                "Haltd WebUI (private, 120s): http://127.0.0.1:{port}/timeline#operator={key}"
            ));
            web.key = Some(key);
        }
    }

    pub(crate) fn operator(&mut self, request: OperatorRequest) -> Handled {
        let p = &request.params;
        let runtime = self.preview.clone();
        let broker = runtime.broker();
        let stamp = broker.stamp();
        let target = broker.target();
        let owner = runtime.dap_owner().ok_or("no controller")?;
        if self.finished
            || self.steps.closing()
            || self.session.is_none()
            // configurationDone replies before run-to-main. A handshake can wait
            // for the bind, but an old hardware command must never execute.
            || (request.method!="operator.pair" && request.queued.elapsed() > Duration::from_secs(1))
            || broker.phase() != BrokerPhase::Idle
            || broker.owner().as_ref() != Some(&owner)
        {
            return Err("controller unavailable or busy".into());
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
                return Ok(
                    json!({"sessionId":stamp.session_id.to_string(),"generation":stamp.generation.get(),"firmwareDigest":target.firmware_digest.as_ref()}),
                );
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
            "rtt.send" => {
                let data = p["data"].as_str().ok_or("missing RTT data")?;
                if data.is_empty() || data.len() > 4096 {
                    return Err("expected 1–4096 RTT bytes".into());
                }
                self.send_rtt(p)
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
            "param.tune" => self.tune(p),
            "svd.list" => self.controller_io(|dap| dap.peripheral_list()),
            "svd.read" => self.controller_io(|dap| dap.peripheral_read(p)),
            _ => Err("unsupported operator request".into()),
        }
    }

    fn tune(&self, p: &Value) -> Handled {
        let runtime = &self.preview;
        let owner = runtime.dap_owner().ok_or("no DAP control")?;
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
        let stamp = broker.stamp();
        // Keep this exact-value grant under the controller identity. A
        // data-channel client cannot reuse it by copying a public grantee ID.
        let grant = broker.grant_param_at(
            runtime.next_internal_request_id(),
            owner.clone(),
            ParamGrantSpec {
                grantee: owner.clone(),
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
            "paired Live Watch",
            Some((stamp, broker.target())),
        );
        let FeedbackOutcome::ParamGranted {
            grant_id, version, ..
        } = grant.outcome
        else {
            return Ok(feedback_to_json(&grant));
        };
        let hw = runtime.hardware();
        let result = broker.write_param(
            ParamWriteRequest {
                request_id: runtime.next_internal_request_id(),
                requester: owner,
                stamp,
                grant_id,
                value,
                expected_version: version,
                reason: "paired Live Watch".into(),
            },
            |addr, size, ty, value| hw.write_param(addr, size, ty, value),
        );
        Ok(feedback_to_json(&result))
    }
}
