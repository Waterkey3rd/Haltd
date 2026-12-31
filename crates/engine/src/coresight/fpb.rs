//! Cortex-M FPBv1 / FPBv2 hardware breakpoints and vendor-hook coordination.

use probe_api::{BpHandle, BpKind, ProbeBackend, ProbeBackendExt, ProbeError, Reg, Result};

use super::regs::{set_mask_interrupts, DHCSR, DHCSR_C_MASKINTS};

pub const FP_CTRL: u32 = 0xE000_2000;
pub const FP_CTRL_ENABLE: u32 = 1 << 0;
pub const FP_CTRL_KEY: u32 = 1 << 1;
pub const FP_COMP0: u32 = 0xE000_2008;

const FPBV1_ADDR_LIMIT: u32 = 0x2000_0000;
const FPBV1_REPLACE_LOW_HALFWORD: u32 = 0b01 << 30;
const FPBV1_REPLACE_HIGH_HALFWORD: u32 = 0b10 << 30;
const MAX_CODE_COMPARATORS: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FpbInfo {
    pub rev: u8,
    pub num_code: u32,
    pub enabled: bool,
}

/// Read `FP_CTRL` revision, code comparator count, and global enable state.
pub fn read_info(probe: &mut dyn ProbeBackend) -> Result<FpbInfo> {
    probe.architecture().require_cortex_m()?;
    let fp_ctrl = probe.read_u32(FP_CTRL)?;
    let rev = ((fp_ctrl >> 28) & 0xF) as u8;
    let num_code =
        (((fp_ctrl >> 4) & 0xF) | (((fp_ctrl >> 12) & 0x7) << 4)).min(MAX_CODE_COMPARATORS);
    let enabled = fp_ctrl & FP_CTRL_ENABLE != 0;
    Ok(FpbInfo {
        rev,
        num_code,
        enabled,
    })
}

/// Count code comparators enabled in `FP_COMPn` when the FPB unit itself is enabled.
pub fn active_comparator_count(probe: &mut dyn ProbeBackend) -> Result<usize> {
    let info = read_info(probe)?;
    if !info.enabled {
        return Ok(0);
    }
    let mut active = 0usize;
    for index in 0..info.num_code {
        if probe.read_u32(FP_COMP0 + index * 4)? & 1 != 0 {
            active += 1;
        }
    }
    Ok(active)
}

/// Encode an `FP_COMPn` register value for FPBv1 (`rev == 0`) or FPBv2 (`rev >= 1`).
pub fn encode_fp_comp(addr: u32, rev: u8) -> Result<u32> {
    let aligned = addr & !1;
    if rev == 0 {
        if aligned >= FPBV1_ADDR_LIMIT {
            return Err(ProbeError::Unsupported(format!(
                "FPBv1 hardware breakpoint at {aligned:#010x} (must be < {FPBV1_ADDR_LIMIT:#010x})"
            )));
        }
        let replace = if aligned & 0b10 == 0 {
            FPBV1_REPLACE_LOW_HALFWORD
        } else {
            FPBV1_REPLACE_HIGH_HALFWORD
        };
        Ok(replace | (aligned & 0x1FFF_FFFC) | 1)
    } else {
        Ok(aligned | 1)
    }
}

/// Decode the halfword-aligned instruction address from an enabled `FP_COMPn` entry.
pub fn decode_fp_comp_addr(comp: u32, rev: u8) -> Option<u32> {
    if comp & 1 == 0 {
        return None;
    }
    if rev == 0 {
        let word = comp & 0x1FFF_FFFC;
        match (comp >> 30) & 0b11 {
            0b01 => Some(word),
            0b10 => Some(word | 2),
            _ => None,
        }
    } else {
        Some(comp & !1)
    }
}

/// Place a breakpoint, unconditionally preferring the probe's native [`probe_api::BreakpointHook`]
/// when present (preserving J-Link HW/Flash BP and stepping coordination).
pub fn set_breakpoint(probe: &mut dyn ProbeBackend, addr: u32, kind: BpKind) -> Result<BpHandle> {
    if let Some(hook) = probe.breakpoint_hook() {
        return hook.set_bp(addr, kind);
    }
    if kind == BpKind::Flash {
        return Err(ProbeError::Unsupported("flash breakpoints".to_owned()));
    }
    set_hw_breakpoint(probe, addr)
}

