use std::path::{Path, PathBuf};
use std::sync::Arc;

use probe_api::actor::{Priority, ProbeHandle};
use probe_api::memory::{write_bits, BitFieldSpec, CachedMemory};
use probe_api::{AccessWidth, ProbeError, ProbeExt, Reg};
use symbols::{CoreRegisters, MemoryReader, Place, Scalar, ScalarKind};

use crate::coresight::regs::{
    is_halted_dhcsr, read_all_core_regs_direct, read_core_reg_direct,
    set_mask_interrupts as write_dhcsr_mask_interrupts, MVFR0,
};

use super::{
    EngineError, Result, Session, CPUID_PART_MASK, CPUID_PART_SHIFT, FPU_CAPABLE_PARTS,
    SYNTHETIC_BASE,
};

const MEMORY_CHUNK: usize = 1024;

/// Overlay giving register-held values an address, so paths and member access
/// treat them like memory.
pub struct FrameMemory<'a> {
    pub(super) inner: &'a mut dyn MemoryReader,
    pub(super) synthetic: Vec<u8>,
}

impl MemoryReader for FrameMemory<'_> {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> std::result::Result<(), String> {
        if addr >= SYNTHETIC_BASE {
            let start = (addr - SYNTHETIC_BASE) as usize;
            let bytes = self
                .synthetic
                .get(start..start + buf.len())
                .ok_or("outside the value")?;
            buf.copy_from_slice(bytes);
            return Ok(());
        }
        self.inner.read(addr, buf)
    }
}

/// Block cache over the probe, valid while the target stays halted.
pub struct HaltedMemory(CachedMemory);

impl HaltedMemory {
    pub fn new(handle: ProbeHandle) -> Self {
        Self(CachedMemory::new(handle))
    }

