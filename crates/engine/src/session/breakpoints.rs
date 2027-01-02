use probe_api::{BpHandle, BpKind};
use symbols::Number;

use crate::breakpoints::{
    DataRequest, FunctionBreakpoint, LineBreakpoint, Placement, ResolvedBreakpoint,
};
use crate::conditions::LogPart;
use crate::coresight::fpb;
use crate::coresight::post_connect::set_vector_catch;
use crate::coresight::regs::{
    VC_ALL_FAULTS, VC_BUSFAULT, VC_HARDFAULT, VC_MEMMANAGE, VC_USAGEFAULT,
};

use super::{FrameMemory, LaunchOptions, Result, Session, StopReason};

/// Bits for one exception filter of the editor.
fn catch_bits(filter: &str) -> u32 {
    match filter {
        "hardfault" => VC_HARDFAULT,
        "busfault" => VC_BUSFAULT,
        "memmanage" => VC_MEMMANAGE,
        "usagefault" => VC_USAGEFAULT,
        _ => 0,
    }
}

pub(super) fn default_catch(options: &LaunchOptions) -> u32 {
    if options.project.debug.vector_catch {
        VC_ALL_FAULTS
    } else {
        0
    }
}

impl Session {
    fn condition_holds(&mut self, id: i64, thread: i64) -> Result<bool> {
        let Some(condition) = self
            .breakpoints
            .behavior(id)
            .and_then(|behavior| behavior.condition.clone())
        else {
            return Ok(true);
        };
        let (locals, synthetic) = self.stop_locals_at(thread, 0)?;
        let db = self.db.clone();
        let mut memory = FrameMemory {
            inner: &mut self.memory,
            synthetic,
        };
        let value: Number = db.evaluate_number(&condition, &mut memory, &locals)?;
        Ok(value.is_true())
    }

    fn render_log(&mut self, parts: &[LogPart], thread: i64) -> String {
        let mut text = String::new();
        for part in parts {
            match part {
                LogPart::Text(literal) => text.push_str(literal),
                LogPart::Expression(expression) => {
                    match self.evaluate(expression, Some((thread, 0))) {
                        Ok(view) => text.push_str(&view.value),
                        Err(error) => text.push_str(&format!("<{error}>")),
                    }
                }
            }
        }
        text
    }

    /// Decide one breakpoint's hit. A condition that cannot be evaluated stops
    /// the target, because silently carrying on would hide the mistake.
    fn hit_wants_stop(&mut self, id: i64, thread: i64) -> Result<bool> {
        match self.condition_holds(id, thread) {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(error) => {
                self.output
                    .push(format!("breakpoint condition failed: {error}"));
                return Ok(true);
            }
        }
        let hits = self.breakpoints.count_hit(id);
        let Some(behavior) = self.breakpoints.behavior(id) else {
            return Ok(true);
        };
        if behavior.hit.is_some_and(|hit| !hit.matches(hits)) {
            return Ok(false);
        }
        let Some(parts) = behavior.log.clone() else {
            return Ok(true);
        };
        let message = self.render_log(&parts, thread);
        self.output.push(message);
        Ok(false)
    }

