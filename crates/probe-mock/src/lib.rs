//! Simulated probe for CI: a memory image with scripted run control, plus
//! recording and replay of real probe sessions (DESIGN §13).

mod record;
mod sampling;

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use probe_api::{
    AccessWidth, BpHandle, BpKind, BreakpointHook, ConnectCfg, DownloadStats, FlashBackend,
    HardwareSampler, HssApi, HssBlock, HssCaps, ProbeBackend, ProbeCapabilities, ProbeError,
    ProbeInfo, ProbeKind, Progress, Reg, ResetKind, Result, RttApi, RttChannel, RttDirection,
    RttStatus, SampleBlock, SampleCaps, SampleFrame, SamplePollStats, SampleSourceKind, SwoApi,
    TargetInfo, TransportKind, HSS_FLAG_TIMESTAMP_US, HSS_RECORD_HEADER_BYTES,
};

pub use record::{Op, RecordingProbe, ReplayProbe};

const HW_BREAKPOINTS: usize = 8;

struct Region {
    base: u32,
    data: Vec<u8>,
}

struct HssRun {
    blocks: Vec<HssBlock>,
    period_us: u32,
    timestamps: bool,
    sequence: u32,
}

/// Makes every `hss_read` deliver records while a counter in memory advances,
/// standing in for a free-running DWT_CYCCNT.
#[derive(Clone, Copy)]
struct HssAuto {
    records_per_read: u32,
    counter_addr: u32,
    step: u32,
}

/// In-memory target. Everything is deterministic and driven by the test.
pub struct MockProbe {
    pub architecture: probe_api::CoreArchitecture,
    regions: Vec<Region>,
    regs: BTreeMap<Reg, u32>,
    stale_read_regs: Option<BTreeMap<Reg, u32>>,
    stale_is_halted: Option<bool>,
    halted: bool,
    /// Each `resume` pops one entry: `is_halted` polls until the target stops.
    halt_script: VecDeque<u32>,
    polls_until_halt: Option<u32>,
    dcrsr_sel: u32,
    dcrdr: u32,
    dfsr: u32,
    demcr: u32,
    icsr: Option<u32>,
    fpccr: Option<u32>,
    fp_ctrl: u32,
    fp_comp: [u32; 16],
    fp_comp_during_last_step: Option<[u32; 16]>,
    dwt_ctrl: u32,
    dwt_cyccnt: u32,
    dwt_comp: [u32; 16],
    dwt_mask: [u32; 16],
    dwt_func: [u32; 16],
    breakpoints: BTreeMap<u32, (u32, BpKind)>,
    next_handle: u32,
    capabilities: ProbeCapabilities,
    use_breakpoint_hook: bool,
    sample_source_kind: SampleSourceKind,
    hss: Option<HssRun>,
    pending_hss_records: u32,
    hss_auto: Option<HssAuto>,
    timed_running: bool,
    timed_blocks: Vec<SampleBlock>,
    timed_frames: VecDeque<(u64, Vec<u8>)>,
    timed_dropped: u32,
    rtt_running: bool,
    rtt_up: BTreeMap<u32, VecDeque<u8>>,
    rtt_down: BTreeMap<u32, Vec<u8>>,
    connected: bool,
    inject_disconnect: Arc<AtomicBool>,
}

impl Default for MockProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl MockProbe {
    /// Simulates an external debugger (e.g. SEGGER Ozone) resuming the core.
    pub fn mock_external_resume(&mut self) {
        self.halted = false;
        self.polls_until_halt = None;
    }

    /// Simulates an external debugger halting the core at `pc` with `dfsr`.
    pub fn mock_external_halt(&mut self, pc: u32, dfsr: u32) {
        self.halted = true;
        self.polls_until_halt = None;
        self.regs.insert(Reg::R(15), pc);
        self.dfsr = dfsr;
    }

