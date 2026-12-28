use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use probe_api::actor::Priority;
use probe_api::{AccessWidth, BpKind, Probe, ProbeError, ProbeExt, Reg};
use symbols::MemoryReader;

use crate::breakpoints::ResolvedBreakpoint;
use crate::coresight::regs::{
    is_halted_dhcsr, read_and_clear_dfsr, read_core_reg_direct, DFSR_BKPT, DFSR_DWTTRAP,
    DFSR_EXTERNAL, DFSR_VCATCH, DHCSR, DHCSR_S_HALT,
};
use crate::coresight::{dwt, fpb};
use crate::rtos::freertos::FreeRtos;
use crate::step::{DetachedOutcome, StepKind};

use super::{
    load_symbols, CycleDelta, CycleTracker, EngineError, HaltedMemory, HaltedPoll, Result,
    RunState, Session, StopReason, Waited,
};

/// How long one poll keeps serving breakpoints that resume by themselves.
const AUTO_RESUME_BURST: Duration = Duration::from_millis(15);
const HALT_POLL: Duration = Duration::from_millis(5);

fn download(
    probe: &mut dyn Probe,
    path: &std::path::Path,
    progress: &dyn Fn(probe_api::Progress),
) -> probe_api::Result<probe_api::DownloadStats> {
    fpb::preserving_slots(probe, |p| {
        p.flash_backend()
            .ok_or_else(|| ProbeError::Unsupported("flash download".to_owned()))?
            .download(path, progress)
    })
}

impl Session {
    pub(super) fn probe_is_halted(&self) -> Result<bool> {
        self.call(|probe| {
            let dll_halted = probe.is_halted()?;
            if !dll_halted {
                // If another debugger halted via CoreSight while DLL cache is stale, DHCSR detects it.
                return Ok(is_halted_dhcsr(probe).unwrap_or(false));
            }
            if let Ok(halted) = is_halted_dhcsr(probe) {
                return Ok(halted);
            }
            Ok(true)
        })
    }

    pub(super) fn refresh_halted_snapshot(&mut self) {
        if self.state != RunState::Halted {
            self.last_halted_snapshot = None;
            return;
        }
        if let Ok(regs) = self.registers() {
            self.last_halted_snapshot = Some((regs.r[15] & !1, regs.r[13], regs.r[14], regs.xpsr));
        }
    }

    pub(super) fn check_existing_comparators(&mut self) {
        let counts = self.call(|probe| {
            let fpb_active = fpb::active_comparator_count(probe).unwrap_or(0);
            let dwt_active = dwt::active_comparator_count(probe).unwrap_or(0);
            Ok((fpb_active, dwt_active))
        });
        if let Ok((fpb, dwt)) = counts {
            if fpb > 0 || dwt > 0 {
                self.output.push(format!(
                    "Warning: detected pre-existing hardware comparators ({fpb} FPB, {dwt} DWT) — another debugger (e.g. SEGGER Ozone) may be attached; available comparators are shared"
                ));
            }
        }
    }

    /// Take the reason for the current halt and clear it on the target.
    pub(crate) fn consume_halt_reason(&mut self, requested_pause: bool) -> Result<StopReason> {
        let dfsr = self.call(read_and_clear_dfsr)?;
        self.invalidate();
        self.state = RunState::Halted;
        if dfsr & DFSR_VCATCH != 0 {
            return Ok(StopReason::Fault);
        }
        if dfsr & DFSR_DWTTRAP != 0 {
            let ids = self.matched_data_breakpoints()?;
            if !ids.is_empty() || requested_pause {
                return Ok(StopReason::Data(ids));
            }
            return Ok(StopReason::External);
        }
        if dfsr & DFSR_BKPT != 0 {
            let pc = self.registers()?.r[15] & !1;
            let ids = self.breakpoints.ids_at(pc);
            self.stop_location = self.breakpoints.location_at(pc);
            return Ok(StopReason::Breakpoint(ids));
        }
        if dfsr & DFSR_EXTERNAL != 0 {
            return Ok(StopReason::External);
        }
        // DFSR.HALTED is also how a breakpoint on some J-Link paths appears.
        let pc = self.registers()?.r[15] & !1;
        let ids = self.breakpoints.ids_at(pc);
        if !ids.is_empty() && !requested_pause {
            self.stop_location = self.breakpoints.location_at(pc);
            return Ok(StopReason::Breakpoint(ids));
        }
        if requested_pause {
            Ok(StopReason::Pause)
        } else {
            Ok(StopReason::External)
        }
    }

