//! Single-executor hardware seam and backend admission policy for preview mode.
//!
//! Callers on the data channel, WebUI, or offline views never receive a
//! [`ProbeHandle`]. Every hardware action admitted by
//! [`haltd_session::broker::ControlBroker`] passes through one
//! [`HardwareExecutor`] bound to the session's single actor.

use std::sync::mpsc;
use std::sync::Arc;

use haltd_session::broker::{ControlIntentKind, RamBatch};
use probe_api::actor::{Priority, ProbeHandle};
use probe_api::{AccessWidth, Probe, ProbeBackendExt, ProbeKind, ResetKind};

use crate::control::ControlBus;

/// Admission is not verification. See the Pack matrix for per-axis HIL evidence.
pub const ENABLED_BACKENDS: &[&str] = &[
    ProbeKind::JLink.as_str(),
    ProbeKind::ProbeRs.as_str(),
    #[cfg(feature = "xrdap")]
    ProbeKind::XrDap.as_str(),
];

/// Auto is a discovery request, never a concrete hardware identity.
pub fn backend_supported(kind: ProbeKind) -> Result<(), String> {
    if kind == ProbeKind::Auto {
        return Ok(());
    }
    opened_probe_supported(kind)
}

pub fn opened_probe_supported(kind: ProbeKind) -> Result<(), String> {
    if ENABLED_BACKENDS.contains(&kind.as_str()) {
        Ok(())
    } else {
        Err(format!("{kind} is not an enabled physical preview backend"))
    }
}

/// Single hardware execution seam used exclusively by [`super::V2Runtime`]
/// after [`haltd_session::broker::ControlBroker`] admission succeeds.
pub trait HardwareExecutor: Send + Sync {
    /// Quarantine an uncertain link without issuing a target command.
    fn retire(&self) {}
    fn read_ram(&self, addr: u32, len: usize) -> Result<Vec<u8>, String> {
        self.read_ram_batch(&[(addr, len)])
            .pop()
            .ok_or("empty RAM reply")?
    }
    fn read_ram_batch(&self, spans: &[(u32, usize)]) -> RamBatch;
    fn write_param(
        &self,
        addr: u32,
        size_bytes: u8,
        type_name: &str,
        value: f64,
    ) -> Result<(), String>;
    fn execute_control(&self, intent: ControlIntentKind) -> Result<(), String>;
    fn read_fault_registers(&self) -> Result<(engine::fault::FaultRegisters, bool), String>;
    fn is_halted(&self) -> Result<bool, String>;
}

/// Placeholder executor active when no target probe is bound (e.g. offline view mode).
#[derive(Debug, Default)]
pub struct NoHardwareExecutor;

impl HardwareExecutor for NoHardwareExecutor {
    fn read_ram_batch(&self, spans: &[(u32, usize)]) -> RamBatch {
        vec![Err("no target probe is connected".to_owned()); spans.len()]
    }

    fn write_param(
        &self,
        _addr: u32,
        _size_bytes: u8,
        _type_name: &str,
        _value: f64,
    ) -> Result<(), String> {
        Err("no target probe is connected".to_owned())
    }

    fn execute_control(&self, _intent: ControlIntentKind) -> Result<(), String> {
        Err("no target probe is connected".to_owned())
    }

    fn read_fault_registers(&self) -> Result<(engine::fault::FaultRegisters, bool), String> {
        Err("no target probe is connected".to_owned())
    }

