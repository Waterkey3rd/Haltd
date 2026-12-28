//! Single-executor hardware seam and backend admission policy for preview mode.
//!
//! Callers on the data channel, WebUI, or offline views never receive a
//! [`ProbeHandle`]. Every hardware action admitted by
//! [`haltd_session::broker::ControlBroker`] passes through one
//! [`PreviewHardwareExecutor`] bound to the session's single actor.

use std::sync::mpsc;
use std::sync::Arc;

use haltd_session::broker::ControlIntentKind;
use probe_api::actor::{Priority, ProbeHandle};
use probe_api::{AccessWidth, Probe, ProbeKind, ResetKind};

use crate::control::{Control, ControlBus};

/// Admission is not verification. See the Pack matrix for per-axis HIL evidence.
pub const PREVIEW_SUPPORTED_BACKENDS: &[&str] = &[
    ProbeKind::JLink.as_str(),
    ProbeKind::ProbeRs.as_str(),
    #[cfg(feature = "xrdap")]
    ProbeKind::XrDap.as_str(),
];

/// Auto is a discovery request, never a concrete hardware identity.
pub fn preview_backend_supported(kind: ProbeKind) -> Result<(), String> {
    if kind == ProbeKind::Auto {
        return Ok(());
    }
    preview_opened_probe_supported(kind)
}

pub fn preview_opened_probe_supported(kind: ProbeKind) -> Result<(), String> {
    if PREVIEW_SUPPORTED_BACKENDS.contains(&kind.as_str()) {
        Ok(())
    } else {
        Err(format!("{kind} is not an enabled physical preview backend"))
    }
}

/// Single hardware execution seam used exclusively by [`super::PreviewRuntime`]
/// after [`haltd_session::broker::ControlBroker`] admission succeeds.
pub trait PreviewHardwareExecutor: Send + Sync {
    /// Quarantine an uncertain link without issuing a target command.
    fn retire(&self) {}
    fn read_ram(&self, addr: u32, len: usize) -> Result<Vec<u8>, String>;
    fn write_param(&self, addr: u32, size_bytes: u8, value: f64) -> Result<(), String>;
    fn execute_control(&self, intent: ControlIntentKind) -> Result<(), String>;
}

/// Placeholder executor active when no target probe is bound (e.g. offline view mode).
#[derive(Debug, Default)]
pub struct NoHardwareExecutor;

impl PreviewHardwareExecutor for NoHardwareExecutor {
    fn read_ram(&self, _addr: u32, _len: usize) -> Result<Vec<u8>, String> {
        Err("no target probe is connected".to_owned())
    }

    fn write_param(&self, _addr: u32, _size_bytes: u8, _value: f64) -> Result<(), String> {
        Err("no target probe is connected".to_owned())
    }

    fn execute_control(&self, _intent: ControlIntentKind) -> Result<(), String> {
        Err("no target probe is connected".to_owned())
    }
}

/// Single-actor hardware executor wrapping the active session's [`ProbeHandle`]
/// and optional [`ControlBus`]. Never spawns a second `ProbeActor`.
pub struct ProbeHandleExecutor {
    handle: ProbeHandle,
    control: Option<Arc<ControlBus>>,
}

impl ProbeHandleExecutor {
    pub fn new(handle: ProbeHandle, control: Option<Arc<ControlBus>>) -> Self {
        Self { handle, control }
    }
}

impl PreviewHardwareExecutor for ProbeHandleExecutor {
    fn retire(&self) {
        self.handle.retire();
    }

    fn read_ram(&self, addr: u32, len: usize) -> Result<Vec<u8>, String> {
        let result = self
            .handle
            .call_blocking(Priority::P3, move |probe: &mut dyn Probe| {
                let mut buf = vec![0u8; len];
                probe.read_mem(addr, &mut buf, AccessWidth::Auto)?;
                Ok::<Vec<u8>, probe_api::ProbeError>(buf)
            });
        match result {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(err)) => Err(err.to_string()),
            Err(err) => Err(err.to_string()),
        }
    }

    fn write_param(&self, addr: u32, size_bytes: u8, value: f64) -> Result<(), String> {
        let encoded = encode_param_bytes(size_bytes, value)?;
        let width = match size_bytes {
            1 => AccessWidth::U8,
            2 => AccessWidth::U16,
            4 | 8 => AccessWidth::U32,
            other => {
                return Err(format!("unsupported parameter byte size {other}"));
            }
        };
        let result = self
            .handle
            .call_blocking(Priority::P3, move |probe: &mut dyn Probe| {
                probe.write_mem(addr, &encoded, width)
            });
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(err.to_string()),
            Err(err) => Err(err.to_string()),
        }
    }

    fn execute_control(&self, intent: ControlIntentKind) -> Result<(), String> {
        if let Some(bus) = &self.control {
            if bus.has_controller() {
                let command = match intent {
                    ControlIntentKind::Halt => Control::Halt,
                    ControlIntentKind::Go => Control::Go,
                    ControlIntentKind::Reset { halt } => Control::Reset { halt },
                };
                let (tx, rx) = mpsc::channel();
                bus.send(command, tx);
                return match rx.recv() {
                    Ok(Ok(_)) => Ok(()),
                    Ok(Err(diag)) => Err(diag.message),
                    Err(_) => Err("controller loop closed before completing intent".to_owned()),
                };
            }
        }
        let result = self
            .handle
            .call_blocking(Priority::P0, move |probe: &mut dyn Probe| match intent {
                ControlIntentKind::Halt => probe.halt(),
                ControlIntentKind::Go => probe.resume(),
                ControlIntentKind::Reset { halt } => probe.reset(ResetKind::Normal, halt),
            });
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(err.to_string()),
            Err(err) => Err(err.to_string()),
        }
    }
}

/// Encode a finite numeric tuning value to little-endian target memory bytes.
pub fn encode_param_bytes(size_bytes: u8, value: f64) -> Result<Vec<u8>, String> {
    if !value.is_finite() {
        return Err("parameter value must be finite".to_owned());
    }
    match size_bytes {
        1 => Ok(vec![value.round().clamp(0.0, f64::from(u8::MAX)) as u8]),
        2 => {
            let v = value
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            Ok(v.to_le_bytes().to_vec())
        }
        4 => {
            let f = value as f32;
            if !f.is_finite() {
                return Err(format!("parameter value {value} overflows f32"));
            }
            Ok(f.to_le_bytes().to_vec())
        }
        8 => Ok(value.to_le_bytes().to_vec()),
        other => Err(format!("unsupported parameter size {other} bytes")),
    }
}