    /// Which data breakpoints fired, from the comparators that matched.
    /// Reading DWT_FUNCTION clears its MATCHED bit.
    fn matched_data_breakpoints(&self) -> Result<Vec<i64>> {
        let matched = self.call(dwt::read_matched_addresses)?;
        Ok(self.breakpoints.data_ids_for(&matched))
    }

    /// Log messages produced by breakpoints since the last call.
    pub fn take_output(&mut self) -> Vec<String> {
        std::mem::take(&mut self.output)
    }

    /// Detect a stop while running. Call every 20 ms or so. Breakpoints that
    /// resume by themselves are served here without waiting for the next poll.
    /// True while breakpoints keep resuming, so the next poll should not wait.
    pub fn is_auto_resuming(&self) -> bool {
        self.auto_resuming
    }

    pub fn poll(&mut self) -> Result<Option<StopReason>> {
        if self.flash_blocked || self.state != RunState::Running {
            return Ok(None);
        }
        let started = Instant::now();
        let mut resumed = false;
        loop {
            // A breakpoint that keeps resuming must not shut out editor requests.
            if resumed && started.elapsed() >= AUTO_RESUME_BURST {
                self.auto_resuming = true;
                return Ok(None);
            }
            let halted = self.handle.call_blocking(
                Priority::P1,
                |probe: &mut dyn Probe| -> probe_api::Result<bool> {
                    let dll_halted = probe.is_halted()?;
                    if let Ok(dhcsr) = probe.read_u32(DHCSR) {
                        return Ok(dhcsr & DHCSR_S_HALT != 0);
                    }
                    Ok(dll_halted)
                },
            )??;
            if !halted {
                if self.detached.is_some() && self.cancelled() {
                    return self.pause().map(Some);
                }
                if resumed {
                    continue;
                }
                self.auto_resuming = false;
                return Ok(None);
            }
            let reason = self.consume_halt_reason(false)?;
            if self.detached.is_some() {
                match self.resolve_detached(reason)? {
                    DetachedOutcome::Stop(reason) => {
                        self.auto_resuming = false;
                        self.note_stop(&reason)?;
                        return Ok(Some(reason));
                    }
                    DetachedOutcome::FinishLine => {
                        self.auto_resuming = false;
                        let reason = self.step_latched(StepKind::Over)?;
                        return Ok((reason != StopReason::StillRunning).then_some(reason));
                    }
                    DetachedOutcome::Resume => {
                        if self.cancelled() {
                            self.drop_detached()?;
                            self.note_stop(&StopReason::Pause)?;
                            return Ok(Some(StopReason::Pause));
                        }
                        self.begin_stop_tracking();
                        self.resume_raw()?;
                        resumed = true;
                        continue;
                    }
                }
            }
            match self.filter_stop(reason)? {
                Some(reason) => {
                    self.auto_resuming = false;
                    self.note_stop(&reason)?;
                    return Ok(Some(reason));
                }
                None => {
                    self.begin_stop_tracking();
                    self.resume_raw()?;
                    resumed = true;
                }
            }
        }
    }

