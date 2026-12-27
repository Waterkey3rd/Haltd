//! Stop-scoped DAP frame and variable handle table.
//!
//! Every target stop receives a monotonic [`StopId`]. `frameId` and
//! `variablesReference` integers are allocated monotonically across the whole
//! DAP session and bound to the stop that produced them, so resuming or moving
//! to a newer stop invalidates prior handles without ever aliasing old numeric
//! IDs onto a new stop's stack frames or variables.

use std::collections::HashMap;
use std::sync::Arc;

use haltd_contracts::StopId;
use serde_json::Value;
use symbols::Place;

use crate::diagnose::Diagnostic;

pub(super) enum VarNode {
    Locals {
        thread: i64,
        frame: usize,
    },
    Registers {
        thread: i64,
        frame: usize,
    },
    Fpu {
        thread: i64,
        frame: usize,
    },
    Globals,
    Children {
        place: Place,
        synthetic: Arc<Vec<u8>>,
        expr: Option<String>,
    },
    Peripherals,
    Peripheral(String),
    PeripheralRegister {
        peripheral: String,
        register: String,
        value: u32,
    },
}

#[derive(Clone, Copy)]
struct FrameBinding {
    stop_id: StopId,
    thread: i64,
    frame: usize,
}

struct VarBinding {
    stop_id: Option<StopId>,
    node: VarNode,
}

pub(super) struct StopHandleTable {
    next_stop: StopId,
    active_stop: Option<StopId>,
    next_frame_id: i64,
    next_var_ref: i64,
    frames: HashMap<i64, FrameBinding>,
    variables: HashMap<i64, VarBinding>,
}

impl StopHandleTable {
    pub(super) fn new() -> Self {
        Self {
            next_stop: StopId::INITIAL,
            active_stop: None,
            next_frame_id: 1,
            next_var_ref: 1,
            frames: HashMap::new(),
            variables: HashMap::new(),
        }
    }

    pub(super) fn active_stop(&self) -> Option<StopId> {
        self.active_stop
    }

    /// Clear previous handles and mint a strictly newer [`StopId`].
    pub(super) fn enter_stop(&mut self) -> StopId {
        self.frames.clear();
        self.variables.clear();
        let id = self.next_stop;
        let _ = self.next_stop.advance();
        self.active_stop = Some(id);
        id
    }

    /// Return the active [`StopId`] while halted, minting one if halted before
    /// an explicit stop event was emitted (e.g. direct test harness setup).
    pub(super) fn ensure_stop(&mut self) -> StopId {
        match self.active_stop {
            Some(id) => id,
            None => self.enter_stop(),
        }
    }

    /// Invalidate all stop-scoped handles on resume, reset, reload, or detach.
    /// Monotonic counters never reset so prior numeric IDs are never reused.
    pub(super) fn invalidate(&mut self) {
        self.active_stop = None;
        self.frames.clear();
        self.variables.clear();
    }

    pub(super) fn register_frame(&mut self, stop_id: StopId, thread: i64, frame: usize) -> i64 {
        let id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.saturating_add(1);
        self.frames.insert(
            id,
            FrameBinding {
                stop_id,
                thread,
                frame,
            },
        );
        id
    }

    pub(super) fn resolve_frame(&self, frame_id: i64) -> Result<(i64, usize), Diagnostic> {
        let Some(current_stop) = self.active_stop else {
            return Err("stale frame reference: target is no longer halted at that stop".into());
        };
        let Some(binding) = self.frames.get(&frame_id) else {
            return Err("stale or unknown frame reference".into());
        };
        if binding.stop_id != current_stop {
            return Err("stale frame reference from a previous stop".into());
        }
        Ok((binding.thread, binding.frame))
    }

    /// Resolve an optional DAP `frameId` argument.
    ///
    /// Omitted or `null` means frameless/global evaluation (`Ok(None)`), which
    /// remains valid while running. An explicit integer `frameId` MUST match
    /// the current stop; stale IDs are rejected rather than silently downgraded
    /// to global scope.
    pub(super) fn resolve_optional_frame(
        &self,
        raw: &Value,
    ) -> Result<Option<(i64, usize)>, Diagnostic> {
        if raw.is_null() {
            return Ok(None);
        }
        let frame_id = raw.as_i64().ok_or("frameId must be an integer")?;
        self.resolve_frame(frame_id).map(Some)
    }

    pub(super) fn register_var(&mut self, node: VarNode) -> i64 {
        let reference = self.next_var_ref;
        self.next_var_ref = self.next_var_ref.saturating_add(1);
        self.variables.insert(
            reference,
            VarBinding {
                stop_id: self.active_stop,
                node,
            },
        );
        reference
    }

    pub(super) fn get_var(&self, reference: i64) -> Result<&VarNode, Diagnostic> {
        let Some(binding) = self.variables.get(&reference) else {
            return Err("stale or unknown variable reference".into());
        };
        if binding.stop_id != self.active_stop {
            return Err("stale variable reference from a previous stop".into());
        }
        Ok(&binding.node)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn handles_never_reuse_ids_across_stops_and_reject_stale_references() {
        let mut table = StopHandleTable::new();
        assert_eq!(table.active_stop(), None);

        let s1 = table.enter_stop();
        assert_eq!(s1.get(), 1);
        let f1 = table.register_frame(s1, 1, 0);
        let v1 = table.register_var(VarNode::Locals {
            thread: 1,
            frame: 0,
        });
        assert_eq!(table.resolve_frame(f1).unwrap(), (1, 0));
        assert!(table.get_var(v1).is_ok());

        // Resume invalidates all stop-1 handles; frameless eval stays allowed.
        table.invalidate();
        assert_eq!(table.active_stop(), None);
        assert!(table.resolve_frame(f1).is_err());
        assert!(table.resolve_optional_frame(&json!(f1)).is_err());
        assert_eq!(table.resolve_optional_frame(&Value::Null).unwrap(), None);
        assert!(table.get_var(v1).is_err());

        // Running-time global expansion handle works while running, then invalidates on next stop.
        let v_run = table.register_var(VarNode::Globals);
        assert!(v_run > v1);
        assert!(table.get_var(v_run).is_ok());

        // Second stop mints strictly newer stop_id, frameId, and variablesReference.
        let s2 = table.enter_stop();
        assert_eq!(s2.get(), 2);
        assert!(table.get_var(v_run).is_err());
        let f2 = table.register_frame(s2, 1, 0);
        let v2 = table.register_var(VarNode::Locals {
            thread: 1,
            frame: 0,
        });
        assert!(f2 > f1);
        assert!(v2 > v_run);
        assert!(table.resolve_frame(f1).is_err());
        assert!(table.resolve_optional_frame(&json!(f1)).is_err());
        assert!(table.get_var(v1).is_err());
        assert_eq!(table.resolve_frame(f2).unwrap(), (1, 0));
        assert!(table.get_var(v2).is_ok());
    }
}
