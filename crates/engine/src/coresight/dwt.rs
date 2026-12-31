//! Cortex-M DWT watchpoint and cycle counter control.

use probe_api::{
    ProbeBackend, ProbeBackendExt, ProbeError, Result, WatchpointSpec, WpAccess, WpHandle,
};

use super::regs::{DEMCR, DEMCR_TRCENA};

pub const DWT_CTRL: u32 = 0xE000_1000;
pub const DWT_CTRL_CYCCNTENA: u32 = 1;
pub const DWT_CTRL_NUMCOMP_SHIFT: u32 = 28;
pub const DWT_CYCCNT: u32 = 0xE000_1004;

pub const DWT_COMP0: u32 = 0xE000_1020;
pub const DWT_STRIDE: u32 = 16;
pub const DWT_MASK_OFFSET: u32 = 4;
pub const DWT_FUNCTION_OFFSET: u32 = 8;

pub const DWT_FUNCTION_MASK: u32 = 0xF;
pub const DWT_FUNCTION_MATCHED: u32 = 1 << 24;
pub const DWT_FUNCTION_READ: u32 = 5;
pub const DWT_FUNCTION_WRITE: u32 = 6;
pub const DWT_FUNCTION_READ_WRITE: u32 = 7;

const MAX_COMPARATORS: u32 = 16;

fn comparator_count(probe: &mut dyn ProbeBackend) -> Result<u32> {
    probe.architecture().require_cortex_m()?;
    Ok((probe.read_u32(DWT_CTRL)? >> DWT_CTRL_NUMCOMP_SHIFT).min(MAX_COMPARATORS))
}

/// Turn on `DEMCR.TRCENA` and the DWT cycle counter without resetting `CYCCNT`.
pub fn enable_cycle_counter(probe: &mut dyn ProbeBackend) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    probe.modify_u32(DEMCR, DEMCR_TRCENA, 0)?;
    probe.modify_u32(DWT_CTRL, DWT_CTRL_CYCCNTENA, 0)
}

/// Count DWT comparators currently programmed by this session or an external debugger.
pub fn active_comparator_count(probe: &mut dyn ProbeBackend) -> Result<usize> {
    let count = comparator_count(probe)?;
    let mut active = 0usize;
    for index in 0..count {
        let base = DWT_COMP0 + index * DWT_STRIDE;
        if probe.read_u32(base + DWT_FUNCTION_OFFSET)? & DWT_FUNCTION_MASK != 0 {
            active += 1;
        }
    }
    Ok(active)
}

fn function_bits(access: WpAccess) -> u32 {
    match access {
        WpAccess::Read => DWT_FUNCTION_READ,
        WpAccess::Write => DWT_FUNCTION_WRITE,
        WpAccess::ReadWrite => DWT_FUNCTION_READ_WRITE,
    }
}

/// Program a hardware watchpoint directly via DWT registers without disturbing `DEMCR` vector catch.
pub fn set_watchpoint(probe: &mut dyn ProbeBackend, spec: &WatchpointSpec) -> Result<WpHandle> {
    probe.architecture().require_cortex_m()?;
    // Enable trace unit first so comparator writes stick, leaving vector-catch bits intact.
    probe.modify_u32(DEMCR, DEMCR_TRCENA, 0)?;
    let function = function_bits(spec.access);
    let ignored_bits = spec.addr_mask.count_ones();
    let comparators = comparator_count(probe)?;
    for index in 0..comparators {
        let base = DWT_COMP0 + index * DWT_STRIDE;
        if probe.read_u32(base + DWT_FUNCTION_OFFSET)? & DWT_FUNCTION_MASK != 0 {
            continue;
        }
        probe.write_u32(base, spec.addr & !spec.addr_mask)?;
        probe.write_u32(base + DWT_MASK_OFFSET, ignored_bits)?;
        if probe.read_u32(base + DWT_MASK_OFFSET)? != ignored_bits {
            return Err(ProbeError::Unsupported(format!(
                "this core cannot watch {} bytes at once",
                u64::from(spec.addr_mask) + 1
            )));
        }
        probe.write_u32(base + DWT_FUNCTION_OFFSET, function)?;
        return Ok(WpHandle(index + 1));
    }
    Err(ProbeError::BreakpointLimit {
        kind: "watchpoints",
    })
}