    /// Detect external resume or single-stepping while `haltd` believes the core is halted.
    pub fn poll_halted(&mut self) -> Result<HaltedPoll> {
        if self.flash_blocked || self.state != RunState::Halted {
            return Ok(HaltedPoll::Unchanged);
        }
        let snap = self.handle.call_blocking(
            Priority::P1,
            |probe: &mut dyn Probe| -> probe_api::Result<Option<(u32, u32, u32, u32)>> {
                let dll_halted = probe.is_halted()?;
                let dhcsr_halted = probe.read_u32(DHCSR).ok().map(|v| v & DHCSR_S_HALT != 0);
                let halted = match dhcsr_halted {
                    Some(h) => dll_halted && h,
                    None => dll_halted,
                };
                if !halted {
                    return Ok(None);
                }
                if dhcsr_halted == Some(true) {
                    if let (Ok(pc), Ok(sp), Ok(lr), Ok(xpsr)) = (
                        read_core_reg_direct(probe, Reg::PC),
                        read_core_reg_direct(probe, Reg::SP),
                        read_core_reg_direct(probe, Reg::LR),
                        read_core_reg_direct(probe, Reg::Xpsr),
                    ) {
                        return Ok(Some((pc & !1, sp, lr, xpsr)));
                    }
                }
                let mut values = [0u32; 4];
                probe.read_core_regs(
                    &[Reg::R(15), Reg::R(13), Reg::R(14), Reg::Xpsr],
                    &mut values,
                )?;
                Ok(Some((values[0] & !1, values[1], values[2], values[3])))
            },
        )??;
        let Some(current) = snap else {
            self.last_halted_snapshot = None;
            self.invalidate();
            self.state = RunState::Running;
            self.begin_stop_tracking();
            return Ok(HaltedPoll::ResumedExternally);
        };
        let Some(previous) = self.last_halted_snapshot else {
            self.last_halted_snapshot = Some(current);
            return Ok(HaltedPoll::Unchanged);
        };
        if previous == current {
            return Ok(HaltedPoll::Unchanged);
        }
        self.last_halted_snapshot = Some(current);
        let mut reason = self.consume_halt_reason(false)?;
        if matches!(reason, StopReason::Pause) {
            reason = StopReason::External;
        }
        self.note_stop(&reason)?;
        Ok(HaltedPoll::MovedExternally(reason))
    }

    /// Synchronize stop metadata when attaching to an already-halted core.
    pub fn observe_stop(&mut self, reason: &StopReason) -> Result<()> {
        self.invalidate();
        self.state = if self.probe_is_halted()? {
            RunState::Halted
        } else {
            RunState::Running
        };
        if self.state == RunState::Halted {
            self.note_stop(reason)?;
        } else {
            self.last_halted_snapshot = None;
        }
        Ok(())
    }

    /// Work out which inlined frames to present at a new stop. A stop at the
    /// first instruction of an inlined body shows the call site first, so that
    /// step-into can enter it without running anything.
    pub(crate) fn note_stop(&mut self, reason: &StopReason) -> Result<()> {
        self.hidden_inline = 0;
        let pc = self.registers()?.r[15] & !1;
        let chain = self.db.scope_at(pc)?;
        let at_entry = chain
            .iter()
            .rev()
            .take_while(|frame| frame.is_inlined && frame.entry_pc == pc)
            .count();
        let hide = match reason {
            StopReason::Step => at_entry,
            StopReason::Breakpoint(_) => {
                // Stay in the body if that is where the breakpoint was set;
                // otherwise present the frame whose line it was set on.
                let here = self.db.line_at(pc)?;
                if self.stop_location == here {
                    0
                } else {
                    chain
                        .iter()
                        .rposition(|frame| {
                            frame.call_site.is_some() && frame.call_site == self.stop_location
                        })
                        .map_or(at_entry, |position| chain.len() - position)
                }
            }
            _ => 0,
        };
        self.hidden_inline = hide;
        self.refresh_halted_snapshot();
        Ok(())
    }

