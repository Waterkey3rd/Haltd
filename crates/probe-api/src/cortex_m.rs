//! Cortex-M DCRSR selectors. The four mask/control registers share selector 20.
use crate::{ProbeError, Reg, Result};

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
