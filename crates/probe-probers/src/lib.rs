//! In-process Cortex-M backend. The actor owns this value; Core borrows
//! never escape an operation and attach consumes the only open handle.
mod discovery;
mod error;
mod flash;
mod memory;
mod registers;

pub use discovery::{list, matches_selector, Candidate};
pub use flash::{download_elf, program_elf, read_elf};
use probe_api::cortex_m::RegisterSet;
use probe_api::{
    AccessWidth, ConnectCfg, FlashBackend, Interface, ProbeBackend, ProbeCapabilities, ProbeError,
    ProbeInfo, Reg, ResetKind, Result, TargetInfo,
};
use probe_rs::{
    probe::{Probe, WireProtocol},
    Core, CoreType, MemoryInterface, Permissions, Session,
};
use std::time::Duration;
use targets::TargetRegistry;

const HALT_TIMEOUT: Duration = Duration::from_millis(500);
const CPUID: u64 = 0xe000_ed00;

enum State {
    Open(Probe),
    Attached {
        session: Box<Session>,
        regs: RegisterSet,
        connect: ConnectCfg,
    },
    Released,
}

pub struct ProbeRs {
    state: State,
    info: ProbeInfo,
}

impl ProbeRs {
    fn opened(probe: Probe, info: ProbeInfo) -> Self {
        Self {
            state: State::Open(probe),
            info,
        }
    }

    fn session(&mut self) -> Result<&mut Session> {
        match &mut self.state {
            State::Attached { session, .. } => Ok(session),
            _ => Err(ProbeError::NotConnected),
        }
    }

    fn register_set(&self) -> Result<RegisterSet> {
        match &self.state {
            State::Attached { regs, .. } => Ok(*regs),
            _ => Err(ProbeError::NotConnected),
        }
    }

    fn connect_cfg(&self) -> Result<&ConnectCfg> {
        match &self.state {
            State::Attached { connect, .. } => Ok(connect),
            _ => Err(ProbeError::NotConnected),
        }
    }

    fn core(&mut self) -> Result<Core<'_>> {
        self.session()?.core(0).map_err(|e| error::core("core", e))
    }
}

fn resolve(cfg: &ConnectCfg) -> Result<probe_rs::Target> {
    if cfg.speed_khz == 0 {
        return Err(ProbeError::Unsupported("zero interface clock".into()));
    }
    TargetRegistry::for_workspace(cfg.workspace.as_deref())
        .map_err(|e| error::connect("load target catalog", &cfg.device, e))?
        .target_for_attach(&cfg.device)
        .map_err(|e| error::connect("resolve target", &cfg.device, e))
}

// The driver's core type comes from the requested description. Independently
// check the silicon part before handing the session to engine or FlashLoader.
fn check_cpuid(expected: CoreType, info: &TargetInfo) -> Result<()> {
    let actual = targets::cortex_m_type(info.cpuid).ok_or_else(|| {
        ProbeError::Unsupported(format!("unknown Cortex-M CPUID {:#010x}", info.cpuid))
    })?;
    if expected != actual {
        return Err(ProbeError::ConnectFailed {
            target: info.device.clone(),
            detail: format!("expected {expected:?}, read CPUID {:#010x}", info.cpuid),
        });
    }
    Ok(())
}

fn attach(mut probe: Probe, cfg: &ConnectCfg) -> Result<(Session, TargetInfo, RegisterSet)> {
    let target = resolve(cfg)?;
    let expected = target.cores[0].core_type;
    let protocol = match cfg.interface {
        Interface::Swd => WireProtocol::Swd,
        Interface::Jtag => WireProtocol::Jtag,
    };
    probe
        .select_protocol(protocol)
        .map_err(|e| error::connect("select protocol", &cfg.device, e))?;
    let speed_khz = probe
        .set_speed(cfg.speed_khz)
        .map_err(|e| error::connect("set speed", &cfg.device, e))?;
    // Default permissions deliberately do not allow mass erase during attach.
    let mut session = probe
        .attach(target, Permissions::default())
        .map_err(|e| error::connect("attach", &cfg.device, e))?;
    let mut core = session
        .core(0)
        .map_err(|e| error::connect("core 0", &cfg.device, e))?;
    if core.core_type() != expected || !expected.is_cortex_m() {
        return Err(ProbeError::Unsupported(format!(
            "unexpected core {:?}",
            core.core_type()
        )));
    }
    let cpuid = core
        .read_word_32(CPUID)
        .map_err(|e| error::connect("CPUID", &cfg.device, e))?;
    let halted = core
        .status()
        .map_err(|e| error::connect("initial status", &cfg.device, e))?
        .is_halted();
    let hw_breakpoints = core
        .available_breakpoint_units()
        .map_err(|e| error::connect("FPB", &cfg.device, e))?;
    let regs = RegisterSet {
        baseline: expected == CoreType::Armv6m || (cpuid >> 4) & 0xfff == 0xd20,
        fpu: core
            .fpu_support()
            .map_err(|e| error::connect("FPU support", &cfg.device, e))?,
    };
    drop(core);
    Ok((
        session,
        TargetInfo {
            device: cfg.device.clone(),
            speed_khz,
            cpuid,
            hw_breakpoints,
            halted,
        },
        regs,
    ))
}

