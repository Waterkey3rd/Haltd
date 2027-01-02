use symbols::{CoreRegisters, FrameKind, SourceLocation, UnwindStopReason};

use crate::fault::{self, FaultRegisters};
use crate::rtos::freertos::{Task, TaskList, TaskState};

use super::{
    DisplayFrame, FaultReport, Result, RunState, Session, UnwoundStack, IPSR_MASK, MAIN_THREAD,
    MAX_DISPLAY_FRAMES,
};

impl Session {
    /// Explain the fault the core is in.
    pub fn fault_report(&mut self) -> Result<FaultReport> {
        let registers = self.call(|probe| FaultRegisters::read(probe))?;
        let exception = self.registers()?.xpsr & IPSR_MASK;
        let thread = self.current_thread()?;
        let frames = self.stack_trace(thread).unwrap_or_default();
        // The frame below the exception boundary is the code that faulted. If
        // stacking failed there is no boundary, and the top frame is all we have.
        let boundary = frames.iter().position(|frame| frame.is_exception);
        let site = boundary
            .and_then(|index| frames.get(index + 1))
            .or(frames.first());
        // A bad branch faults at an address with no code, so the source line
        // is the nearest caller that has one.
        let source = boundary
            .and_then(|index| frames[index + 1..].iter().find(|f| f.location.is_some()))
            .or(site);
        Ok(FaultReport {
            exception,
            exception_name: fault::exception_name(exception),
            summary: fault::summarize(exception, &registers),
            causes: fault::decode_causes(&registers),
            address: fault::fault_address(&registers),
            imprecise: fault::is_imprecise(&registers),
            registers,
            thread,
            pc: site.map(|frame| frame.pc),
            function: source.map(|frame| frame.name.clone()),
            location: source.and_then(|frame| frame.location.clone()),
        })
    }

    /// Read Cortex-M SCS fault registers directly without assuming the core is halted.
    pub fn fault_registers(&self) -> Result<FaultRegisters> {
        self.call(|probe| FaultRegisters::read(probe))
    }

    pub fn tasks(&mut self) -> Result<Option<Vec<Task>>> {
        let Some(rtos) = &self.rtos else {
            return Ok(None);
        };
        Ok(Some(rtos.tasks(&mut self.memory)?.tasks))
    }

    /// Snapshot FreeRTOS tasks along with kernel task count.
    pub fn task_list(&mut self) -> Result<Option<TaskList>> {
        let Some(rtos) = &self.rtos else {
            return Ok(None);
        };
        if self.state != RunState::Halted {
            self.memory.clear();
        }
        Ok(Some(rtos.tasks(&mut self.memory)?))
    }

    /// Snapshot registers, SCS state, MSP/PSP windows, and unwound frames while halted.
    pub fn stack_dump_snapshot(&mut self) -> Result<serde_json::Value> {
        if self.state != RunState::Halted {
            return Err(super::EngineError::Other("the target is running".into()));
        }
        let regs = self.registers()?;
        let thread = self.current_thread().unwrap_or(MAIN_THREAD);
        let unwind = self.unwind_frames(thread).ok();
        self.call(move |probe| {
            Ok(fault::capture_stack_dump(
                probe,
                &regs,
                unwind
                    .as_ref()
                    .map(|(frames, stop)| (frames.as_slice(), stop)),
            ))
        })
    }

    /// Snapshot FreeRTOS tasks and unwind each task stack while halted.
    pub fn tasks_with_backtraces(
        &mut self,
    ) -> Result<Option<(TaskList, Vec<Vec<symbols::StackFrame>>)>> {
        if self.state != RunState::Halted {
            return Err(super::EngineError::Other("the target is running".into()));
        }
        let Some(rtos) = &self.rtos else {
            return Ok(None);
        };
        let list = rtos.tasks(&mut self.memory)?;
        let running_regs = self.registers().ok();
        let mut traces = Vec::with_capacity(list.tasks.len());
        for task in &list.tasks {
            let regs = if task.state == TaskState::Running {
                running_regs
            } else {
                rtos.saved_context(task, &mut self.memory).ok()
            };
            let frames = match regs {
                Some(r) => self.db.unwind(&r, &mut self.memory).unwrap_or_default(),
                None => Vec::new(),
            };
            traces.push(frames);
        }
        Ok(Some((list, traces)))
    }

