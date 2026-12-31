//! Cortex-M CoreSight debug register and hardware comparator control.

pub mod dwt;
pub mod fpb;
pub mod post_connect;
pub mod regs;

/// Thumb BL (immediate) and BLX (register). A visible BKPT may hide a patched call.
pub(crate) fn thumb_call_size(
    first: u16,
    second: Option<u16>,
) -> crate::session::Result<Option<u32>> {
    if first & 0xff00 == 0xbe00 {
        return Err(crate::session::EngineError::Other(
            "cannot step over a visible BKPT; use instruction step-in".into(),
        ));
    }
    Ok(if first & 0xff87 == 0x4780 {
        Some(2)
    } else if first & 0xf800 == 0xf000 && second.is_some_and(|v| v & 0xd000 == 0xd000) {
        Some(4)
    } else {
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::{CoreArchitecture, Reg};
    use probe_mock::{MockProbe, RecordingProbe};

    #[test]
    fn distinguishes_thumb_calls_from_branches_and_patches() {
        assert_eq!(thumb_call_size(0xf7f8, Some(0xfa42)).unwrap(), Some(4));
        assert_eq!(thumb_call_size(0x4798, None).unwrap(), Some(2));
        assert_eq!(thumb_call_size(0x4718, None).unwrap(), None);
        assert_eq!(thumb_call_size(0xf000, Some(0xb803)).unwrap(), None);
        assert!(thumb_call_size(0xbe00, None).is_err());
    }
    #[test]
    fn non_arm_probe_never_sees_coresight_io() {
        for arch in [CoreArchitecture::RiscV32, CoreArchitecture::RiscV64] {
            let mut mock = MockProbe::new();
            mock.architecture = arch;
            let mut probe = RecordingProbe::new(mock);
            assert!(fpb::read_info(&mut probe).is_err());
            assert!(fpb::step_instruction(&mut probe).is_err());
            assert!(dwt::active_comparator_count(&mut probe).is_err());
            assert!(dwt::enable_cycle_counter(&mut probe).is_err());
            assert!(regs::read_core_reg_direct(&mut probe, Reg::PC).is_err());
            assert!(regs::is_halted_dhcsr(&mut probe).is_err());
            assert!(probe.ops().is_empty(), "{:?}", probe.ops());
        }
    }
}
