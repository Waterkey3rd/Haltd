//! Facts about the selected core, independent of transport and probe vendor.
use crate::{ProbeError, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoreArchitecture {
    CortexM,
    RiscV32,
    RiscV64,
}

impl CoreArchitecture {
    /// The current engine only implements Cortex-M. Reject other architectures
    /// before opening a debug connection or issuing any CoreSight traffic.
    pub fn require_cortex_m(self) -> Result<()> {
        match self {
            Self::CortexM => Ok(()),
            other => Err(ProbeError::Unsupported(format!(
                "no Cortex-M debug operations for {other:?}"
            ))),
        }
    }
}

/// A target byte address. Narrow only at a backend boundary, after checking
/// both the offset and the last byte of the transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address(pub u64);

impl Address {
    pub fn offset(self, delta: i64) -> Result<Self> {
        self.0
            .checked_add_signed(delta)
            .map(Self)
            .ok_or_else(|| ProbeError::Other("address overflow".into()))
    }

    pub fn range32(self, len: usize) -> Result<u32> {
        let end = self.0.checked_add(len.saturating_sub(1) as u64);
        if !end.is_some_and(|n| u32::try_from(n).is_ok()) {
            return Err(ProbeError::Other(format!(
                "address range outside 32-bit target: {:#x} + {len}",
                self.0
            )));
        }
        Ok(self.0 as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn narrow_only_after_checking_the_entire_range() {
        assert_eq!(Address(0xffff_ffff).range32(1).unwrap(), u32::MAX);
        assert!(Address(0xffff_ffff).range32(2).is_err());
        assert!(Address(0x1_0000_0004).range32(1).is_err());
        assert!(Address(0).offset(i64::MIN).is_err());
        assert!(Address(u64::MAX).offset(1).is_err());
        assert_eq!(
            Address(0x1_0000_0004)
                .offset(-5)
                .unwrap()
                .range32(1)
                .unwrap(),
            u32::MAX
        );
    }
}