impl ProbeBackend for ProbeRs {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        probe_api::CoreArchitecture::CortexM
    }
    fn info(&self) -> ProbeInfo {
        self.info.clone()
    }

    fn capabilities(&self) -> ProbeCapabilities {
        ProbeCapabilities {
            // Unmeasured: use the common HostPoll policy, not a hardware sampling claim.
            supports_pin_reset: false,
            clears_hw_breakpoints: true,
            ..ProbeCapabilities::default()
        }
    }

    fn connect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        let probe = match std::mem::replace(&mut self.state, State::Released) {
            State::Open(probe) => probe,
            attached @ State::Attached { .. } => {
                self.state = attached;
                return Err(ProbeError::ProbeBusy {
                    detail: "already attached".into(),
                });
            }
            State::Released => return Err(ProbeError::NotConnected),
        };
        let (session, info, regs) = attach(probe, cfg)?;
        check_cpuid(session.target().cores[0].core_type, &info)?;
        self.state = State::Attached {
            session: Box::new(session),
            regs,
            connect: cfg.clone(),
        };
        Ok(info)
    }

    fn disconnect(&mut self) -> Result<()> {
        self.state = State::Released;
        Ok(())
    }

    fn halt(&mut self) -> Result<()> {
        self.core()?
            .halt(HALT_TIMEOUT)
            .map(|_| ())
            .map_err(|e| error::core("halt", e))
    }
    fn resume(&mut self) -> Result<()> {
        let mut core = self.core()?;
        if core
            .status()
            .map_err(|e| error::core("status", e))?
            .is_halted()
        {
            core.run().map_err(|e| error::core("resume", e))?;
        }
        Ok(())
    }
    fn step_instr(&mut self) -> Result<()> {
        self.core()?
            .step()
            .map(|_| ())
            .map_err(|e| error::core("step", e))
    }
    fn reset(&mut self, kind: ResetKind, halt_after: bool) -> Result<()> {
        let mut core = self.core()?;
        if kind != ResetKind::Normal {
            return Err(ProbeError::Unsupported(format!("{kind:?} reset")));
        }
        if halt_after {
            core.reset_and_halt(HALT_TIMEOUT)
                .map(|_| ())
                .map_err(|e| error::core("reset and halt", e))
        } else {
            core.reset().map_err(|e| error::core("reset", e))
        }
    }
    fn is_halted(&mut self) -> Result<bool> {
        // Core::status consumes DFSR. Leave halt reasons for engine.
        self.core()?
            .read_word_32(0xe000_edf0)
            .map(|v| v & (1 << 17) != 0)
            .map_err(|e| error::core("DHCSR", e))
    }
    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        let set = self.register_set()?;
        registers::read(&mut self.core()?, set, ids, out)
    }
    fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
        let set = self.register_set()?;
        registers::write(&mut self.core()?, set, id, v)
    }
    fn read_mem(&mut self, addr: u32, buf: &mut [u8], width: AccessWidth) -> Result<()> {
        memory::read(&mut self.core()?, addr, buf, width)
    }
    fn write_mem(&mut self, addr: u32, buf: &[u8], width: AccessWidth) -> Result<()> {
        memory::write(&mut self.core()?, addr, buf, width)
    }
    fn flash_backend(&mut self) -> Option<&mut dyn FlashBackend> {
        Some(self)
    }
}

#[cfg(test)]
mod tests;