    fn start_registers(&mut self, thread: i64) -> Result<CoreRegisters> {
        // Walking the kernel's task lists takes tens of milliseconds, which
        // the thread that is running on the core never needs.
        if thread != MAIN_THREAD && !self.is_current_thread(thread)? {
            if let Some(rtos) = &self.rtos {
                let list = rtos.tasks(&mut self.memory)?.tasks;
                if let Some(task) = list
                    .iter()
                    .find(|task| i64::from(task.tcb) == thread && task.state != TaskState::Running)
                {
                    return Ok(rtos.saved_context(task, &mut self.memory)?);
                }
            }
        }
        self.registers()
    }

    pub(crate) fn current_task(&mut self) -> Result<Option<u32>> {
        let Some(rtos) = &self.rtos else {
            return Ok(None);
        };
        Ok(Some(rtos.current_tcb(&mut self.memory)?))
    }

    pub(super) fn is_current_thread(&mut self, thread: i64) -> Result<bool> {
        Ok(thread == MAIN_THREAD
            || self
                .current_task()?
                .is_none_or(|current| i64::from(current) == thread))
    }

    pub(super) fn ensure_stack(&mut self, thread: i64) -> Result<&UnwoundStack> {
        if self.stack.as_ref().is_none_or(|s| s.thread != thread) {
            let start = self.start_registers(thread)?;
            let limit = if self.shallow_unwind {
                1
            } else {
                MAX_DISPLAY_FRAMES
            };
            let (frames, stop_reason) = self.db.unwind_detailed(&start, &mut self.memory, limit)?;
            let current = self.is_current_thread(thread)?;
            let hidden = if current { self.hidden_inline } else { 0 };
            let override_location = self.stop_location.clone().filter(|_| current);
            let show_stop_label = !self.shallow_unwind;
            let display = self.expand_frames(
                &frames,
                hidden,
                override_location,
                &stop_reason,
                show_stop_label,
            )?;
            self.stack = Some(UnwoundStack {
                thread,
                frames,
                display,
                stop_reason,
            });
        }
        Ok(self.stack.as_ref().expect("just filled"))
    }

    /// Why unwinding stopped on the thread most recently asked about, if known.
    pub fn last_unwind_stop_reason(&self, thread: i64) -> Option<UnwindStopReason> {
        self.stack
            .as_ref()
            .filter(|s| s.thread == thread)
            .map(|s| s.stop_reason.clone())
    }