    /// Apply breakpoint conditions to a stop. Returns None if the target
    /// should simply continue, which the caller then does.
    pub(crate) fn filter_stop(&mut self, reason: StopReason) -> Result<Option<StopReason>> {
        let ids = match &reason {
            StopReason::Breakpoint(ids) | StopReason::Data(ids) => ids.clone(),
            _ => return Ok(Some(reason)),
        };
        let plain = ids.iter().all(|id| {
            self.breakpoints
                .behavior(*id)
                .is_none_or(|behavior| behavior.is_plain())
        });
        if plain {
            return Ok(Some(reason));
        }
        self.note_stop(&reason)?;
        let thread = self.current_thread()?;
        self.shallow_unwind = true;
        let mut wanted = Vec::new();
        let mut failure = None;
        for id in ids {
            match self.hit_wants_stop(id, thread) {
                Ok(true) => wanted.push(id),
                Ok(false) => {}
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        // A partial stack must not be mistaken for the real one.
        self.shallow_unwind = false;
        self.stack = None;
        if let Some(error) = failure {
            return Err(error);
        }
        if wanted.is_empty() {
            return Ok(None);
        }
        Ok(Some(match reason {
            StopReason::Data(_) => StopReason::Data(wanted),
            _ => StopReason::Breakpoint(wanted),
        }))
    }

    pub fn place_temporary(&self, address: u32, kind: BpKind) -> Result<BpHandle> {
        self.call(move |probe| fpb::set_breakpoint(probe, address, kind))
    }

    pub fn remove_temporary(&self, handle: BpHandle) -> Result<()> {
        self.call(move |probe| fpb::clear_breakpoint(probe, handle))
    }
}

/// Resolve a function name or `file:line` target to a hardware breakpoint address and label.
pub fn resolve_breakpoint_address(db: &symbols::SymbolDb, target: &str) -> Result<(u32, String)> {
    if let Some((file_part, line_str)) = target.rsplit_once(':') {
        if let Ok(line) = line_str.parse::<u32>() {
            let resolved = db.resolve_line(file_part, line)?.ok_or_else(|| {
                super::EngineError::Other(format!("no code near {file_part}:{line}"))
            })?;
            let addr = resolved.addresses.first().copied().ok_or_else(|| {
                super::EngineError::Other(format!("no address for {file_part}:{line}"))
            })?;
            return Ok((addr, format!("{}:{}", resolved.file, resolved.line)));
        }
    }
    let funcs = db.functions(target);
    let found = funcs
        .first()
        .ok_or_else(|| super::EngineError::Other(format!("no function named {target:?}")))?;
    let addr = db
        .after_prologue(found.low, found.high)
        .unwrap_or(found.low);
    Ok((addr, found.name.clone()))
}

impl Session {
    /// Replace the breakpoints in `file`.
    pub fn set_source_breakpoints(
        &mut self,
        file: &str,
        lines: &[LineBreakpoint],
    ) -> Result<Vec<ResolvedBreakpoint>> {
        let file = file.to_owned();
        let lines = lines.to_vec();
        self.while_halted(move |session| {
            let db = session.db.clone();
            let handle = session.handle.clone();
            Ok(session
                .breakpoints
                .set_source(&db, &handle, &file, &lines)?)
        })
    }

    /// Replace the function breakpoints.
    pub fn set_function_breakpoints(
        &mut self,
        functions: &[FunctionBreakpoint],
    ) -> Result<Vec<ResolvedBreakpoint>> {
        let functions = functions.to_vec();
        self.while_halted(move |session| {
            let db = session.db.clone();
            let handle = session.handle.clone();
            Ok(session
                .breakpoints
                .set_functions(&db, &handle, &functions)?)
        })
    }

    /// Confirmed placements, with their post-reload addresses and sizes.
    pub fn active_data_breakpoints(&self) -> impl Iterator<Item = &DataRequest> {
        self.breakpoints.active_data()
    }

    /// Replace the data breakpoints.
    pub fn set_data_breakpoints(
        &mut self,
        requests: &[DataRequest],
    ) -> Result<Vec<ResolvedBreakpoint>> {
        let requests = requests.to_vec();
        self.while_halted(move |session| {
            let handle = session.handle.clone();
            Ok(session.breakpoints.set_data(&handle, &requests)?)
        })
    }

    /// Choose which faults halt on entry. A project with `vectorCatch: false`
    /// stays off whatever the editor sends.
    pub fn set_exception_filters(&mut self, filters: &[String]) -> Result<()> {
        let wanted = filters.iter().fold(0, |bits, name| bits | catch_bits(name));
        self.fault_catch = if self.debug_config().vector_catch {
            wanted
        } else {
            0
        };
        let bits = self.fault_catch;
        self.call(move |probe| set_vector_catch(probe, bits))
    }

    pub fn reconcile_hardware_breakpoints(&mut self) -> Result<Vec<ResolvedBreakpoint>> {
        // Native hooks (J-Link) return opaque handles, not FP_COMP indices.
        if !matches!(
            self.bound_probe.kind,
            probe_api::ProbeKind::ProbeRs | probe_api::ProbeKind::XrDap
        ) {
            return Ok(Vec::new());
        }
        Ok(self.breakpoints.reconcile_fpb(&self.handle)?)
    }

    /// A Run keepalive must not leave debugger-owned comparators behind.
    pub fn has_debug_breakpoints(&self) -> bool {
        self.detached.is_some() || self.breakpoints.has_placements()
    }

    pub fn breakpoint_placements(&self) -> Vec<Placement> {
        self.breakpoints.placements()
    }
}
