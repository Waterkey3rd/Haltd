//! Narrow, actor-local surface for the synchronous step path. In particular
//! never forward a raw vendor hook, flash backend or a periodic sampler.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, ConnectCfg, Probe, ProbeCapabilities,
    ProbeError, ProbeInfo, Reg, ResetKind, Result, TargetInfo,
};

use super::{Gate, Owner, Phase};

pub(super) struct GuardedProbe {
    inner: Box<dyn Probe>,
    gate: Arc<Gate>,
    binding: Arc<AtomicU64>,
    connected: bool,
}

impl GuardedProbe {
    pub(super) fn new(inner: Box<dyn Probe>, gate: Arc<Gate>, binding: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            gate,
            binding,
            connected: false,
        }
    }

    // Only one engine can issue calls, and all its jobs complete synchronously
    // before the coordinator releases the operation. A client release cancels
    // that operation but must let it drain. Transport loss revokes even cleanup.
    fn check(&self) -> Result<()> {
        match &self.gate.lock().phase {
            Phase::Starting if self.connected => Ok(()),
            Phase::Stepping(op) if self.binding.load(Ordering::Acquire) == op.id.sequence => Ok(()),
            _ => Err(ProbeError::NotConnected),
        }
    }

    fn io<T>(&mut self, write: bool, f: impl FnOnce(&mut dyn Probe) -> Result<T>) -> Result<T> {
        self.check()?;
        let result = f(self.inner.as_mut());
        // The engine may catch an error (e.g. a register-cache cross-check).
        // Do not let a later fallback hide a lost link or an uncertain write.
        if let Err(error) = &result {
            if write
                || matches!(
                    error,
                    ProbeError::NotConnected
                        | ProbeError::Timeout { .. }
                        | ProbeError::ActorStopped
                )
            {
                self.gate.lock().recovery_required(error.to_string());
            }
        }
        result
    }
}

impl Probe for GuardedProbe {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        self.inner.architecture()
    }
    fn info(&self) -> ProbeInfo {
        self.inner.info()
    }

    fn capabilities(&self) -> ProbeCapabilities {
        self.inner.capabilities()
    }

    fn connect(&mut self, config: &ConnectCfg) -> Result<TargetInfo> {
        if self.connected || !matches!(self.gate.lock().phase, Phase::Starting) {
            return Err(ProbeError::NotConnected);
        }
        let target = self.inner.connect(config)?;
        self.connected = true;
        Ok(target)
    }

    fn disconnect(&mut self) -> Result<()> {
        if !self.connected || self.gate.lock().owner != Owner::Retired {
            return Err(ProbeError::NotConnected);
        }
        self.connected = false;
        self.inner.disconnect()
    }

    fn halt(&mut self) -> Result<()> {
        self.io(true, |p| p.halt())
    }

    fn resume(&mut self) -> Result<()> {
        self.io(true, |p| p.resume())
    }

    fn step_instr(&mut self) -> Result<()> {
        self.io(true, |p| p.step_instr())
    }

    fn reset(&mut self, _: ResetKind, _: bool) -> Result<()> {
        Err(ProbeError::Unsupported("reset during step".into()))
    }

    fn is_halted(&mut self) -> Result<bool> {
        self.io(false, |p| p.is_halted())
    }

    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        self.io(false, |p| p.read_core_regs(ids, out))
    }

    fn write_core_reg(&mut self, _: Reg, _: u32) -> Result<()> {
        Err(ProbeError::Unsupported("register write during step".into()))
    }

    fn read_mem(&mut self, addr: u32, buf: &mut [u8], width: AccessWidth) -> Result<()> {
        self.io(false, |p| p.read_mem(addr, buf, width))
    }

    fn write_mem(&mut self, addr: u32, data: &[u8], width: AccessWidth) -> Result<()> {
        self.io(true, |p| p.write_mem(addr, data, width))
    }

    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        // Keep capability reporting faithful even after revocation; set_bp and
        // clear_bp enforce check() via io() so callers do not fall back to raw
        // FPB writes or misreport Flash breakpoints as unsupported.
        self.inner.breakpoint_hook()?;
        Some(self)
    }
}

impl BreakpointHook for GuardedProbe {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> Result<BpHandle> {
        self.io(true, |p| {
            p.breakpoint_hook()
                .ok_or(ProbeError::NotConnected)?
                .set_bp(addr, kind)
        })
    }

    fn clear_bp(&mut self, handle: BpHandle) -> Result<()> {
        self.io(true, |p| {
            p.breakpoint_hook()
                .ok_or(ProbeError::NotConnected)?
                .clear_bp(handle)
        })
    }
}