    pub(crate) fn begin_stop_tracking(&mut self) {
        self.stop_location = None;
        self.hidden_inline = 0;
    }

    pub fn pause(&mut self) -> Result<StopReason> {
        self.call(|probe| probe.halt())?;
        self.drop_detached()?;
        let reason = self.consume_halt_reason(true)?;
        self.note_stop(&reason)?;
        Ok(reason)
    }

    /// Start the target, stepping off any breakpoint at the current PC.
    pub fn resume(&mut self) -> Result<()> {
        self.ensure_runnable()?;
        self.begin_stop_tracking();
        self.note_run_started();
        self.resume_raw()
    }

    pub(crate) fn resume_raw(&mut self) -> Result<()> {
        self.ensure_runnable()?;
        if self.state == RunState::Halted {
            let pc = self.registers()?.r[15] & !1;
            if self.breakpoints.has_address(pc) {
                self.call(move |probe| fpb::step_past_breakpoint(probe, pc))?;
                // Stepping into a fault or breakpoint should still be noticed.
            }
        }
        self.last_halted_snapshot = None;
        self.invalidate();
        self.call(|probe| probe.resume())?;
        self.state = RunState::Running;
        Ok(())
    }

    /// Wait until the core halts, the wait is cancelled, or `timeout` passes.
    pub(crate) fn wait_halted(&mut self, timeout: Option<Duration>) -> Result<Waited> {
        let started = Instant::now();
        loop {
            if self.probe_is_halted()? {
                return Ok(Waited::Halted);
            }
            if self.cancelled() {
                return Ok(Waited::Cancelled);
            }
            if timeout.is_some_and(|limit| started.elapsed() > limit) {
                return Ok(Waited::TimedOut);
            }
            std::thread::sleep(HALT_POLL);
        }
    }

    /// Reset and leave the core halted at the reset vector.
    pub fn reset_halt(&mut self) -> Result<()> {
        let db = self.db.clone();
        self.reset_halt_for(&db)
    }

    fn reset_halt_for(&mut self, db: &symbols::SymbolDb) -> Result<()> {
        if self.detached.is_some() && self.state == RunState::Running {
            self.call(|probe| probe.halt())?;
            self.state = RunState::Halted;
        }
        self.drop_detached()?;
        self.begin_stop_tracking();
        self.call(|probe| fpb::preserving_slots(probe, probe_api::flash::reset_and_halt))?;
        self.configure_target()?;
        if self.capabilities.supports_native_rtt {
            self.invalidate_rtt_block(db)?;
        }
        self.call(read_and_clear_dfsr)?;
        self.breakpoints.reset_hits();
        self.cycles = CycleTracker::default();
        self.invalidate();
        self.state = RunState::Halted;
        self.refresh_halted_snapshot();
        Ok(())
    }

    /// RAM survives a reset, so an old RTT control block would look valid until
    /// the new firmware gets round to replacing it.
    fn invalidate_rtt_block(&self, db: &symbols::SymbolDb) -> Result<()> {
        if let Some((address, _)) = db.elf_symbol("_SEGGER_RTT") {
            self.call(move |probe| probe.write_mem(address, &[0u8; 16], AccessWidth::U8))?;
        }
        Ok(())
    }

    pub fn ensure_runnable(&self) -> Result<()> {
        if self.flash_blocked {
            return Err(EngineError::Other(
                "previous flash failed; successfully reload before running".into(),
            ));
        }
        Ok(())
    }

    pub fn check_flash(&self, path: &std::path::Path) -> Result<()> {
        if !self.has_flash_backend()? {
            let reason = if self.probe_kind() == probe_api::ProbeKind::XrDap {
                "XR-DAP download requires a supported target, a readable UID and a verified probe serial; use mdns:<serial> or set probe.expectedSerial for tcp:"
            } else {
                "flash download"
            };
            return Err(ProbeError::Unsupported(reason.into()).into());
        }
        probe_api::flash::validate_file(path)?;
        Ok(())
    }