    /// Simulates a stale J-Link `read_regs` cache while keeping `DCRDR` live.
    pub fn mock_set_stale_read_regs(&mut self, stale: bool) {
        if stale {
            self.stale_read_regs = Some(self.regs.clone());
        } else {
            self.stale_read_regs = None;
        }
    }

    /// Directly updates a register in the underlying target state.
    pub fn mock_set_reg(&mut self, reg: Reg, value: u32) {
        self.regs.insert(reg, value);
    }

    /// Simulates a stale J-Link `is_halted()` cache while keeping `DHCSR.S_HALT` live.
    pub fn mock_set_stale_is_halted(&mut self, stale: Option<bool>) {
        self.stale_is_halted = stale;
    }

    /// Configure simulated CoreSight `FP_CTRL` revision (`0` = FPBv1, `1` = FPBv2)
    /// and number of code comparators, clearing existing comparator slots.
    pub fn mock_set_fpb_config(&mut self, rev: u8, num_code: u32) {
        self.fp_ctrl =
            (u32::from(rev) << 28) | ((num_code & 0xF) << 4) | (((num_code >> 4) & 0x7) << 12);
        self.fp_comp = [0; 16];
    }

    pub fn mock_fp_comp(&self, index: usize) -> u32 {
        self.fp_comp[index]
    }

    pub fn mock_fp_comp_during_last_step(&self) -> Option<[u32; 16]> {
        self.fp_comp_during_last_step
    }

    pub fn mock_trigger_dwt_match(&mut self, index: usize) {
        self.dwt_func[index] |= 1 << 24;
    }

    pub fn mock_demcr(&self) -> u32 {
        self.demcr
    }

    fn scs_reg_from_sel(sel: u32) -> Option<Reg> {
        match sel {
            0..=15 => Some(Reg::R(sel as u8)),
            16 => Some(Reg::Xpsr),
            17 => Some(Reg::Msp),
            18 => Some(Reg::Psp),
            0x21 => Some(Reg::Fpscr),
            0x40..=0x5F => Some(Reg::S((sel - 0x40) as u8)),
            _ => None,
        }
    }

    fn pack_special_regs(&self) -> u32 {
        let byte = |reg: Reg| self.regs.get(&reg).copied().unwrap_or(0) & 0xFF;
        byte(Reg::Primask)
            | (byte(Reg::Basepri) << 8)
            | (byte(Reg::Faultmask) << 16)
            | (byte(Reg::Control) << 24)
    }

    fn unpack_special_regs(&mut self, packed: u32) {
        self.regs.insert(Reg::Primask, packed & 0xFF);
        self.regs.insert(Reg::Basepri, (packed >> 8) & 0xFF);
        self.regs.insert(Reg::Faultmask, (packed >> 16) & 0xFF);
        self.regs.insert(Reg::Control, (packed >> 24) & 0xFF);
    }

