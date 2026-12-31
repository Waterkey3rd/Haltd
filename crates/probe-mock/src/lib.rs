//! Simulated probe for CI: a memory image with scripted run control, plus
//! recording and replay of real probe sessions (DESIGN §13).

mod record;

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

impl HardwareSampler for MockProbe {
    fn sample_caps(&mut self) -> Result<SampleCaps> {
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => Ok(SampleCaps {
                max_item_bytes: 0,
                kind: SampleSourceKind::JLinkHss,
                max_blocks: 8,
                max_freq_hz: self.capabilities.max_sample_rate_hz,
                min_freq_hz: 20,
                word_aligned: true,
                merge_gap_bytes: 32,
                block_overhead_bytes: 8,
                clock_tick_ns: 1000.0,
                delivery_latency_ns: 0,
                read_interval: Duration::from_millis(10),
            }),
            SampleSourceKind::ProbeTimed => Ok(SampleCaps {
                max_blocks: 16,
                max_freq_hz: self.capabilities.max_sample_rate_hz,
                ..SampleCaps::default()
            }),
        }
    }

    fn start_sampling(&mut self, blocks: &[SampleBlock], period_us: u32) -> Result<()> {
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => {
                let hss_blocks: Vec<HssBlock> = blocks
                    .iter()
                    .map(|b| HssBlock {
                        addr: b.addr,
                        num_bytes: b.num_bytes,
                    })
                    .collect();
                self.hss_start(&hss_blocks, period_us, HSS_FLAG_TIMESTAMP_US)
            }
            SampleSourceKind::ProbeTimed => {
                self.timed_running = true;
                self.timed_blocks = blocks.to_vec();
                Ok(())
            }
        }
    }

    fn poll_samples(
        &mut self,
        scratch: &mut Vec<u8>,
        on_frame: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        if self.inject_disconnect.load(Ordering::SeqCst) {
            return Err(ProbeError::NotConnected);
        }
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => {
                let payload_len = self
                    .hss
                    .as_ref()
                    .ok_or_else(|| ProbeError::Other("HSS has not been started".to_owned()))?
                    .blocks
                    .iter()
                    .map(|b| b.num_bytes as usize)
                    .sum::<usize>();
                let record_size = HSS_RECORD_HEADER_BYTES + payload_len;
                if scratch.len() < record_size * 16 {
                    scratch.resize(record_size * 16, 0);
                }
                let n = self.hss_read(scratch)?;
                let whole = n - (n % record_size);
                let mut records = 0u64;
                for record in scratch[..whole].chunks_exact(record_size) {
                    let ts = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
                    on_frame(SampleFrame {
                        host_unix_us: None,
                        missing: &[],
                        timestamp_ticks: u64::from(ts),
                        payload: &record[HSS_RECORD_HEADER_BYTES..],
                    });
                    records += 1;
                }
                Ok(SamplePollStats {
                    records,
                    dropped_frames: 0,
                    ..Default::default()
                })
            }
            SampleSourceKind::ProbeTimed => {
                if !self.timed_running {
                    return Err(ProbeError::Other(
                        "hardware sampling has not been started".to_owned(),
                    ));
                }
                let mut records = 0u64;
                while let Some((timestamp_ticks, payload)) = self.timed_frames.pop_front() {
                    on_frame(SampleFrame {
                        host_unix_us: None,
                        missing: &[],
                        timestamp_ticks,
                        payload: &payload,
                    });
                    records += 1;
                }
                let dropped_frames = std::mem::take(&mut self.timed_dropped);
                Ok(SamplePollStats {
                    records,
                    dropped_frames,
                    ..Default::default()
                })
            }
        }
    }

    fn stop_sampling(&mut self) -> Result<()> {
        match self.sample_source_kind {
            SampleSourceKind::JLinkHss => self.hss_stop(),
            SampleSourceKind::ProbeTimed => {
                self.timed_running = false;
                self.timed_blocks.clear();
                Ok(())
            }
        }
    }
}

impl HssApi for MockProbe {
    fn hss_caps(&mut self) -> Result<HssCaps> {
        Ok(HssCaps {
            max_blocks: 8,
            max_freq_hz: 1_000_000,
            caps: 0,
            raw: [0; 8],
        })
    }

    fn hss_start(&mut self, blocks: &[HssBlock], period_us: u32, flags: u32) -> Result<()> {
        self.hss = Some(HssRun {
            blocks: blocks.to_vec(),
            period_us,
            timestamps: flags & HSS_FLAG_TIMESTAMP_US != 0,
            sequence: 0,
        });
        Ok(())
    }