    // The image is not runnable until post-program reset and any rebinding
    // have also succeeded. Only another complete transaction lifts the gate.
    fn flash_transaction<T>(
        &mut self,
        path: PathBuf,
        program: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.call(move |probe| {
            probe
                .flash_backend()
                .ok_or_else(|| ProbeError::Unsupported("flash download".into()))?
                .begin_transaction(&path)
        })?;
        self.flash_blocked = true;
        let result = program(self);
        let success = result.is_ok();
        let finish = self.call(move |probe| {
            probe
                .flash_backend()
                .ok_or_else(|| ProbeError::Unsupported("flash download".into()))?
                .finish_transaction(success)
        });
        let result = result.and_then(|v| finish.map(|()| v));
        self.flash_blocked = result.is_err();
        if self.flash_blocked {
            self.auto_resuming = false;
            self.invalidate();
            self.last_halted_snapshot = None;
            match self.call(|probe| probe.halt()) {
                Ok(()) => self.state = RunState::Halted,
                Err(e) => self
                    .output
                    .push(format!("cannot halt after flash failure: {e}")),
            }
        }
        result
    }

    /// Download and leave the core halted at the new reset vector.
    pub fn flash(
        &mut self,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
    ) -> Result<Duration> {
        let path = self.options.elf.clone();
        self.check_flash(&path)?;
        self.flash_transaction(path.clone(), |session| {
            let stats = session.call(move |probe| download(probe, &path, &progress))?;
            session.reset_halt()?;
            Ok(stats.elapsed)
        })
    }

    /// Run to the end of `main`'s prologue.
    pub fn run_to_main(&mut self) -> Result<StopReason> {
        self.ensure_runnable()?;
        let main = self
            .db
            .functions("main")
            .into_iter()
            .next()
            .ok_or_else(|| EngineError::Other("the image has no main function".to_owned()))?;
        let target = self.db.after_prologue(main.low, main.high)?;
        let handle = self.place_temporary(target, BpKind::Hw)?;
        let outcome = self.run_until_wanted_stop(target);
        self.remove_temporary(handle)?;
        let result = outcome?;
        self.note_stop(&result)?;
        Ok(result)
    }

    /// Run to `target`, passing over breakpoints whose conditions say so.
    fn run_until_wanted_stop(&mut self, target: u32) -> Result<StopReason> {
        // A pause that has already been handled must not cancel this run.
        self.cancel.store(false, Ordering::SeqCst);
        loop {
            if !self.go_and_wait()? {
                self.call(|probe| probe.halt())?;
                self.consume_halt_reason(true)?;
                return Ok(StopReason::Pause);
            }
            let reason = self.consume_halt_reason(false)?;
            let at_target = self.registers()?.r[15] & !1 == target;
            return Ok(match self.filter_stop(reason)? {
                Some(StopReason::Fault) => StopReason::Fault,
                Some(StopReason::Data(ids)) => StopReason::Data(ids),
                Some(StopReason::Breakpoint(ids)) if !ids.is_empty() => StopReason::Breakpoint(ids),
                Some(_) => StopReason::Entry,
                None if at_target => StopReason::Entry,
                None => {
                    self.begin_stop_tracking();
                    continue;
                }
            });
        }
    }

    pub(crate) fn go_and_wait(&mut self) -> Result<bool> {
        self.resume_raw()?;
        Ok(self.wait_halted(None)? == Waited::Halted)
    }

    /// Run `action` with the core halted, restoring its run state afterwards.
    pub(super) fn while_halted<R>(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let was_running = self.state == RunState::Running;
        if was_running {
            self.call(|probe| probe.halt())?;
            self.state = RunState::Halted;
        }
        // A failed comparator mutation leaves its hardware state unknown.
        // Do not restart onto a possibly still patched instruction.
        let result = action(self)?;
        if was_running && !self.flash_blocked {
            self.call(|probe| probe.resume())?;
            self.state = RunState::Running;
        }
        Ok(result)
    }

