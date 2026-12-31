//! Cortex-M SCS / DCRSR / DCRDR register definitions and direct core access.

use probe_api::cortex_m::RegisterSet;
pub use probe_api::cortex_m::{
    read_raw_reg_direct, write_raw_reg_direct, DCRDR, DCRSR, DCRSR_REGWNR, DHCSR, DHCSR_C_DEBUGEN,
    DHCSR_C_HALT, DHCSR_C_MASKINTS, DHCSR_KEY, DHCSR_S_HALT, DHCSR_S_REGRDY,
};
use probe_api::{ProbeBackend, ProbeBackendExt, Reg, Result};
use symbols::CoreRegisters;

pub const CPUID: u32 = 0xE000_ED00;
pub const ICSR: u32 = 0xE000_ED04;
pub const DFSR: u32 = 0xE000_ED30;
pub const DFSR_BKPT: u32 = 1 << 1;
pub const DFSR_DWTTRAP: u32 = 1 << 2;
pub const DFSR_VCATCH: u32 = 1 << 3;
pub const DFSR_EXTERNAL: u32 = 1 << 4;
pub const DFSR_ALL: u32 = 0x1F;

pub const DEMCR: u32 = 0xE000_EDFC;
pub const DEMCR_TRCENA: u32 = 1 << 24;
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

pub const FPCCR: u32 = 0xE000_EF34;
pub const MVFR0: u32 = 0xE000_EF40;

/// Read one architectural core or FPU register directly via CoreSight DCRSR/DCRDR.
pub fn read_core_reg_direct(probe: &mut dyn ProbeBackend, reg: Reg) -> Result<u32> {
    let mut out = [0];
    read_core_regs_direct(probe, &[reg], &mut out)?;
    Ok(out[0])
}

pub fn write_core_reg_direct(probe: &mut dyn ProbeBackend, reg: Reg, value: u32) -> Result<()> {
    let (sel, word) =
        RegisterSet::ALL.encode(reg, value, |id| read_raw_reg_direct(probe, id.into()))?;
    write_raw_reg_direct(probe, sel.into(), word)
}

pub fn read_core_regs_direct(
    probe: &mut dyn ProbeBackend,
    ids: &[Reg],
    out: &mut [u32],
) -> Result<()> {
    RegisterSet::ALL.read(ids, out, |id| read_raw_reg_direct(probe, id.into()))
}

/// Read standard unwinding registers `R0..=R15`, `xPSR`, `MSP`, `PSP` directly.
pub fn read_all_core_regs_direct(probe: &mut dyn ProbeBackend) -> Result<CoreRegisters> {
    let mut registers = CoreRegisters::default();
    for (i, slot) in registers.r.iter_mut().enumerate() {
        *slot = read_raw_reg_direct(probe, i as u32)?;
    }
    registers.xpsr = read_raw_reg_direct(probe, 16)?;
    registers.msp = read_raw_reg_direct(probe, 17)?;
    registers.psp = read_raw_reg_direct(probe, 18)?;
    Ok(registers)
}

/// Mask or unmask PendSV/SysTick/external interrupts during halting single-step.
pub fn set_mask_interrupts(probe: &mut dyn ProbeBackend, enable: bool) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    let value =
        DHCSR_KEY | DHCSR_C_DEBUGEN | DHCSR_C_HALT | if enable { DHCSR_C_MASKINTS } else { 0 };
    probe.write_u32(DHCSR, value)
}

/// Read `DFSR` and clear its sticky halt-reason bits.
pub fn read_and_clear_dfsr(probe: &mut dyn ProbeBackend) -> Result<u32> {
    probe.architecture().require_cortex_m()?;
    let value = probe.read_u32(DFSR)?;
    probe.write_u32(DFSR, value & DFSR_ALL)?;
    Ok(value)
}

/// Read `DHCSR.S_HALT`.
pub fn is_halted_dhcsr(probe: &mut dyn ProbeBackend) -> Result<bool> {
    probe.architecture().require_cortex_m()?;
    Ok(probe.read_u32(DHCSR)? & DHCSR_S_HALT != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_mock::MockProbe;

    #[test]
    fn dcrsr_selector_20_read_modify_write_preserves_sibling_bytes() {
        let mut mock = MockProbe::new();
        mock.set_reg(Reg::Primask, 0x01);
        mock.set_reg(Reg::Basepri, 0x20);
        mock.set_reg(Reg::Faultmask, 0x00);
        mock.set_reg(Reg::Control, 0x03);

        write_core_reg_direct(&mut mock, Reg::Primask, 0x00).unwrap();
        assert_eq!(read_core_reg_direct(&mut mock, Reg::Primask).unwrap(), 0x00);
        assert_eq!(read_core_reg_direct(&mut mock, Reg::Basepri).unwrap(), 0x20);
        assert_eq!(
            read_core_reg_direct(&mut mock, Reg::Faultmask).unwrap(),
            0x00
        );
        assert_eq!(read_core_reg_direct(&mut mock, Reg::Control).unwrap(), 0x03);

        write_core_reg_direct(&mut mock, Reg::Control, 0x02).unwrap();
        assert_eq!(read_core_reg_direct(&mut mock, Reg::Basepri).unwrap(), 0x20);
        assert_eq!(read_core_reg_direct(&mut mock, Reg::Control).unwrap(), 0x02);
    }

    #[test]
    fn dcrsr_fpu_registers_round_trip() {
        let mut mock = MockProbe::new();
        write_core_reg_direct(&mut mock, Reg::S(0), 0x3F80_0000).unwrap();
        write_core_reg_direct(&mut mock, Reg::S(31), 0x4040_0000).unwrap();
        write_core_reg_direct(&mut mock, Reg::Fpscr, 0x2000_0010).unwrap();

        assert_eq!(
            read_core_reg_direct(&mut mock, Reg::S(0)).unwrap(),
            0x3F80_0000
        );
        assert_eq!(
            read_core_reg_direct(&mut mock, Reg::S(31)).unwrap(),
            0x4040_0000
        );
        assert_eq!(
            read_core_reg_direct(&mut mock, Reg::Fpscr).unwrap(),
            0x2000_0010
        );
    }

    #[test]
    fn read_core_regs_direct_reads_general_special_and_fpu_regs() {
        let mut mock = MockProbe::new();
        mock.set_reg(Reg::R(0), 0x1111_2222);
        mock.set_reg(Reg::R(15), 0x0800_0101);
        mock.set_reg(Reg::Xpsr, 0x0100_0000);
        mock.set_reg(Reg::Basepri, 0x40);
        mock.set_reg(Reg::Control, 0x02);
        mock.set_reg(Reg::S(5), 0xCAFE_BABE);

        let ids = [
            Reg::R(0),
            Reg::PC,
            Reg::Xpsr,
            Reg::Basepri,
            Reg::Control,
            Reg::S(5),
        ];
        let mut out = [0u32; 6];
        read_core_regs_direct(&mut mock, &ids, &mut out).unwrap();
        assert_eq!(
            out,
            [
                0x1111_2222,
                0x0800_0101,
                0x0100_0000,
                0x40,
                0x02,
                0xCAFE_BABE
            ]
        );
    }
}