/// A comparator index alone is not proof of ownership after external debugging.
pub(crate) fn slot_matches(
    probe: &mut dyn ProbeBackend,
    info: FpbInfo,
    handle: BpHandle,
    addr: u32,
) -> Result<bool> {
    probe.architecture().require_cortex_m()?;
    if handle.0 == 0 || handle.0 > info.num_code {
        return Ok(false);
    }
    let raw = probe.read_u32(FP_COMP0 + (handle.0 - 1) * 4)?;
    Ok(decode_fp_comp_addr(raw, info.rev) == Some(addr & !1))
}

/// Both temporary and persistent breakpoints must recheck a raw comparator
/// in the same actor job as the clear. A native handle is opaque instead.
pub(crate) fn clear_owned_breakpoint(
    probe: &mut dyn ProbeBackend,
    handle: BpHandle,
    addr: u32,
) -> Result<()> {
    if probe.breakpoint_hook().is_none() {
        let info = read_info(probe)?;
        if !slot_matches(probe, info, handle, addr)? {
            return Ok(());
        }
    }
    clear_breakpoint(probe, handle)
}

/// Clear a breakpoint placed via [`set_breakpoint`].
pub fn clear_breakpoint(probe: &mut dyn ProbeBackend, handle: BpHandle) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    if let Some(hook) = probe.breakpoint_hook() {
        return hook.clear_bp(handle);
    }
    let index = handle
        .0
        .checked_sub(1)
        .ok_or_else(|| ProbeError::Other("invalid FPB breakpoint handle".to_owned()))?;
    probe.write_u32(FP_COMP0 + index * 4, 0)
}

fn set_hw_breakpoint(probe: &mut dyn ProbeBackend, addr: u32) -> Result<BpHandle> {
    let info = read_info(probe)?;
    if !info.enabled {
        probe.write_u32(FP_CTRL, FP_CTRL_KEY | FP_CTRL_ENABLE)?;
    }
    let encoded = encode_fp_comp(addr, info.rev)?;
    for index in 0..info.num_code {
        let reg = FP_COMP0 + index * 4;
        if probe.read_u32(reg)? & 1 == 0 {
            probe.write_u32(reg, encoded)?;
            return Ok(BpHandle(index + 1));
        }
    }
    Err(ProbeError::BreakpointLimit {
        kind: "hardware breakpoints",
    })
}

/// Step past a breakpoint at known `pc`: probes with a native [`probe_api::BreakpointHook`]
/// check for an adjacent patched FlashBP after `step_instr()`; other backends
/// temporarily disable matching `FP_COMPn` entries, mask interrupts, step, and
/// restore both.
pub fn step_past_breakpoint(probe: &mut dyn ProbeBackend, pc: u32) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    if probe.breakpoint_hook().is_some() {
        probe.step_instr()?;
        // On J-Link with SetAllowSimulation = 0 and back-to-back FlashBPs on
        // adjacent instructions, the first JLINKARM_Step() can halt on the
        // patched BKPT opcode at `pc` (DFSR.BKPT, PC unchanged) before the DLL
        // temporarily removes that FlashBP. Retry once if PC did not advance.
        use super::regs::{
            read_core_reg_direct, DFSR, DFSR_BKPT, DFSR_DWTTRAP, DFSR_EXTERNAL, DFSR_VCATCH,
        };
        if read_core_reg_direct(probe, Reg::PC)? & !1 == pc & !1 {
            let status = probe.read_u32(DFSR)?;
            // A self-branch or another debugger stopping the core is not
            // evidence of a sticky FlashBP. Never swallow another cause.
            if status & (DFSR_DWTTRAP | DFSR_EXTERNAL | DFSR_VCATCH) != 0 {
                return Err(ProbeError::Other(format!(
                    "unexpected halt stepping past {pc:#010x}: DFSR={status:#x}"
                )));
            }
            if status & DFSR_BKPT != 0 {
                probe.write_u32(DFSR, status & (DFSR_BKPT | 1))?;
                probe.step_instr()?;
            }
        }
        return Ok(());
    }
    // Without C_MASKINTS, a pending IRQ (e.g. 1 kHz SysTick) enters its ISR on
    // the single step, re-enables FP_COMP at `pc`, and returns straight back to
    // the same breakpoint without executing the instruction at `pc`.
    let unmask = probe.read_u32(DHCSR)? & DHCSR_C_MASKINTS == 0;
    if unmask {
        set_mask_interrupts(probe, true)?;
    }
    let result = step_with_temp_fpb_disable(probe, pc);
    let restore = if unmask {
        set_mask_interrupts(probe, false)
    } else {
        Ok(())
    };
    result.and(restore)
}