    pub(crate) fn note_run_started(&mut self) {
        self.cycles.run_started = Some(Instant::now());
    }

    /// `SystemCoreClock` as the firmware last set it.
    fn core_clock(&mut self) -> Option<u32> {
        let (address, _) = self.db.elf_symbol("SystemCoreClock")?;
        let mut bytes = [0u8; 4];
        self.memory.read(address, &mut bytes).ok()?;
        Some(u32::from_le_bytes(bytes)).filter(|hz| *hz != 0)
    }

    /// Update the cycle count at a stop reported to the user.
    pub fn note_cycles(&mut self) -> Result<Option<CycleDelta>> {
        let now = self.call(|probe| probe.read_u32(dwt::DWT_CYCCNT))?;
        let previous = self.cycles.at_last_stop.replace(now);
        let ran_for = self.cycles.run_started.take().map(|start| start.elapsed());
        let Some(previous) = previous else {
            return Ok(None);
        };
        let cycles = now.wrapping_sub(previous);
        let core_hz = self.core_clock();
        let wrapped = match (core_hz, ran_for) {
            (Some(hz), Some(duration)) => {
                duration.as_secs_f64() * f64::from(hz) >= f64::from(u32::MAX)
            }
            _ => false,
        };
        let delta = CycleDelta {
            cycles,
            core_hz,
            microseconds: core_hz.map(|hz| f64::from(cycles) * 1e6 / f64::from(hz)),
            wrapped,
        };
        self.cycles.delta = Some(delta);
        Ok(Some(delta))
    }

    pub fn last_cycles(&self) -> Option<CycleDelta> {
        self.cycles.delta
    }

    /// Build & Reload: program the image and re-bind everything to it.
    pub fn reload(
        &mut self,
        elf: Option<PathBuf>,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
    ) -> Result<Vec<ResolvedBreakpoint>> {
        self.reload_with(elf, progress, || Ok(()))
    }

    /// Resolve symbols before stopping a healthy stream or disturbing the old
    /// image. Controllers must drain their sampler at this boundary.
    pub fn reload_with(
        &mut self,
        elf: Option<PathBuf>,
        progress: impl Fn(probe_api::Progress) + Send + 'static,
        drain: impl FnOnce() -> probe_api::Result<()>,
    ) -> Result<Vec<ResolvedBreakpoint>> {
        let path = elf.unwrap_or_else(|| self.options.elf.clone());
        self.check_flash(&path)?;
        let db = load_symbols(&path)?;
        let rtos = FreeRtos::detect(&db)?;
        drain()?;
        let resolved = self.flash_transaction(path.clone(), |session| {
            if session.state == RunState::Running {
                session.call(|probe| probe.halt())?;
                session.state = RunState::Halted;
            }
            session.drop_detached()?;
            // Removed first so stale BKPTs do not disturb the sector comparison.
            let handle = session.handle.clone();
            session.breakpoints.unplace_all(&handle)?;

            let image = path.clone();
            session.call(move |probe| download(probe, &image, &progress))?;
            session.reset_halt_for(&db)?;
            let mut resolved = session.breakpoints.rebind(&db, &handle)?;
            let mut memory = HaltedMemory::new(handle.clone());
            resolved.extend(session.breakpoints.rebind_data(&handle, |expression| {
                let parsed = symbols::parse(expression).ok()?;
                match db.evaluate(&parsed, &mut memory).ok()? {
                    symbols::Evaluated::Place(place) if place.bits.is_none() => {
                        Some((place.addr, db.place_size(&place).ok()? as u32))
                    }
                    _ => None,
                }
            })?);
            Ok(resolved)
        })?;
        self.options.elf = path;
        self.db = db;
        self.rtos = rtos;
        Ok(resolved)
    }
}