    fn read_scs(&mut self, addr: u32) -> Option<u32> {
        match addr {
            // DHCSR: C_DEBUGEN | S_REGRDY, plus C_HALT | S_HALT when halted.
            0xE000_EDF0 => {
                let mut v = (1 << 0) | (1 << 16);
                if self.halted {
                    v |= (1 << 1) | (1 << 17);
                }
                Some(v)
            }
            0xE000_EDF4 => Some(self.dcrsr_sel),
            0xE000_EDF8 => Some(self.dcrdr),
            0xE000_ED30 => Some(self.dfsr),
            0xE000_EDFC => Some(self.demcr),
            0xE000_ED04 => Some(self.icsr.unwrap_or(1 << 11)),
            0xE000_EF34 => Some(self.fpccr.unwrap_or(0)),
            0xE000_2000 => Some(self.fp_ctrl),
            0xE000_2008..=0xE000_2044 => Some(self.fp_comp[((addr - 0xE000_2008) / 4) as usize]),
            0xE000_1000 => Some(self.dwt_ctrl),
            0xE000_1004 => Some(self.dwt_cyccnt),
            0xE000_1020..=0xE000_111F => {
                let rel = addr - 0xE000_1020;
                let index = (rel / 16) as usize;
                match rel % 16 {
                    0 => Some(self.dwt_comp[index]),
                    4 => Some(self.dwt_mask[index]),
                    8 => {
                        let value = self.dwt_func[index];
                        self.dwt_func[index] &= !(1 << 24);
                        Some(value)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn write_scs(&mut self, addr: u32, val: u32) -> bool {
        match addr {
            0xE000_EDF0 => true, // DHCSR writes accepted (C_MASKINTS etc.)
            0xE000_EDF4 => {
                let sel = val & 0x7F;
                self.dcrsr_sel = sel;
                let write = val & (1 << 16) != 0;
                if sel == 20 {
                    if write {
                        self.unpack_special_regs(self.dcrdr);
                    } else {
                        self.dcrdr = self.pack_special_regs();
                    }
                    return true;
                }
                if let Some(reg) = Self::scs_reg_from_sel(sel) {
                    if write {
                        self.regs.insert(reg, self.dcrdr);
                    } else {
                        self.dcrdr = self.regs.get(&reg).copied().unwrap_or(0);
                    }
                }
                true
            }
            0xE000_EDF8 => {
                self.dcrdr = val;
                true
            }
            0xE000_ED30 => {
                self.dfsr &= !val;
                true
            }
            0xE000_EDFC => {
                self.demcr = val;
                true
            }
            0xE000_ED04 => {
                self.icsr = Some(val);
                true
            }
            0xE000_EF34 => {
                self.fpccr = Some(val);
                true
            }
            0xE000_2000 => {
                if val & (1 << 1) != 0 {
                    self.fp_ctrl = (self.fp_ctrl & !1) | (val & 1);
                }
                true
            }
            0xE000_2008..=0xE000_2044 => {
                self.fp_comp[((addr - 0xE000_2008) / 4) as usize] = val;
                true
            }
            0xE000_1000 => {
                self.dwt_ctrl = (self.dwt_ctrl & 0xF000_0000) | (val & 0x0FFF_FFFF);
                true
            }
            0xE000_1004 => {
                self.dwt_cyccnt = val;
                true
            }
            0xE000_1020..=0xE000_111F => {
                let rel = addr - 0xE000_1020;
                let index = (rel / 16) as usize;
                match rel % 16 {
                    0 => {
                        self.dwt_comp[index] = val;
                        true
                    }
                    4 => {
                        self.dwt_mask[index] = val & 0xF;
                        true
                    }
                    8 => {
                        self.dwt_func[index] = val;
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

impl MockProbe {
    pub fn new() -> Self {
        Self {
            architecture: probe_api::CoreArchitecture::CortexM,
            regions: Vec::new(),
            regs: BTreeMap::new(),
            stale_read_regs: None,
            stale_is_halted: None,
            halted: false,
            halt_script: VecDeque::new(),
            polls_until_halt: None,
            dcrsr_sel: 0,
            dcrdr: 0,
            dfsr: 0,
            demcr: 0,
            icsr: None,
            fpccr: None,
            fp_ctrl: (1 << 28) | ((HW_BREAKPOINTS as u32) << 4),
            fp_comp: [0; 16],
            fp_comp_during_last_step: None,
            dwt_ctrl: 4 << 28,
            dwt_cyccnt: 0,
            dwt_comp: [0; 16],
            dwt_mask: [0; 16],
            dwt_func: [0; 16],
            breakpoints: BTreeMap::new(),
            next_handle: 1,
            capabilities: ProbeCapabilities {
                max_sample_rate_hz: 1_000_000,
                supports_live_mem_read: true,
                supports_flash_bp: true,
                supports_hw_sampler: true,
                supports_native_rtt: true,
                supports_pin_reset: true,
                hw_breakpoints_hint: Some(HW_BREAKPOINTS as u32),
                ..ProbeCapabilities::default()
            },
            use_breakpoint_hook: true,
            sample_source_kind: SampleSourceKind::JLinkHss,
            hss: None,
            pending_hss_records: 0,
            hss_auto: None,
            timed_running: false,
            timed_blocks: Vec::new(),
            timed_frames: VecDeque::new(),
            timed_dropped: 0,
            rtt_running: false,
            rtt_up: BTreeMap::new(),
            rtt_down: BTreeMap::new(),
            connected: false,
            inject_disconnect: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_capabilities(&mut self, capabilities: ProbeCapabilities) {
        self.capabilities = capabilities;
    }

    pub fn set_use_breakpoint_hook(&mut self, enabled: bool) {
        self.use_breakpoint_hook = enabled;
    }

    pub fn set_sample_source_kind(&mut self, kind: SampleSourceKind) {
        self.sample_source_kind = kind;
    }

    pub fn queue_timed_frame(&mut self, timestamp_ticks: u64, payload: Vec<u8>) {
        self.timed_frames.push_back((timestamp_ticks, payload));
    }

    pub fn queue_timed_dropped(&mut self, dropped: u32) {
        self.timed_dropped = self.timed_dropped.saturating_add(dropped);
    }

    pub fn add_region(&mut self, base: u32, data: Vec<u8>) {
        self.regions.push(Region { base, data });
    }

    pub fn set_reg(&mut self, reg: Reg, value: u32) {
        self.regs.insert(reg, value);
    }

    /// After the next `go`, report halted on the n-th `is_halted` poll.
    pub fn push_halt_after_polls(&mut self, polls: u32) {
        self.halt_script.push_back(polls);
    }

    /// Make the next `hss_read` deliver this many records.
    pub fn queue_hss_records(&mut self, records: u32) {
        self.pending_hss_records += records;
    }

    /// See [`HssAuto`]: each record sees `counter_addr` advanced by `step`.
    pub fn set_hss_auto(&mut self, records_per_read: u32, counter_addr: u32, step: u32) {
        self.hss_auto = Some(HssAuto {
            records_per_read,
            counter_addr,
            step,
        });
    }

    pub fn push_rtt_up(&mut self, channel: u32, data: &[u8]) {
        self.rtt_up.entry(channel).or_default().extend(data);
    }

    pub fn rtt_down(&self, channel: u32) -> &[u8] {
        self.rtt_down.get(&channel).map_or(&[], Vec::as_slice)
    }

    pub fn breakpoints(&self) -> Vec<(u32, BpKind)> {
        self.breakpoints.values().copied().collect()
    }

    /// Returns a shared flag to trigger simulated mid-stream probe disconnect (`ProbeError::NotConnected`).
    pub fn mock_disconnect_handle(&self) -> Arc<AtomicBool> {
        self.inject_disconnect.clone()
    }

    /// Explicitly toggle simulated probe disconnect errors on subsequent reads.
    pub fn mock_inject_disconnect(&self, disconnected: bool) {
        self.inject_disconnect.store(disconnected, Ordering::SeqCst);
    }

    fn range(&self, addr: u32, len: usize) -> Result<(usize, usize)> {
        for (index, region) in self.regions.iter().enumerate() {
            let Some(offset) = addr.checked_sub(region.base) else {
                continue;
            };
            let offset = offset as usize;
            if offset + len <= region.data.len() {
                return Ok((index, offset));
            }
        }
        Err(ProbeError::Memory {
            addr,
            len,
            detail: " (unmapped in mock)".to_owned(),
        })
    }

    fn take_handle(&mut self) -> u32 {
        let handle = self.next_handle;
        self.next_handle += 1;
        handle
    }
}

impl ProbeBackend for MockProbe {
    fn architecture(&self) -> probe_api::CoreArchitecture {
        self.architecture
    }
    fn info(&self) -> ProbeInfo {
        ProbeInfo {
            kind: ProbeKind::Mock,
            transport: TransportKind::Virtual,
            product: "Mock Probe".to_owned(),
            serial: Some("1".to_owned()),
            firmware: "mock".to_owned(),
            ..ProbeInfo::default()
        }
    }

    fn capabilities(&self) -> ProbeCapabilities {
        self.capabilities.clone()
    }

    fn connect(&mut self, cfg: &ConnectCfg) -> Result<TargetInfo> {
        self.connected = true;
        let hw_breakpoints = ((self.fp_ctrl >> 4) & 0xF) | (((self.fp_ctrl >> 12) & 0x7) << 4);
        Ok(TargetInfo {
            device: cfg.device.clone(),
            speed_khz: cfg.speed_khz,
            cpuid: 0x411F_C271,
            hw_breakpoints,
            halted: self.halted,
        })
    }

    fn disconnect(&mut self) -> Result<()> {
        self.connected = false;
        Ok(())
    }

    fn halt(&mut self) -> Result<()> {
        self.halted = true;
        self.polls_until_halt = None;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        self.halted = false;
        self.polls_until_halt = self.halt_script.pop_front();
        Ok(())
    }

    fn step_instr(&mut self) -> Result<()> {
        if !self.halted {
            return Err(ProbeError::Other("step while running".to_owned()));
        }
        self.fp_comp_during_last_step = Some(self.fp_comp);
        *self.regs.entry(Reg::PC).or_insert(0) += 2;
        Ok(())
    }

    fn reset(&mut self, _kind: ResetKind, halt_after: bool) -> Result<()> {
        self.halted = halt_after;
        Ok(())
    }

    fn is_halted(&mut self) -> Result<bool> {
        if let Some(polls) = self.polls_until_halt.as_mut() {
            *polls = polls.saturating_sub(1);
            if *polls == 0 {
                self.polls_until_halt = None;
                self.halted = true;
            }
        }
        Ok(self.stale_is_halted.unwrap_or(self.halted))
    }

    fn read_core_regs(&mut self, ids: &[Reg], out: &mut [u32]) -> Result<()> {
        let source = self.stale_read_regs.as_ref().unwrap_or(&self.regs);
        for (id, slot) in ids.iter().zip(out.iter_mut()) {
            *slot = source.get(id).copied().unwrap_or(0);
        }
        Ok(())
    }

    fn write_core_reg(&mut self, id: Reg, v: u32) -> Result<()> {
        self.regs.insert(id, v);
        Ok(())
    }

    fn read_mem(&mut self, addr: u32, buf: &mut [u8], _width: AccessWidth) -> Result<()> {
        if self.inject_disconnect.load(Ordering::SeqCst) {
            return Err(ProbeError::NotConnected);
        }
        match self.range(addr, buf.len()) {
            Ok((index, offset)) => {
                buf.copy_from_slice(&self.regions[index].data[offset..offset + buf.len()]);
                Ok(())
            }
            Err(err) => {
                if buf.len() == 4 && (addr & 3) == 0 {
                    if let Some(val) = self.read_scs(addr) {
                        buf.copy_from_slice(&val.to_le_bytes());
                        return Ok(());
                    }
                }
                Err(err)
            }
        }
    }

    fn write_mem(&mut self, addr: u32, data: &[u8], _width: AccessWidth) -> Result<()> {
        match self.range(addr, data.len()) {
            Ok((index, offset)) => {
                self.regions[index].data[offset..offset + data.len()].copy_from_slice(data);
                Ok(())
            }
            Err(err) => {
                if (addr & 3) == 0 {
                    if let Ok(bytes) = <[u8; 4]>::try_from(data) {
                        if self.write_scs(addr, u32::from_le_bytes(bytes)) {
                            return Ok(());
                        }
                    }
                }
                Err(err)
            }
        }
    }

    fn hardware_sampler(&mut self) -> Option<&mut dyn HardwareSampler> {
        self.capabilities.supports_hw_sampler.then_some(self as _)
    }

    fn flash_backend(&mut self) -> Option<&mut dyn FlashBackend> {
        Some(self)
    }

    fn breakpoint_hook(&mut self) -> Option<&mut dyn BreakpointHook> {
        self.use_breakpoint_hook.then_some(self as _)
    }

    fn hss(&mut self) -> Option<&mut dyn HssApi> {
        (self.capabilities.supports_hw_sampler
            && self.sample_source_kind == SampleSourceKind::JLinkHss)
            .then_some(self as _)
    }

    fn rtt(&mut self) -> Option<&mut dyn RttApi> {
        self.capabilities.supports_native_rtt.then_some(self as _)
    }

    fn swo(&mut self) -> Option<&mut dyn SwoApi> {
        None
    }

    fn set_speed(&mut self, khz: u32) -> Result<u32> {
        Ok(khz)
    }
}

impl BreakpointHook for MockProbe {
    fn set_bp(&mut self, addr: u32, kind: BpKind) -> Result<BpHandle> {
        let used = self
            .breakpoints
            .values()
            .filter(|(_, k)| *k == BpKind::Hw)
            .count();
        let actual = match kind {
            BpKind::Flash => BpKind::Flash,
            BpKind::Hw | BpKind::Any if used < HW_BREAKPOINTS => BpKind::Hw,
            BpKind::Any => BpKind::Flash,
            BpKind::Hw => {
                return Err(ProbeError::BreakpointLimit {
                    kind: "hardware breakpoints",
                });
            }
        };
        let handle = self.take_handle();
        self.breakpoints.insert(handle, (addr, actual));
        Ok(BpHandle(handle))
    }

    fn clear_bp(&mut self, h: BpHandle) -> Result<()> {
        self.breakpoints
            .remove(&h.0)
            .map(|_| ())
            .ok_or_else(|| ProbeError::Other(format!("unknown breakpoint {}", h.0)))
    }
}

impl FlashBackend for MockProbe {
    fn download(
        &mut self,
        elf_or_bin: &Path,
        progress: &dyn Fn(Progress),
    ) -> Result<DownloadStats> {
        progress(Progress {
            action: "Program".to_owned(),
            item: elf_or_bin.display().to_string(),
            percent: 100,
        });
        Ok(DownloadStats {
            elapsed: Duration::ZERO,
        })
    }
}

impl RttApi for MockProbe {
    fn rtt_start(&mut self, _control_block: Option<u32>) -> Result<()> {
        self.rtt_running = true;
        Ok(())
    }

    fn rtt_stop(&mut self) -> Result<()> {
        self.rtt_running = false;
        Ok(())
    }

    fn rtt_num_buffers(&mut self, _dir: RttDirection) -> Result<Option<u32>> {
        Ok(self.rtt_running.then_some(3))
    }

    fn rtt_channel(&mut self, dir: RttDirection, index: u32) -> Result<RttChannel> {
        Ok(RttChannel {
            index,
            direction: dir,
            name: format!("mock{index}"),
            size: 1024,
            flags: 0,
        })
    }

    fn rtt_status(&mut self) -> Result<RttStatus> {
        Ok(RttStatus {
            running: self.rtt_running,
            up_buffers: 3,
            down_buffers: 3,
            ..RttStatus::default()
        })
    }

    fn rtt_read(&mut self, channel: u32, buf: &mut [u8]) -> Result<usize> {
        let queue = self.rtt_up.entry(channel).or_default();
        let count = buf.len().min(queue.len());
        for slot in &mut buf[..count] {
            *slot = queue.pop_front().unwrap_or_default();
        }
        Ok(count)
    }

    fn rtt_write(&mut self, channel: u32, data: &[u8]) -> Result<usize> {
        self.rtt_down.entry(channel).or_default().extend(data);
        Ok(data.len())
    }
}

#[cfg(test)]
mod tests;