/// Execute one single instruction step safely whether or not a software-driven
/// FPB breakpoint happens to sit at the current PC.
pub fn step_instruction(probe: &mut dyn ProbeBackend) -> Result<()> {
    probe.architecture().require_cortex_m()?;
    if probe.breakpoint_hook().is_some() {
        return probe.step_instr();
    }
    let mut pc = [0u32];
    probe.read_core_regs(&[Reg::PC], &mut pc)?;
    step_with_temp_fpb_disable(probe, pc[0])
}

fn step_with_temp_fpb_disable(probe: &mut dyn ProbeBackend, pc: u32) -> Result<()> {
    with_saved_slots(probe, Some(pc & !1), |probe| probe.step_instr())
}

/// Preserve engine-owned hardware slots across operations which may reset
/// the debug unit. Native hooks keep their own policy and incur no FPB traffic.
pub(crate) fn preserving_slots<T>(
    probe: &mut dyn ProbeBackend,
    operation: impl FnOnce(&mut dyn ProbeBackend) -> Result<T>,
) -> Result<T> {
    if probe.breakpoint_hook().is_some() {
        return operation(probe);
    }
    with_saved_slots(probe, None, operation)
}

fn with_saved_slots<T>(
    probe: &mut dyn ProbeBackend,
    stepping_from: Option<u32>,
    operation: impl FnOnce(&mut dyn ProbeBackend) -> Result<T>,
) -> Result<T> {
    let info = read_info(probe)?;
    if !info.enabled || info.num_code == 0 {
        return operation(probe);
    }
    let mut saved = Vec::new();
    for index in 0..info.num_code {
        let reg = FP_COMP0 + index * 4;
        let comp = probe.read_u32(reg)?;
        if comp & 1 != 0
            && stepping_from.is_none_or(|pc| decode_fp_comp_addr(comp, info.rev) == Some(pc))
        {
            saved.push((reg, comp));
        }
    }
    // Recheck immediately before disabling, and restore only slots that we
    // disabled and that still contain our zero. A live replacement wins.
    let mut disabled = Vec::new();
    let result = (|| {
        for (reg, comp) in saved {
            if probe.read_u32(reg)? == comp {
                disabled.push((reg, comp));
                probe.write_u32(reg, 0)?;
            }
        }
        operation(probe)
    })();
    let mut restoration = Ok(());
    for (reg, comp) in disabled {
        if let Err(error) = probe.read_u32(reg).and_then(|v| {
            if v == 0 {
                probe.write_u32(reg, comp)
            } else {
                Ok(())
            }
        }) {
            restoration = Err(error);
        }
    }
    let enabled = read_info(probe).and_then(|current| {
        if current.enabled {
            Ok(())
        } else {
            probe.write_u32(FP_CTRL, FP_CTRL_KEY | FP_CTRL_ENABLE)
        }
    });
    let value = result?;
    restoration?;
    enabled?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe_mock::MockProbe;

    #[test]
    fn fpbv1_encoding_validates_low_512mb_and_replace_bits() {
        let low = encode_fp_comp(0x0800_1200, 0).unwrap();
        assert_eq!(low, FPBV1_REPLACE_LOW_HALFWORD | 0x0800_1200 | 1);
        assert_eq!(decode_fp_comp_addr(low, 0), Some(0x0800_1200));

        // Thumb instruction bit[0] is masked off, bit[1]==1 selects upper halfword.
        let high = encode_fp_comp(0x0800_1203, 0).unwrap();
        assert_eq!(high, FPBV1_REPLACE_HIGH_HALFWORD | 0x0800_1200 | 1);
        assert_eq!(decode_fp_comp_addr(high, 0), Some(0x0800_1202));

        let invalid = encode_fp_comp(0x2000_0000, 0);
        assert!(matches!(invalid, Err(ProbeError::Unsupported(_))));
    }

    #[test]
    fn fpbv2_encoding_supports_full_32bit_addresses() {
        let high = encode_fp_comp(0x2001_0003, 1).unwrap();
        assert_eq!(high, 0x2001_0003);
        assert_eq!(decode_fp_comp_addr(high, 1), Some(0x2001_0002));
    }

    #[test]
    fn fpb_set_clear_exhaustion_and_step_past_breakpoint_sequence() {
        for rev in [0u8, 1u8] {
            let mut mock = MockProbe::new();
            mock.set_use_breakpoint_hook(false);
            mock.mock_set_fpb_config(rev, 4);
            mock.halt().unwrap();

            let mut handles = Vec::new();
            for i in 0..4 {
                handles.push(set_breakpoint(&mut mock, 0x0800_1000 + i * 2, BpKind::Any).unwrap());
            }
            assert_eq!(active_comparator_count(&mut mock).unwrap(), 4);

            let overflow = set_breakpoint(&mut mock, 0x0800_2000, BpKind::Hw);
            assert!(matches!(
                overflow,
                Err(ProbeError::BreakpointLimit {
                    kind: "hardware breakpoints"
                })
            ));
            assert!(matches!(
                set_breakpoint(&mut mock, 0x0800_2000, BpKind::Flash),
                Err(ProbeError::Unsupported(_))
            ));

            // Stepping on comparator 1 (0x0800_1002) must temporarily clear FP_COMP1 during step_instr.
            mock.set_reg(Reg::PC, 0x0800_1003);
            let before = mock.mock_fp_comp(1);
            step_past_breakpoint(&mut mock, 0x0800_1002).unwrap();
            let during = mock.mock_fp_comp_during_last_step().unwrap();
            assert_eq!(
                during[1], 0,
                "matching comparator cleared during step (rev={rev})"
            );
            assert_ne!(during[0], 0, "other comparators stay enabled");
            assert_eq!(mock.mock_fp_comp(1), before, "restored after step");

            clear_breakpoint(&mut mock, handles[1]).unwrap();
            assert_eq!(active_comparator_count(&mut mock).unwrap(), 3);
        }
    }

    #[test]
    fn external_replacements_win_during_step_and_reset() {
        for stepping in [Some(0x0800_0100), None] {
            let mut mock = MockProbe::new();
            mock.set_use_breakpoint_hook(false);
            mock.mock_set_fpb_config(1, 4);
            set_breakpoint(&mut mock, 0x0800_0100, BpKind::Hw).unwrap();
            set_breakpoint(&mut mock, 0x0800_0200, BpKind::Hw).unwrap();
            with_saved_slots(&mut mock, stepping, |p| {
                assert_eq!(p.read_u32(FP_COMP0)?, 0);
                p.write_u32(FP_COMP0, 0x0800_0301)?;
                p.write_u32(FP_COMP0 + 4, 0x0800_0401)
            })
            .unwrap();
            assert_eq!(mock.mock_fp_comp(0), 0x0800_0301);
            assert_eq!(mock.mock_fp_comp(1), 0x0800_0401);
        }
    }

    #[test]
    fn generic_slots_survive_reset_and_failed_flash() {
        let mut mock = MockProbe::new();
        mock.set_use_breakpoint_hook(false);
        mock.mock_set_fpb_config(1, 4);
        set_breakpoint(&mut mock, 0x0800_0100, BpKind::Hw).unwrap();
        let before = mock.mock_fp_comp(0);
        for fail in [false, true] {
            let result = preserving_slots(&mut mock, |probe| {
                assert_eq!(active_comparator_count(probe)?, 0);
                probe.write_u32(FP_CTRL, FP_CTRL_KEY)?;
                if fail {
                    Err(ProbeError::FlashFailed {
                        detail: "verify failed".into(),
                    })
                } else {
                    probe.reset(probe_api::ResetKind::Normal, true)
                }
            });
            assert_eq!(result.is_err(), fail);
            assert_eq!(active_comparator_count(&mut mock).unwrap(), 1);
            assert_eq!(mock.mock_fp_comp(0), before);
        }
    }

    #[test]
    fn step_past_breakpoint_masks_and_restores_interrupts() {
        struct MaskSpy {
            inner: MockProbe,
            dhcsr_writes: Vec<u32>,
            masked_during_step: Option<bool>,
            mask_state: bool,
        }
        impl ProbeBackend for MaskSpy {
            fn architecture(&self) -> probe_api::CoreArchitecture {
                probe_api::CoreArchitecture::CortexM
            }
            fn info(&self) -> probe_api::ProbeInfo {
                self.inner.info()
            }
            fn capabilities(&self) -> probe_api::ProbeCapabilities {
                self.inner.capabilities()
            }
            fn connect(&mut self, cfg: &probe_api::ConnectCfg) -> Result<probe_api::TargetInfo> {
                self.inner.connect(cfg)
            }
            fn disconnect(&mut self) -> Result<()> {
                self.inner.disconnect()
            }
            fn halt(&mut self) -> Result<()> {
                self.inner.halt()
            }
            fn resume(&mut self) -> Result<()> {
                self.inner.resume()
            }
            fn is_halted(&mut self) -> Result<bool> {
                self.inner.is_halted()
            }
            fn reset(&mut self, kind: probe_api::ResetKind, halt_after: bool) -> Result<()> {
                self.inner.reset(kind, halt_after)
            }
            fn step_instr(&mut self) -> Result<()> {
                self.masked_during_step = Some(self.mask_state);
                self.inner.step_instr()
            }
            fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
                self.inner.read_core_regs(ids, out)
            }
            fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
                self.inner.write_core_reg(id, v)
            }
            fn read_mem(
                &mut self,
                addr: u32,
                buf: &mut [u8],
                width: probe_api::AccessWidth,
            ) -> Result<()> {
                if addr == DHCSR && buf.len() == 4 {
                    let v = 0x0003_0003 | if self.mask_state { DHCSR_C_MASKINTS } else { 0 };
                    buf.copy_from_slice(&v.to_le_bytes());
                    return Ok(());
                }
                self.inner.read_mem(addr, buf, width)
            }
            fn write_mem(
                &mut self,
                addr: u32,
                data: &[u8],
                width: probe_api::AccessWidth,
            ) -> Result<()> {
                if addr == DHCSR && data.len() == 4 {
                    let v = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                    self.dhcsr_writes.push(v);
                    self.mask_state = v & DHCSR_C_MASKINTS != 0;
                    return Ok(());
                }
                self.inner.write_mem(addr, data, width)
            }
        }

        let mut mock = MockProbe::new();
        mock.set_use_breakpoint_hook(false);
        mock.mock_set_fpb_config(0, 4);
        mock.halt().unwrap();
        set_breakpoint(&mut mock, 0x0800_1000, BpKind::Hw).unwrap();

        let mut spy = MaskSpy {
            inner: mock,
            dhcsr_writes: Vec::new(),
            masked_during_step: None,
            mask_state: false,
        };
        step_past_breakpoint(&mut spy, 0x0800_1000).unwrap();
        assert_eq!(spy.masked_during_step, Some(true));
        assert!(!spy.mask_state, "C_MASKINTS must be restored to 0");
        assert_eq!(spy.dhcsr_writes.len(), 2);

        // If already masked by caller, do not unmask on return.
        spy.dhcsr_writes.clear();
        spy.mask_state = true;
        spy.masked_during_step = None;
        step_past_breakpoint(&mut spy, 0x0800_1000).unwrap();
        assert_eq!(spy.masked_during_step, Some(true));
        assert!(spy.mask_state, "caller's C_MASKINTS must stay set");
        assert!(spy.dhcsr_writes.is_empty());
    }

    #[test]
    fn breakpoint_hook_is_preferred_when_present() {
        let mut mock = MockProbe::new();
        assert!(mock.breakpoint_hook().is_some());
        let bp = set_breakpoint(&mut mock, 0x0800_1000, BpKind::Flash).unwrap();
        assert_eq!(mock.breakpoints(), vec![(0x0800_1000, BpKind::Flash)]);
        assert_eq!(mock.mock_fp_comp(0), 0);
        clear_breakpoint(&mut mock, bp).unwrap();
        assert!(mock.breakpoints().is_empty());
    }

    #[test]
    fn step_past_breakpoint_retries_once_when_hook_probe_stays_on_pc() {
        struct StickyFlashBpSpy {
            inner: MockProbe,
            steps: usize,
            pc: u32,
            dfsr_clears: usize,
            cause: u32,
        }
        impl probe_api::ProbeBackend for StickyFlashBpSpy {
            fn architecture(&self) -> probe_api::CoreArchitecture {
                probe_api::CoreArchitecture::CortexM
            }
            fn info(&self) -> probe_api::ProbeInfo {
                self.inner.info()
            }
            fn capabilities(&self) -> probe_api::ProbeCapabilities {
                self.inner.capabilities()
            }
            fn connect(&mut self, c: &probe_api::ConnectCfg) -> Result<probe_api::TargetInfo> {
                self.inner.connect(c)
            }
            fn disconnect(&mut self) -> Result<()> {
                self.inner.disconnect()
            }
            fn halt(&mut self) -> Result<()> {
                self.inner.halt()
            }
            fn resume(&mut self) -> Result<()> {
                self.inner.resume()
            }
            fn step_instr(&mut self) -> Result<()> {
                self.steps += 1;
                // First step simulates J-Link halting on adjacent FlashBP BKPT without advancing PC.
                if self.steps >= 2 {
                    self.pc += 2;
                }
                Ok(())
            }
            fn reset(&mut self, k: probe_api::ResetKind, h: bool) -> Result<()> {
                self.inner.reset(k, h)
            }
            fn is_halted(&mut self) -> Result<bool> {
                self.inner.is_halted()
            }
            fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
                self.inner.read_core_regs(ids, out)
            }
            fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
                self.inner.write_core_reg(id, v)
            }
            fn read_mem(
                &mut self,
                addr: u32,
                buf: &mut [u8],
                w: probe_api::AccessWidth,
            ) -> Result<()> {
                use crate::coresight::regs::{DCRDR, DFSR, DHCSR, DHCSR_S_REGRDY};
                if addr == DHCSR && buf.len() == 4 {
                    buf.copy_from_slice(&(0x0003_0003u32 | DHCSR_S_REGRDY).to_le_bytes());
                    return Ok(());
                }
                if addr == DCRDR && buf.len() == 4 {
                    buf.copy_from_slice(&self.pc.to_le_bytes());
                    return Ok(());
                }
                if addr == DFSR && buf.len() == 4 {
                    buf.copy_from_slice(&self.cause.to_le_bytes());
                    return Ok(());
                }
                self.inner.read_mem(addr, buf, w)
            }
            fn write_mem(
                &mut self,
                addr: u32,
                data: &[u8],
                w: probe_api::AccessWidth,
            ) -> Result<()> {
                use crate::coresight::regs::{DCRSR, DFSR};
                if addr == DCRSR {
                    return Ok(());
                }
                if addr == DFSR {
                    self.dfsr_clears += 1;
                    return Ok(());
                }
                self.inner.write_mem(addr, data, w)
            }
            fn breakpoint_hook(&mut self) -> Option<&mut dyn probe_api::BreakpointHook> {
                self.inner.breakpoint_hook()
            }
        }

        let mut spy = StickyFlashBpSpy {
            inner: MockProbe::new(),
            steps: 0,
            pc: 0x0800_8238,
            dfsr_clears: 0,
            cause: 3,
        };
        step_past_breakpoint(&mut spy, 0x0800_8238).unwrap();
        assert_eq!(spy.steps, 2);
        assert_eq!(spy.pc, 0x0800_823a);
        assert_eq!(spy.dfsr_clears, 1);

        // When PC advances on the first step, never issue a second step.
        spy.steps = 2;
        step_past_breakpoint(&mut spy, 0x0800_823a).unwrap();
        assert_eq!(spy.steps, 3);
        for cause in [1, 0x0a, 0x06, 0x12] {
            spy.steps = 0;
            spy.cause = cause;
            let pc = spy.pc;
            assert_eq!(step_past_breakpoint(&mut spy, pc).is_err(), cause != 1);
            assert_eq!(spy.steps, 1);
            assert_eq!(spy.dfsr_clears, 1);
        }
        assert_eq!(spy.pc, 0x0800_823c);
    }
}