    /// Read at a lower priority, for background work.
    pub fn with_priority(handle: ProbeHandle, priority: Priority) -> Self {
        Self(CachedMemory::with_priority(handle, priority))
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl MemoryReader for HaltedMemory {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> std::result::Result<(), String> {
        self.0.read(addr, buf).map_err(|error| error.to_string())
    }
}

/// Write a scalar to the target, keeping neighbouring bit-fields intact.
pub fn write_scalar(
    handle: &ProbeHandle,
    place: Place,
    scalar: Scalar,
    text: &str,
) -> std::result::Result<(), String> {
    let value = scalar.encode(text)?;
    write_scalar_bits(handle, place, scalar, value)
}

/// Write an already-encoded scalar value to the target, keeping neighbouring bit-fields intact.
pub fn write_scalar_bits(
    handle: &ProbeHandle,
    place: Place,
    scalar: Scalar,
    value: u64,
) -> std::result::Result<(), String> {
    let bits = scalar.bits.map(|b| BitFieldSpec {
        bit_offset: b.bit_offset,
        bit_size: b.bit_size,
    });
    write_bits(handle, place.addr, scalar.size as usize, bits, value)
        .map_err(|error| error.to_string())
}

fn access_width(bits: u32) -> AccessWidth {
    match bits {
        8 => AccessWidth::U8,
        16 => AccessWidth::U16,
        _ => AccessWidth::U32,
    }
}

impl Session {
    pub fn halted_pc(&self) -> Result<u32> {
        if self.state != super::RunState::Halted {
            return Err(EngineError::Other("core is running".into()));
        }
        self.call(|probe| read_core_reg_direct(probe, Reg::PC))
            .map(|pc| pc & !1)
    }

    pub(crate) fn registers(&self) -> Result<CoreRegisters> {
        self.call(|probe| {
            let mut ids: Vec<Reg> = (0..16).map(Reg::R).collect();
            ids.extend([Reg::Xpsr, Reg::Msp, Reg::Psp]);
            let mut values = [0u32; 19];
            probe.read_core_regs(&ids, &mut values)?;
            let mut registers = CoreRegisters {
                xpsr: values[16],
                msp: values[17],
                psp: values[18],
                ..CoreRegisters::default()
            };
            registers.r.copy_from_slice(&values[..16]);

            // Cross-check PC and SP via CoreSight DCRSR/DCRDR because J-Link DLL
            // can return stale cached registers when SEGGER Ozone shares the probe.
            if is_halted_dhcsr(probe).unwrap_or(false) {
                if let (Ok(direct_pc), Ok(direct_sp)) = (
                    read_core_reg_direct(probe, Reg::PC),
                    read_core_reg_direct(probe, Reg::SP),
                ) {
                    if (direct_pc & !1) != (registers.r[15] & !1)
                        || direct_sp != registers.r[13]
                    {
                        tracing::warn!(
                            cached_pc = registers.r[15],
                            direct_pc,
                            cached_sp = registers.r[13],
                            direct_sp,
                            "probe register cache stale vs CoreSight DCRDR; refreshing via CoreSight"
                        );
                        if let Ok(fresh) = read_all_core_regs_direct(probe) {
                            return Ok(fresh);
                        }
                    }
                }
            }
            Ok(registers)
        })
    }

    pub fn has_fpu(&mut self) -> bool {
        if let Some(known) = self.fpu {
            return known;
        }
        let part = (self.target.cpuid >> CPUID_PART_SHIFT) & CPUID_PART_MASK;
        let present = FPU_CAPABLE_PARTS.contains(&part)
            && self
                .call(|probe| probe.read_u32(MVFR0))
                .is_ok_and(|features| features != 0);
        self.fpu = Some(present);
        present
    }

    pub(super) fn floats(&mut self) -> Option<[u32; 32]> {
        if let Some(known) = self.float_registers {
            return known;
        }
        if !self.has_fpu() {
            self.float_registers = Some(None);
            return None;
        }
        let read = self.call(|probe| {
            let ids: Vec<Reg> = (0..32).map(Reg::S).collect();
            let mut values = [0u32; 32];
            probe.read_core_regs(&ids, &mut values)?;
            Ok(values)
        });
        let known = read.ok();
        self.float_registers = Some(known);
        known
    }

    fn code_region(&self, address: u32) -> Result<(u32, bool)> {
        self.memory_bounds()
            .into_iter()
            .find(|(lo, hi, _)| (*lo..*hi).contains(&address))
            .map(|(_, end, ram)| (end, ram))
            .ok_or_else(|| EngineError::Other("no known flash or RAM at code address".into()))
    }

    /// Check the complete range before a background read. Never probe an unknown region.
    pub fn validate_flash_snapshot(&self, address: u32, count: usize) -> Result<()> {
        let (end, ram) = self.code_region(address)?;
        if self.state != super::RunState::Running
            || !self.capabilities().supports_live_mem_read
            || ram
            || address & 1 != 0
            || !(1..=256).contains(&count)
            || count > (end - address) as usize
        {
            return Err(EngineError::Other(
                "snapshot needs a running core, live reads and at most 256 bytes within flash"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Only mapped flash or executable RAM. Never silently fall back to ELF bytes.
    pub fn read_code_window(&mut self, address: u32, count: usize) -> Result<Vec<u8>> {
        if self.state != super::RunState::Halted || address & 1 != 0 || !(1..=4096).contains(&count)
        {
            return Err(EngineError::Other(
                "expected halted core and aligned code window of 1..4096 bytes".into(),
            ));
        }
        let (end, ram) = self.code_region(address)?;
        let mut count = count.min((end - address) as usize);
        if ram {
            count = self
                .db
                .code_slice(address, count)
                .ok_or_else(|| EngineError::Other("RAM outside executable section".into()))?
                .len();
        }
        self.read_memory(address, count)
    }

    /// Read as much of a range as the target allows, from its start.
    pub fn read_memory(&mut self, address: u32, count: usize) -> Result<Vec<u8>> {
        probe_api::Address(u64::from(address)).range32(count)?;
        let mut bytes = Vec::with_capacity(count);
        let mut chunk = MEMORY_CHUNK;
        while bytes.len() < count {
            let length = chunk.min(count - bytes.len());
            let at = address + bytes.len() as u32;
            let read = self.call(move |probe| {
                let mut part = vec![0u8; length];
                probe.read_mem(at, &mut part, AccessWidth::Auto)?;
                Ok(part)
            });
            match read {
                Ok(part) => bytes.extend_from_slice(&part),
                // Close in on where the readable part ends.
                Err(_) if chunk > 1 => chunk /= 4,
                Err(EngineError::Probe(ProbeError::Memory { .. })) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(bytes)
    }

    /// Change target memory. Flash goes through Build & Reload instead.
    pub fn write_memory(&mut self, address: u32, data: Vec<u8>) -> Result<()> {
        probe_api::Address(u64::from(address)).range32(data.len())?;
        let in_flash = self
            .resolved_target
            .as_ref()
            .is_some_and(|target| target.is_flash_overlap(address, data.len()));
        if in_flash {
            return Err(EngineError::Other(
                "flash cannot be changed from the memory view".to_owned(),
            ));
        }
        self.call(move |probe| probe.write_mem(address, &data, AccessWidth::Auto))?;
        self.invalidate();
        Ok(())
    }

    /// Set a variable from text.
    pub fn write_place(&mut self, place: Place, text: &str) -> Result<()> {
        if place.addr >= SYNTHETIC_BASE {
            return Err(EngineError::Other(
                "this value is held in a register and cannot be changed here".to_owned(),
            ));
        }
        let scalar = Scalar::of(&self.db, &place)
            .ok_or_else(|| EngineError::Other("only numeric values can be set".to_owned()))?;
        let value = self
            .db
            .encode_place_value(&place, text)
            .map_err(EngineError::Other)?;
        write_scalar_bits(&self.handle, place, scalar, value).map_err(EngineError::Other)?;
        self.invalidate();
        Ok(())
    }

    /// Set a register of the innermost frame.
    pub fn write_register(
        &mut self,
        thread: i64,
        frame: usize,
        name: &str,
        text: &str,
    ) -> Result<u32> {
        let register = probe_api::cortex_m::register_named(name)
            .ok_or_else(|| EngineError::Other(format!("{name} cannot be set")))?;
        if !self.is_live_frame(thread, frame)? {
            return Err(EngineError::Other(
                "only the running frame's registers can be set".to_owned(),
            ));
        }
        let scalar = Scalar {
            kind: ScalarKind::Unsigned,
            size: 4,
            bits: None,
        };
        let value = scalar.encode(text).map_err(EngineError::Other)? as u32;
        self.call(move |probe| probe.write_core_reg(register, value))?;
        self.invalidate();
        Ok(value)
    }

    pub(super) fn is_live_frame(&mut self, thread: i64, frame: usize) -> Result<bool> {
        let is_live = self
            .ensure_stack(thread)?
            .display
            .get(frame)
            .is_some_and(|display| !display.is_exception && !display.is_label && display.real == 0);
        Ok(is_live && self.is_current_thread(thread)?)
    }

    /// The SVD description, read on first use. None if the device has none.
    pub fn peripherals(&mut self) -> Result<Option<Arc<svd::Device>>> {
        if self.peripherals.is_none() {
            let configured =
                self.options
                    .project
                    .svd
                    .as_ref()
                    .map(|file| match &self.options.workspace {
                        Some(workspace) => workspace.join(file),
                        None => PathBuf::from(file),
                    });
            let cache_root = symbols::paths::cache_root();
            let Some(path) = configured.or_else(|| {
                svd::find_for_device_with_cache(&self.options.connect.device, cache_root.as_deref())
            }) else {
                self.peripherals = Some(None);
                return Ok(None);
            };
            let device = svd::load(&path).map_err(EngineError::Other)?;
            self.peripherals = Some(Some(Arc::new(device)));
        }
        Ok(self.peripherals.clone().flatten())
    }

    /// Hot-load a newly fetched or updated SVD file into the active session.
    pub fn reload_svd(&mut self, path: &Path) -> Result<Arc<svd::Device>> {
        let device = Arc::new(svd::load(path).map_err(EngineError::Other)?);
        self.peripherals = Some(Some(device.clone()));
        self.options.project.svd = Some(path.to_string_lossy().into_owned());
        Ok(device)
    }

    pub fn read_peripheral_register(&self, register: &svd::Register) -> Result<u32> {
        let (address, bits) = (register.address, register.bits);
        self.call(move |probe| {
            let mut bytes = [0u8; 4];
            let size = (bits / 8).clamp(1, 4) as usize;
            probe.read_mem(address, &mut bytes[..size], access_width(bits))?;
            Ok(u32::from_le_bytes(bytes))
        })
    }

    pub fn write_peripheral_register(
        &mut self,
        register: &svd::Register,
        value: u32,
    ) -> Result<()> {
        let (address, bits) = (register.address, register.bits);
        self.call(move |probe| {
            let size = (bits / 8).clamp(1, 4) as usize;
            probe.write_mem(address, &value.to_le_bytes()[..size], access_width(bits))
        })?;
        self.invalidate();
        Ok(())
    }

    pub(crate) fn set_mask_interrupts(&self, enable: bool) -> Result<()> {
        self.call(move |probe| write_dhcsr_mask_interrupts(probe, enable))
    }
}