    fn is_halted(&self) -> Result<bool, String> {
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

impl HardwareExecutor for ProbeHandleExecutor {
    fn retire(&self) {
        self.handle.retire();
    }

    fn read_ram_batch(&self, spans: &[(u32, usize)]) -> RamBatch {
        let count = spans.len();
        let mut buffers: Vec<_> = spans
            .iter()
            .map(|&(addr, len)| (addr, vec![0; len]))
            .collect();
        self.handle
            .call_blocking(Priority::P3, move |probe: &mut dyn Probe| {
                let mut reads: Vec<_> = buffers
                    .iter_mut()
                    .map(|(addr, buf)| probe_api::ScatterRead::new(*addr, buf, AccessWidth::Auto))
                    .collect();
                if let Err(e) = probe.read_scatter(&mut reads) {
                    return vec![Err(e.to_string()); count];
                }
                let statuses: Vec<_> = reads.into_iter().map(|r| r.status).collect();
                buffers
                    .into_iter()
                    .zip(statuses)
                    .map(|((_, buf), status)| status.map(|_| buf).map_err(|e| e.to_string()))
                    .collect()
            })
            .unwrap_or_else(|e| vec![Err(e.to_string()); count])
    }

    fn write_param(
        &self,
        addr: u32,
        size_bytes: u8,
        type_name: &str,
        value: f64,
    ) -> Result<(), String> {
        let encoded = encode_param_bytes(size_bytes, type_name, value)?;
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
                let (tx, rx) = mpsc::channel();
                bus.send(intent, tx);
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

    fn read_fault_registers(&self) -> Result<(engine::fault::FaultRegisters, bool), String> {
        self.handle
            .call_blocking(Priority::P3, |probe: &mut dyn Probe| {
                let cpuid = probe.read_u32(0xE000_ED00).map_err(|e| e.to_string())?;
                if targets::cortex_m_type(cpuid).is_none() {
                    return Err(format!(
                        "non-Cortex-M CPUID {cpuid:#010x}: SCS fault registers unavailable"
                    ));
                }
                let regs = engine::fault::FaultRegisters::read(probe).map_err(|e| e.to_string())?;
                let halted = probe.is_halted().unwrap_or(false);
                Ok((regs, halted))
            })
            .map_err(|e| e.to_string())?
    }

    fn is_halted(&self) -> Result<bool, String> {
        self.handle
            .call_blocking(Priority::P3, |probe: &mut dyn Probe| probe.is_halted())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParamEncoding {
    Float,
    Signed,
    Unsigned,
}

fn classify_param_encoding(size_bytes: u8, type_name: &str) -> Result<ParamEncoding, String> {
    let lower = type_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Err("parameter type_name must not be empty".to_owned());
    }
    if matches!(lower.as_str(), "f32" | "float" | "f64" | "double") {
        if matches!(size_bytes, 4 | 8) {
            return Ok(ParamEncoding::Float);
        }
        return Err(format!(
            "floating-point type {type_name:?} cannot have size {size_bytes} bytes"
        ));
    }
    if matches!(
        lower.as_str(),
        "bool"
            | "_bool"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
    ) || lower.contains("unsigned")
        || lower.starts_with("uint")
    {
        return Ok(ParamEncoding::Unsigned);
    }
    if matches!(
        lower.as_str(),
        "i8" | "i16"
            | "i32"
            | "i64"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "char"
            | "short"
            | "int"
            | "long"
            | "long long"
    ) || lower.contains("signed")
        || lower.starts_with("int")
    {
        return Ok(ParamEncoding::Signed);
    }
    Err(format!(
        "unsupported parameter scalar type {type_name:?} ({size_bytes} bytes)"
    ))
}

fn require_whole_in_range(value: f64, min: f64, max: f64, label: &str) -> Result<(), String> {
    if value.fract() != 0.0 {
        return Err(format!(
            "integer parameter ({label}) requires a whole number, got {value}"
        ));
    }
    if value < min || value > max {
        return Err(format!(
            "parameter value {value} is out of range for {label} [{min}, {max}]"
        ));
    }
    Ok(())
}

/// Encode a finite numeric tuning value to little-endian target memory bytes
/// strictly matching its declared scalar type and width.
pub fn encode_param_bytes(size_bytes: u8, type_name: &str, value: f64) -> Result<Vec<u8>, String> {
    if !value.is_finite() {
        return Err("parameter value must be finite".to_owned());
    }
    let encoding = classify_param_encoding(size_bytes, type_name)?;
    match (encoding, size_bytes) {
        (ParamEncoding::Float, 4) => {
            let f = value as f32;
            if !f.is_finite() {
                return Err(format!("parameter value {value} overflows f32"));
            }
            Ok(f.to_le_bytes().to_vec())
        }
        (ParamEncoding::Float, 8) => Ok(value.to_le_bytes().to_vec()),
        (ParamEncoding::Unsigned, 1) => {
            let max = if matches!(
                type_name.trim().to_ascii_lowercase().as_str(),
                "bool" | "_bool"
            ) {
                1.0
            } else {
                f64::from(u8::MAX)
            };
            require_whole_in_range(value, 0.0, max, type_name)?;
            Ok(vec![value as u8])
        }
        (ParamEncoding::Unsigned, 2) => {
            require_whole_in_range(value, 0.0, f64::from(u16::MAX), type_name)?;
            Ok((value as u16).to_le_bytes().to_vec())
        }
        (ParamEncoding::Unsigned, 4) => {
            require_whole_in_range(value, 0.0, f64::from(u32::MAX), type_name)?;
            Ok((value as u32).to_le_bytes().to_vec())
        }
        (ParamEncoding::Unsigned, 8) => {
            // Exact integers representable in f64 stop at 2^53.
            require_whole_in_range(value, 0.0, 9_007_199_254_740_992.0, type_name)?;
            Ok((value as u64).to_le_bytes().to_vec())
        }
        (ParamEncoding::Signed, 1) => {
            require_whole_in_range(value, f64::from(i8::MIN), f64::from(i8::MAX), type_name)?;
            Ok((value as i8).to_le_bytes().to_vec())
        }
        (ParamEncoding::Signed, 2) => {
            require_whole_in_range(value, f64::from(i16::MIN), f64::from(i16::MAX), type_name)?;
            Ok((value as i16).to_le_bytes().to_vec())
        }
        (ParamEncoding::Signed, 4) => {
            require_whole_in_range(value, f64::from(i32::MIN), f64::from(i32::MAX), type_name)?;
            Ok((value as i32).to_le_bytes().to_vec())
        }
        (ParamEncoding::Signed, 8) => {
            require_whole_in_range(
                value,
                -9_007_199_254_740_992.0,
                9_007_199_254_740_992.0,
                type_name,
            )?;
            Ok((value as i64).to_le_bytes().to_vec())
        }
        (_, other) => Err(format!("unsupported parameter size {other} bytes")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_param_bytes_respects_scalar_type_without_float_corruption() {
        assert_eq!(
            encode_param_bytes(4, "f32", 1.5).unwrap(),
            1.5_f32.to_le_bytes()
        );
        assert_eq!(
            encode_param_bytes(4, "i32", -42.0).unwrap(),
            (-42_i32).to_le_bytes()
        );
        assert_eq!(
            encode_param_bytes(4, "u32", 42.0).unwrap(),
            42_u32.to_le_bytes()
        );
        assert_eq!(
            encode_param_bytes(2, "u16", 60_000.0).unwrap(),
            60_000_u16.to_le_bytes()
        );
        assert_eq!(
            encode_param_bytes(1, "i8", -10.0).unwrap(),
            (-10_i8).to_le_bytes()
        );
        assert!(encode_param_bytes(4, "i32", 1.5).is_err());
        assert!(encode_param_bytes(4, "u32", -1.0).is_err());
        assert!(encode_param_bytes(1, "bool", 2.0).is_err());
    }
}
