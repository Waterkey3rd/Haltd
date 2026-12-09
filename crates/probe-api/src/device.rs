//! Cortex-M post-connect configuration helpers (DESIGN §5.2.4).

use crate::{Probe, ProbeExt, Result};

const DEMCR: u32 = 0xE000_EDFC;
const DEMCR_TRCENA: u32 = 1 << 24;
const DEMCR_VC_MMERR: u32 = 1 << 4;
const DEMCR_VC_NOCPERR: u32 = 1 << 5;
const DEMCR_VC_CHKERR: u32 = 1 << 6;
const DEMCR_VC_STATERR: u32 = 1 << 7;
const DEMCR_VC_BUSERR: u32 = 1 << 8;
const DEMCR_VC_INTERR: u32 = 1 << 9;
const DEMCR_VC_HARDERR: u32 = 1 << 10;

/// DEMCR vector-catch bits for each fault an editor can ask to stop on.
pub const VC_HARDFAULT: u32 = DEMCR_VC_HARDERR | DEMCR_VC_INTERR;
pub const VC_BUSFAULT: u32 = DEMCR_VC_BUSERR;
pub const VC_MEMMANAGE: u32 = DEMCR_VC_MMERR;
pub const VC_USAGEFAULT: u32 = DEMCR_VC_STATERR | DEMCR_VC_CHKERR | DEMCR_VC_NOCPERR;
pub const VC_ALL_FAULTS: u32 = VC_HARDFAULT | VC_BUSFAULT | VC_MEMMANAGE | VC_USAGEFAULT;

const DWT_CTRL: u32 = 0xE000_1000;
const DWT_CTRL_CYCCNTENA: u32 = 1;

#[derive(Clone, Debug, Default)]
pub struct PostConnectOptions {
    /// `VC_*` bits: which fault handlers halt on entry. The others are cleared.
    pub vector_catch: u32,
    /// Names from target overlay `freeze` to stop while the core is halted.
    pub freeze_on_halt: Vec<String>,
}

/// Turn on the DWT cycle counter without resetting it.
pub fn enable_cycle_counter(probe: &mut dyn Probe) -> Result<()> {
    probe.modify_u32(DEMCR, DEMCR_TRCENA, 0)?;
    probe.modify_u32(DWT_CTRL, DWT_CTRL_CYCCNTENA, 0)
}

/// Configure CoreSight fault vector-catch bits in `DEMCR`.
pub fn set_vector_catch(probe: &mut dyn Probe, vector_catch: u32) -> Result<()> {
    probe.modify_u32(DEMCR, vector_catch, VC_ALL_FAULTS & !vector_catch)
}