    fn expand_frames(
        &mut self,
        frames: &[symbols::StackFrame],
        hidden: usize,
        mut top_location: Option<SourceLocation>,
        stop_reason: &UnwindStopReason,
        show_stop_label: bool,
    ) -> Result<Vec<DisplayFrame>> {
        let has_external_irq = frames
            .iter()
            .any(|frame| matches!(frame.kind, FrameKind::Exception { number, .. } if number >= 16));
        let device = if has_external_irq {
            self.peripherals().ok().flatten()
        } else {
            None
        };
        let mut display = Vec::new();
        for (real, frame) in frames.iter().enumerate() {
            if let FrameKind::Exception { number, heuristic } = frame.kind {
                display.push(DisplayFrame {
                    name: format_exception_frame(number, heuristic, device.as_deref()),
                    location: None,
                    pc: frame.pc,
                    is_inlined: false,
                    is_exception: true,
                    is_label: false,
                    real,
                    chain_index: 0,
                });
                continue;
            }
            let chain = self.db.scope_at(frame.lookup_pc)?;
            if chain.is_empty() {
                display.push(DisplayFrame {
                    name: frame.function.clone().unwrap_or_else(|| "??".to_owned()),
                    location: None,
                    pc: frame.pc,
                    is_inlined: false,
                    is_exception: false,
                    is_label: false,
                    real,
                    chain_index: 0,
                });
                continue;
            }
            let skip = if real == 0 { hidden } else { 0 };
            let visible = chain.len().saturating_sub(skip).max(1);
            let mut location = if visible < chain.len() {
                chain[visible].call_site.clone()
            } else {
                self.db.line_at(frame.lookup_pc)?
            };
            if real == 0 {
                if let Some(top) = top_location.take() {
                    location = Some(top);
                }
            }
            for index in (0..visible).rev() {
                display.push(DisplayFrame {
                    name: chain[index].name.clone(),
                    location: location.clone(),
                    pc: frame.pc,
                    is_inlined: chain[index].is_inlined,
                    is_exception: false,
                    is_label: false,
                    real,
                    chain_index: index,
                });
                location = chain[index].call_site.clone();
            }
        }
        if show_stop_label {
            let stop_label = match *stop_reason {
                UnwindStopReason::Bottom | UnwindStopReason::LimitReached => None,
                UnwindStopReason::NoUnwindInfo { pc } => Some((
                    format!("<unwind stopped: no unwind info at 0x{pc:08x}>"),
                    pc,
                )),
                UnwindStopReason::MemoryError { pc, addr } => Some((
                    format!("<unwind stopped: memory read 0x{addr:08x} failed at 0x{pc:08x}>"),
                    pc,
                )),
                UnwindStopReason::CfaDidNotAdvance { pc, cfa } => Some((
                    format!("<unwind stopped: CFA stuck at 0x{cfa:08x} (pc 0x{pc:08x})>"),
                    pc,
                )),
                UnwindStopReason::ZeroReturnAddress { pc } => {
                    Some((format!("<unwind stopped: zero LR at 0x{pc:08x}>"), pc))
                }
            };
            if let Some((name, pc)) = stop_label {
                display.push(DisplayFrame {
                    name,
                    location: None,
                    pc,
                    is_inlined: false,
                    is_exception: false,
                    is_label: true,
                    real: frames.len(),
                    chain_index: 0,
                });
            }
        }
        Ok(display)
    }

    pub fn stack_trace(&mut self, thread: i64) -> Result<Vec<DisplayFrame>> {
        Ok(self.ensure_stack(thread)?.display.clone())
    }

    /// Raw unwound frames and unwind stop reason for the given thread.
    pub fn unwind_frames(
        &mut self,
        thread: i64,
    ) -> Result<(Vec<symbols::StackFrame>, UnwindStopReason)> {
        let stack = self.ensure_stack(thread)?;
        Ok((stack.frames.clone(), stack.stop_reason.clone()))
    }
}

pub(super) fn format_exception_short(number: u32, device: Option<&svd::Device>) -> String {
    match number {
        2 => "NMI".to_owned(),
        3 => "HardFault".to_owned(),
        4 => "MemManage".to_owned(),
        5 => "BusFault".to_owned(),
        6 => "UsageFault".to_owned(),
        11 => "SVCall".to_owned(),
        12 => "DebugMonitor".to_owned(),
        14 => "PendSV".to_owned(),
        15 => "SysTick".to_owned(),
        n if n >= 16 => {
            let irq = n - 16;
            match device.and_then(|d| d.interrupts.get(&irq)) {
                Some(name) => format!("IRQ {irq} ({name})"),
                None => format!("IRQ {irq}"),
            }
        }
        n => format!("exception {n}"),
    }
}

fn format_exception_frame(number: u32, heuristic: bool, device: Option<&svd::Device>) -> String {
    let base = format_exception_short(number, device);
    if heuristic {
        format!("<exception: {base} (heuristic)>")
    } else {
        format!("<exception: {base}>")
    }
}