    fn hss_read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.inject_disconnect.load(Ordering::SeqCst) {
            return Err(ProbeError::NotConnected);
        }
        let run = self
            .hss
            .as_ref()
            .ok_or_else(|| ProbeError::Other("HSS has not been started".to_owned()))?;
        let payload: usize = run.blocks.iter().map(|b| b.num_bytes as usize).sum();
        let record_size = payload + HSS_RECORD_HEADER_BYTES;
        let capacity = u32::try_from(buf.len() / record_size).unwrap_or(u32::MAX);
        let auto = self.hss_auto;
        if let Some(auto) = auto {
            self.pending_hss_records += auto.records_per_read;
        }
        let records = self.pending_hss_records.min(capacity);
        self.pending_hss_records -= records;

        let blocks = run.blocks.clone();
        let (period_us, timestamps) = (run.period_us, run.timestamps);
        let mut sequence = run.sequence;
        let mut written = 0;
        for _ in 0..records {
            if let Some(auto) = auto {
                let (region, offset) = self.range(auto.counter_addr, 4)?;
                let bytes = &mut self.regions[region].data[offset..offset + 4];
                let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                bytes.copy_from_slice(&value.wrapping_add(auto.step).to_le_bytes());
            }
            let header = if timestamps {
                sequence.wrapping_mul(period_us)
            } else {
                sequence
            };
            buf[written..written + 4].copy_from_slice(&header.to_le_bytes());
            written += HSS_RECORD_HEADER_BYTES;
            for block in &blocks {
                let (region, offset) = self.range(block.addr, block.num_bytes as usize)?;
                let end = offset + block.num_bytes as usize;
                buf[written..written + block.num_bytes as usize]
                    .copy_from_slice(&self.regions[region].data[offset..end]);
                written += block.num_bytes as usize;
            }
            sequence = sequence.wrapping_add(1);
        }
        if let Some(run) = self.hss.as_mut() {
            run.sequence = sequence;
        }
        Ok(written)
    }

    fn hss_stop(&mut self) -> Result<()> {
        self.hss = None;
        Ok(())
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
mod tests {
    use super::*;
    use probe_api::ProbeExt;

    #[test]
    fn memory_round_trips_and_faults_outside_regions() {
        let mut mock = MockProbe::new();
        mock.add_region(0x2000_0000, vec![0; 16]);
        mock.write_u32(0x2000_0004, 0xDEAD_BEEF).unwrap();
        assert_eq!(mock.read_u32(0x2000_0004).unwrap(), 0xDEAD_BEEF);
        assert!(mock.read_u32(0x2000_0010).is_err());
        assert!(mock.read_u32(0x1FFF_FFFC).is_err());
    }

    #[test]
    fn scripted_halt_fires_on_the_requested_poll() {
        let mut mock = MockProbe::new();
        mock.push_halt_after_polls(3);
        mock.resume().unwrap();
        assert!(!mock.is_halted().unwrap());
        assert!(!mock.is_halted().unwrap());
        assert!(mock.is_halted().unwrap());
    }

    #[test]
    fn any_breakpoints_spill_to_flash_after_eight() {
        let mut mock = MockProbe::new();
        for i in 0..9 {
            mock.set_bp(0x0800_0000 + i * 4, BpKind::Any).unwrap();
        }
        let flash = mock
            .breakpoints()
            .iter()
            .filter(|(_, kind)| *kind == BpKind::Flash)
            .count();
        assert_eq!(flash, 1);
        assert!(mock.set_bp(0x0800_1000, BpKind::Hw).is_err());
    }

    #[test]
    fn hss_concatenates_blocks_with_optional_timestamp() {
        let mut mock = MockProbe::new();
        mock.add_region(0x2000_0000, (0u8..16).collect());
        let blocks = [
            HssBlock {
                addr: 0x2000_0000,
                num_bytes: 2,
            },
            HssBlock {
                addr: 0x2000_0008,
                num_bytes: 2,
            },
        ];
        mock.hss_start(&blocks, 1000, HSS_FLAG_TIMESTAMP_US)
            .unwrap();
        mock.queue_hss_records(2);
        let mut buf = [0u8; 64];
        assert_eq!(mock.hss_read(&mut buf).unwrap(), 16);
        assert_eq!(&buf[..8], &[0, 0, 0, 0, 0, 1, 8, 9]);
        assert_eq!(&buf[8..12], &1000u32.to_le_bytes());
    }

    #[test]
    fn hss_read_delivers_whole_records_only() {
        let mut mock = MockProbe::new();
        mock.add_region(0, vec![1; 16]);
        let block = HssBlock {
            addr: 0,
            num_bytes: 4,
        };
        mock.hss_start(&[block], 1000, 0).unwrap();
        mock.queue_hss_records(3);
        let mut small = [0u8; 17];
        assert_eq!(mock.hss_read(&mut small).unwrap(), 16);
        assert_eq!(mock.hss_read(&mut small).unwrap(), 8);
    }

    #[test]
    fn hss_header_is_a_sequence_number_without_the_timestamp_flag() {
        let mut mock = MockProbe::new();
        mock.add_region(0, vec![9; 4]);
        let block = HssBlock {
            addr: 0,
            num_bytes: 4,
        };
        mock.hss_start(&[block], 1000, 0).unwrap();
        mock.queue_hss_records(2);
        let mut buf = [0u8; 16];
        assert_eq!(mock.hss_read(&mut buf).unwrap(), 16);
        assert_eq!(&buf[..4], &0u32.to_le_bytes());
        assert_eq!(&buf[8..12], &1u32.to_le_bytes());
    }

    #[test]
    fn rtt_channels_queue_bytes_both_ways() {
        let mut mock = MockProbe::new();
        mock.push_rtt_up(0, b"hello");
        let mut buf = [0u8; 3];
        assert_eq!(mock.rtt_read(0, &mut buf).unwrap(), 3);
        assert_eq!(&buf, b"hel");
        mock.rtt_write(1, b"cmd").unwrap();
        assert_eq!(mock.rtt_down(1), b"cmd");
    }

    #[test]
    fn hardware_sampler_delivers_frames_and_respects_capabilities() {
        let mut mock = MockProbe::new();
        mock.add_region(0x2000_0000, vec![0xAA, 0xBB, 0xCC, 0xDD]);
        let sampler = mock.hardware_sampler().expect("mock has hardware sampler");
        let caps = sampler.sample_caps().unwrap();
        assert_eq!(caps.kind, SampleSourceKind::JLinkHss);

        sampler
            .start_sampling(
                &[SampleBlock {
                    addr: 0x2000_0000,
                    num_bytes: 4,
                }],
                500,
            )
            .unwrap();
        mock.queue_hss_records(2);

        let mut scratch = Vec::new();
        let mut frames = Vec::new();
        let stats = mock
            .hardware_sampler()
            .unwrap()
            .poll_samples(&mut scratch, &mut |f| {
                frames.push((f.timestamp_ticks, f.payload.to_vec()));
            })
            .unwrap();
        assert_eq!(stats.records, 2);
        assert_eq!(
            frames,
            vec![
                (0, vec![0xAA, 0xBB, 0xCC, 0xDD]),
                (500, vec![0xAA, 0xBB, 0xCC, 0xDD]),
            ]
        );
        mock.hardware_sampler().unwrap().stop_sampling().unwrap();

        mock.set_capabilities(ProbeCapabilities::default());
        assert!(mock.hardware_sampler().is_none());
        assert!(mock.rtt().is_none());
    }

    #[test]
    fn breakpoint_hook_and_flash_backend_toggle_cleanly() {
        let mut mock = MockProbe::new();
        assert!(mock.breakpoint_hook().is_some());
        assert!(mock.flash_backend().is_some());
        mock.set_use_breakpoint_hook(false);
        assert!(mock.breakpoint_hook().is_none());
        assert_eq!(
            serde_json::to_string(&ProbeKind::JLink).unwrap(),
            "\"jlink\""
        );
        assert_eq!(
            serde_json::to_string(&ProbeKind::XrDap).unwrap(),
            "\"xrdap\""
        );
    }

    #[test]
    fn probe_timed_sampler_delivers_prequeued_frames_and_dropped_count() {
        let mut mock = MockProbe::new();
        mock.set_sample_source_kind(SampleSourceKind::ProbeTimed);
        assert!(mock.hss().is_none());

        mock.queue_timed_frame(1_000, vec![1, 2, 3, 4]);
        mock.queue_timed_frame(2_500, vec![5, 6, 7, 8]);
        mock.queue_timed_dropped(3);

        let sampler = mock.hardware_sampler().expect("probe-timed sampler");
        let caps = sampler.sample_caps().unwrap();
        assert_eq!(caps.kind, SampleSourceKind::ProbeTimed);
        assert!(!caps.word_aligned);
        assert_eq!(caps.merge_gap_bytes, 0);

        sampler
            .start_sampling(
                &[SampleBlock {
                    addr: 0x2000_0001,
                    num_bytes: 4,
                }],
                1_000,
            )
            .unwrap();

        let mut scratch = Vec::new();
        let mut frames = Vec::new();
        let stats = sampler
            .poll_samples(&mut scratch, &mut |f| {
                frames.push((f.timestamp_ticks, f.payload.to_vec()));
            })
            .unwrap();
        assert_eq!(stats.records, 2);
        assert_eq!(stats.dropped_frames, 3);
        assert_eq!(
            frames,
            vec![(1_000, vec![1, 2, 3, 4]), (2_500, vec![5, 6, 7, 8])]
        );

        let next = sampler.poll_samples(&mut scratch, &mut |_| {}).unwrap();
        assert_eq!(next, SamplePollStats::default());
        sampler.stop_sampling().unwrap();
    }
}
