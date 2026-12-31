//! Cortex-M CoreSight debug register and hardware comparator control.

pub mod dwt;
pub mod fpb;
pub mod post_connect;
pub mod regs;

#[cfg(test)]
mod tests {
    use super::*;
    use probe_api::{CoreArchitecture, Reg};
    use probe_mock::{MockProbe, RecordingProbe};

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
