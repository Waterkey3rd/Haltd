//! Cortex-M post-connect configuration (cycle counter, vector catch, DBGMCU).

use probe_api::{ProbeBackend, ProbeBackendExt, ProbeError, Result};
use targets::TargetOverlay;

use super::dwt::enable_cycle_counter;
use super::regs::{DEMCR, VC_ALL_FAULTS};

#[derive(Clone, Debug, Default)]
pub struct PostConnectOptions {
    /// `VC_*` bits: which fault handlers halt on entry. The others are cleared.
    pub vector_catch: u32,
    /// Names from target overlay `freeze` to stop while the core is halted.
    pub freeze_on_halt: Vec<String>,
}

/// Configure CoreSight fault vector-catch bits in `DEMCR` without disturbing `TRCENA`.
pub fn set_vector_catch(probe: &mut dyn ProbeBackend, vector_catch: u32) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    probe.modify_u32(DEMCR, vector_catch, VC_ALL_FAULTS & !vector_catch)
}

/// Apply the debug setup a session needs. Every write is a read-modify-write
/// of only the listed bits, so firmware-owned bits survive.
pub fn apply_post_connect(
    probe: &mut dyn ProbeBackend,
    overlay: Option<&TargetOverlay>,
    options: &PostConnectOptions,
) -> Result<()> {
    enable_cycle_counter(probe)?;
    set_vector_catch(probe, options.vector_catch)?;
    let Some(overlay) = overlay else {
        if let Some(name) = options.freeze_on_halt.first() {
            return Err(ProbeError::Other(format!(
                "generic has no peripheral named {name:?} to freeze"
            )));
        }
        return Ok(());
    };
    for write in &overlay.post_connect {
        probe.modify_u32(write.addr, write.set, 0)?;
    }
    for name in &options.freeze_on_halt {
        let bit = overlay.freeze.get(name).ok_or_else(|| {
            ProbeError::Other(format!(
                "{} has no peripheral named {name:?} to freeze",
                overlay.family
            ))
        })?;
        probe.modify_u32(bit.addr, 1 << bit.bit, 0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coresight::dwt::DWT_CTRL_CYCCNTENA;
    use crate::coresight::regs::{DEMCR_TRCENA, VC_HARDFAULT};
    use probe_mock::MockProbe;

    #[test]
    fn post_connect_enables_cyccnt_vector_catch_and_overlay_freeze() {
        let mut mock = MockProbe::new();
        let overlay = TargetOverlay::builtin("stm32g4").unwrap();
        // Provide simulated DBGMCU register words covered by stm32g4 overlay.
        mock.add_region(0xE004_2004, vec![0; 16]);

        let opts = PostConnectOptions {
            vector_catch: VC_HARDFAULT,
            freeze_on_halt: vec!["iwdg".to_owned()],
        };
        apply_post_connect(&mut mock, Some(&overlay), &opts).unwrap();

        assert_eq!(mock.mock_demcr(), DEMCR_TRCENA | VC_HARDFAULT);
        assert_ne!(
            mock.read_u32(crate::coresight::dwt::DWT_CTRL).unwrap() & DWT_CTRL_CYCCNTENA,
            0
        );
        assert_eq!(
            mock.read_u32(0xE004_2004).unwrap(),
            overlay.post_connect[0].set
        );
        let iwdg = overlay.freeze["iwdg"];
        assert_eq!(mock.read_u32(iwdg.addr).unwrap(), 1 << iwdg.bit);

        let err = apply_post_connect(
            &mut mock,
            None,
            &PostConnectOptions {
                vector_catch: 0,
                freeze_on_halt: vec!["iwdg".to_owned()],
            },
        );
        assert!(err.is_err());
    }
}
