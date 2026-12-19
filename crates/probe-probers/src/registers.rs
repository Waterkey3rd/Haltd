//! Adapt the architectural register set to probe-rs Core reads and writes.
use crate::error;
use probe_api::{cortex_m::RegisterSet, ProbeError, Reg, Result};
use probe_rs::{Core, RegisterId};

fn check_halted(core: &mut Core<'_>) -> Result<()> {
    // Update probe-rs' cached run state only when registers are needed. Polling
    // Core::status on every tick would consume DFSR before engine sees it.
    if !core
        .status()
        .map_err(|e| error::core("register status", e))?
        .is_halted()
    {
        return Err(ProbeError::Other(
            "register access requires a halted core".into(),
        ));
    }
    Ok(())
}

fn word(core: &mut Core<'_>, id: u16) -> Result<u32> {
    core.read_core_reg(RegisterId(id))
        .map_err(|e| error::core("read register", e))
}

pub fn read(core: &mut Core<'_>, set: RegisterSet, ids: &[Reg], out: &mut [u32]) -> Result<()> {
    check_halted(core)?;
    set.read(ids, out, |id| word(core, id))
}

pub fn write(core: &mut Core<'_>, set: RegisterSet, reg: Reg, value: u32) -> Result<()> {
    check_halted(core)?;
    let (id, value) = set.encode(reg, value, |id| word(core, id))?;
    core.write_core_reg(RegisterId(id), value)
        .map_err(|e| error::core("write register", e))
}