/// A DWT comparator index alone is not proof of ownership after external debugging.
pub(crate) fn slot_matches(
    probe: &mut dyn ProbeBackend,
    handle: WpHandle,
    spec: &WatchpointSpec,
) -> Result<bool> {
    let count = comparator_count(probe)?;
    if handle.0 == 0 || handle.0 > count {
        return Ok(false);
    }
    let base = DWT_COMP0 + (handle.0 - 1) * DWT_STRIDE;
    let func = probe.read_u32(base + DWT_FUNCTION_OFFSET)? & DWT_FUNCTION_MASK;
    if func != function_bits(spec.access) {
        return Ok(false);
    }
    let comp = probe.read_u32(base)?;
    let mask = probe.read_u32(base + DWT_MASK_OFFSET)?;
    Ok(comp == (spec.addr & !spec.addr_mask) && mask == spec.addr_mask.count_ones())
}

/// Clear a DWT comparator allocated by [`set_watchpoint`].
pub fn clear_watchpoint(probe: &mut dyn ProbeBackend, handle: WpHandle) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    let index = handle
        .0
        .checked_sub(1)
        .ok_or_else(|| ProbeError::Other("invalid watchpoint handle".to_owned()))?;
    probe.write_u32(DWT_COMP0 + index * DWT_STRIDE + DWT_FUNCTION_OFFSET, 0)
}

/// Read comparator addresses whose `DWT_FUNCTIONn.MATCHED` bit is set.
/// Reading `DWT_FUNCTIONn` clears its hardware `MATCHED` flag.
pub fn read_matched_addresses(probe: &mut dyn ProbeBackend) -> Result<Vec<u32>> {
    let count = comparator_count(probe)?;
    let mut addresses = Vec::new();
    for index in 0..count {
        let base = DWT_COMP0 + index * DWT_STRIDE;
        if probe.read_u32(base + DWT_FUNCTION_OFFSET)? & DWT_FUNCTION_MATCHED != 0 {
            addresses.push(probe.read_u32(base)?);
        }
    }
    Ok(addresses)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coresight::regs::VC_HARDFAULT;
    use probe_mock::MockProbe;

    #[test]
    fn dwt_watchpoint_set_match_read_clear_and_exhaustion() {
        let mut mock = MockProbe::new();
        mock.write_u32(DEMCR, VC_HARDFAULT).unwrap();

        let spec = WatchpointSpec {
            addr: 0x2000_0100,
            addr_mask: 3,
            access: WpAccess::ReadWrite,
        };
        let mut handles = Vec::new();
        for i in 0..4 {
            let mut s = spec.clone();
            s.addr += i * 4;
            handles.push(set_watchpoint(&mut mock, &s).unwrap());
        }
        assert_eq!(active_comparator_count(&mut mock).unwrap(), 4);
        assert_eq!(mock.mock_demcr(), DEMCR_TRCENA | VC_HARDFAULT);

        let err = set_watchpoint(&mut mock, &spec).unwrap_err();
        assert!(matches!(
            err,
            ProbeError::BreakpointLimit {
                kind: "watchpoints"
            }
        ));

        mock.mock_trigger_dwt_match(1);
        assert_eq!(
            read_matched_addresses(&mut mock).unwrap(),
            vec![0x2000_0104]
        );
        // Second read sees MATCHED cleared by hardware.
        assert!(read_matched_addresses(&mut mock).unwrap().is_empty());

        clear_watchpoint(&mut mock, handles[1]).unwrap();
        assert_eq!(active_comparator_count(&mut mock).unwrap(), 3);
        let reused = set_watchpoint(&mut mock, &spec).unwrap();
        assert_eq!(reused, handles[1]);

        // Ownership verification rejects slots overwritten by an external debugger.
        let mut owned = spec.clone();
        owned.addr = 0x2000_0100;
        assert!(slot_matches(&mut mock, handles[0], &owned).unwrap());
        mock.write_u32(DWT_COMP0, 0x2000_0900).unwrap();
        assert!(!slot_matches(&mut mock, handles[0], &owned).unwrap());
    }
}
