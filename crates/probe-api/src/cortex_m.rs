//! Cortex-M DCRSR selectors. The four mask/control registers share selector 20.
use crate::{ProbeBackend, ProbeBackendExt, ProbeError, Result};

use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Reg {
    /// R0..=R15.
    R(u8),
    Xpsr,
    Msp,
    Psp,
    Primask,
    Basepri,
    Faultmask,
    Control,
    Fpscr,
    /// S0..=S31.
    S(u8),
}

impl Reg {
    pub const SP: Reg = Reg::R(13);
    pub const LR: Reg = Reg::R(14);
    pub const PC: Reg = Reg::R(15);
}

pub const GENERAL_NAMES: [&str; 16] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "sp", "lr",
    "pc",
];
pub const SPECIAL: [(&str, Reg); 7] = [
    ("xpsr", Reg::Xpsr),
    ("msp", Reg::Msp),
    ("psp", Reg::Psp),
    ("primask", Reg::Primask),
    ("basepri", Reg::Basepri),
    ("faultmask", Reg::Faultmask),
    ("control", Reg::Control),
];

pub fn register_named(name: &str) -> Option<Reg> {
    if let Some(n) = GENERAL_NAMES.iter().position(|&s| s == name) {
        return Some(Reg::R(n as u8));
    }
    if let Some((_, id)) = SPECIAL.iter().find(|(s, _)| *s == name) {
        return Some(*id);
    }
    if name == "fpscr" {
        return Some(Reg::Fpscr);
    }
    Some(Reg::S(
        name.strip_prefix('s')?.parse().ok().filter(|n| *n < 32)?,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Field {
    id: u16,
    shift: Option<u32>,
}

impl Field {
    fn resolve(reg: Reg, minimal: bool, fpu: bool) -> Result<Self> {
        let (id, shift) = match reg {
            Reg::R(n @ 0..=15) => (u16::from(n), None),
            Reg::Xpsr => (16, None),
            Reg::Msp => (17, None),
            Reg::Psp => (18, None),
            Reg::Primask => (20, Some(0)),
            Reg::Basepri if !minimal => (20, Some(8)),
            Reg::Faultmask if !minimal => (20, Some(16)),
            Reg::Control => (20, Some(24)),
            Reg::Fpscr if fpu => (33, None),
            Reg::S(n @ 0..=31) if fpu => (64 + u16::from(n), None),
            _ => return Err(ProbeError::Unsupported(format!("register {reg:?}"))),
        };
        Ok(Self { id, shift })
    }

    fn extract(self, word: u32) -> u32 {
        self.shift.map_or(word, |s| word >> s & 0xff)
    }

    fn insert(self, old: u32, v: u32) -> u32 {
        self.shift
            .map_or(v, |s| (old & !(0xff << s)) | ((v & 0xff) << s))
    }
}

/// Architectural selectors shared by raw DCRSR transfers and Core-based drivers.
#[derive(Clone, Copy, Debug)]
pub struct RegisterSet {
    pub baseline: bool,
    pub fpu: bool,
}

impl RegisterSet {
    /// For raw transfers whose callers already chose which registers to request.
    pub const ALL: Self = Self {
        baseline: false,
        fpu: true,
    };

    pub fn read(
        self,
        ids: &[Reg],
        out: &mut [u32],
        mut word: impl FnMut(u16) -> Result<u32>,
    ) -> Result<()> {
        if ids.len() != out.len() {
            return Err(ProbeError::Other("register count mismatch".into()));
        }
        let mut extra = None;
        for (&reg, slot) in ids.iter().zip(out) {
            let field = Field::resolve(reg, self.baseline, self.fpu)?;
            let value = if field.shift.is_some() {
                if let Some(v) = extra {
                    v
                } else {
                    let v = word(field.id)?;
                    extra = Some(v);
                    v
                }
            } else {
                word(field.id)?
            };
            *slot = field.extract(value);
        }
        Ok(())
    }

    /// Produce a single selector/value write, preserving sibling mask bytes.
    pub fn encode(
        self,
        reg: Reg,
        value: u32,
        word: impl FnOnce(u16) -> Result<u32>,
    ) -> Result<(u16, u32)> {
        let field = Field::resolve(reg, self.baseline, self.fpu)?;
        let old = if field.shift.is_some() {
            word(field.id)?
        } else {
            0
        };
        Ok((field.id, field.insert(old, value)))
    }
}

pub const DHCSR: u32 = 0xE000_EDF0;
pub const DHCSR_KEY: u32 = 0xA05F_0000;
pub const DHCSR_C_DEBUGEN: u32 = 1 << 0;
pub const DHCSR_C_HALT: u32 = 1 << 1;
pub const DHCSR_C_MASKINTS: u32 = 1 << 3;
pub const DHCSR_S_REGRDY: u32 = 1 << 16;
pub const DHCSR_S_HALT: u32 = 1 << 17;

pub const DCRSR: u32 = 0xE000_EDF4;
pub const DCRSR_REGWNR: u32 = 1 << 16;
pub const DCRDR: u32 = 0xE000_EDF8;

const DCRDR_POLL_ATTEMPTS: usize = 32;

fn wait_regrdy(probe: &mut dyn ProbeBackend, op: &'static str, reg_sel: u32) -> Result<()> {
    for _ in 0..DCRDR_POLL_ATTEMPTS {
        let dhcsr = probe.read_u32(DHCSR)?;
        if dhcsr & DHCSR_S_REGRDY != 0 {
            return Ok(());
        }
    }
    Err(ProbeError::Timeout {
        op: op.to_owned(),
        detail: format!("CoreSight DHCSR.S_REGRDY timed out for selector {reg_sel}"),
    })
}

/// Read a raw ARM CoreSight `DCRSR` selector (`0..=0x7F`) via `DCRSR`/`DCRDR`.
pub fn read_raw_reg_direct(probe: &mut dyn ProbeBackend, reg_sel: u32) -> Result<u32> {
    probe.architecture().require_cortex_m()?;
    probe.write_u32(DCRSR, reg_sel & 0x7F)?;
    wait_regrdy(probe, "dcrsr_read", reg_sel)?;
    probe.read_u32(DCRDR)
}

/// Write a raw ARM CoreSight `DCRSR` selector (`0..=0x7F`) via `DCRDR`/`DCRSR`.
pub fn write_raw_reg_direct(probe: &mut dyn ProbeBackend, reg_sel: u32, value: u32) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    probe.write_u32(DCRDR, value)?;
    probe.write_u32(DCRSR, (reg_sel & 0x7F) | DCRSR_REGWNR)?;
    wait_regrdy(probe, "dcrsr_write", reg_sel)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_touch_requested_extra_field() {
        for (index, r) in [Reg::Primask, Reg::Basepri, Reg::Faultmask, Reg::Control]
            .into_iter()
            .enumerate()
        {
            let f = Field::resolve(r, false, false).unwrap();
            assert_eq!(f.id, 20);
            assert_eq!(f.extract(0x04030201), index as u32 + 1);
            assert_eq!(f.insert(0xffffffff, 0), !(0xff << (8 * index)));
        }
    }
    #[test]
    fn only_resolve_present_registers() {
        assert_eq!(Field::resolve(Reg::S(31), false, true).unwrap().id, 95);
        assert_eq!(Field::resolve(Reg::Fpscr, false, true).unwrap().id, 33);
        assert!(Field::resolve(Reg::Basepri, true, false).is_err());
        assert!(Field::resolve(Reg::Faultmask, true, false).is_err());
        assert!(Field::resolve(Reg::S(0), false, false).is_err());
        assert!(Field::resolve(Reg::S(32), false, true).is_err());
        assert!(Field::resolve(Reg::R(16), false, true).is_err());
    }
}
