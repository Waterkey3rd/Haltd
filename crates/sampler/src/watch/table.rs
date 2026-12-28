use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

use probe_api::actor::Priority;
use symbols::{MemoryReader, Place};
use tokio::sync::broadcast;

use crate::codec::Scalar;
use crate::{Bound, ProbeMemory, Sampler};

use super::render::{
    children_of, eval_for_watch, format_hex_addr, is_expandable, render_place_full, EvaluatedTick,
    RenderedWatch,
};
use super::{WatchInfo, WatchValue};

const TICK: Duration = Duration::from_millis(25);
const UPDATE_CHANNEL: usize = 64;
/// Highest Live Watch refresh rate. Zero means refresh only when the target stops.
pub(super) const MAX_RATE_HZ: u32 = 20;
pub(super) const DEFAULT_RATE_HZ: u32 = 5;

pub(super) struct Watch {
    pub(super) parent: Option<u32>,
    pub(super) name: String,
    pub(super) expr: String,
    pub(super) rate_hz: u32,
    pub(super) place: Option<Place>,
    pub(super) dynamic: bool,
    pub(super) type_name: String,
    pub(super) expandable: bool,
    pub(super) writable: bool,
    pub(super) error: Option<String>,
    pub(super) value: String,
    pub(super) address: Option<String>,
    pub(super) bit_range: Option<String>,
    pub(super) size: Option<u32>,
    pub(super) raw_hex: Option<String>,
    pub(super) scalar_kind: Option<&'static str>,
    pub(super) next_due: Instant,
    /// Its members are shown, so reading the whole object would be wasted.
    pub(super) expanded: bool,
}

impl Watch {
    pub(super) fn info(&self, id: u32) -> WatchInfo {
        WatchInfo {
            id,
            parent: self.parent,
            name: self.name.clone(),
            expr: self.expr.clone(),
            type_name: self.type_name.clone(),
            expandable: self.expandable,
            writable: self.writable,
            rate_hz: self.rate_hz,
            value: self.value.clone(),
            error: self.error.clone(),
            plottable: self.place.is_some() && symbols::parse(&self.expr).is_ok(),
            address: self.address.clone(),
            bit_range: self.bit_range.clone(),
            size: self.size,
            raw_hex: self.raw_hex.clone(),
            scalar_kind: self.scalar_kind,
        }
    }

    pub(super) fn clear_resolved(&mut self, error: String) {
        self.place = None;
        self.expandable = false;
        self.writable = false;
        self.value = String::new();
        self.address = None;
        self.bit_range = None;
        self.size = None;
        self.raw_hex = None;
        self.scalar_kind = None;
        self.error = Some(error);
    }

    fn update_payload(&self, id: u32) -> WatchValue {
        WatchValue {
            id,
            value: self.value.clone(),
            raw_hex: self.raw_hex.clone(),
            address: self.address.clone(),
            error: self.error.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct Table {
    pub(super) entries: BTreeMap<u32, Watch>,
    pub(super) next_id: u32,
    pub(super) refresh_all: bool,
    binding: Weak<Bound>,
}

pub(crate) struct Watches {
    pub(super) table: Mutex<Table>,
    pub(crate) updates: broadcast::Sender<Arc<Vec<WatchValue>>>,
}

pub(super) fn remove_descendants(table: &mut Table, id: u32) {
    let children: Vec<u32> = table
        .entries
        .iter()
        .filter(|(_, watch)| watch.parent == Some(id))
        .map(|(child, _)| *child)
        .collect();
    for child in children {
        remove_descendants(table, child);
        table.entries.remove(&child);
    }
}

enum TickOutcome {
    StaticPlace(u32, RenderedWatch),
    DynamicExpr(
        u32,
        Result<EvaluatedTick, String>,
        Option<Vec<(String, Place)>>,
    ),
}

impl Watches {
    pub(crate) fn new() -> Self {
        Self {
            table: Mutex::new(Table {
                next_id: 1,
                ..Table::default()
            }),
            updates: broadcast::channel(UPDATE_CHANNEL).0,
        }
    }

    pub(super) fn fill_place(
        &self,
        watch: &mut Watch,
        bound: &Bound,
        place: Place,
        memory: &mut dyn MemoryReader,
    ) {
        let db = &bound.binding.db;
        let rendered = render_place_full(bound, place, memory);
        watch.place = Some(place);
        watch.type_name = db.type_name(place.ty);
        watch.expandable = is_expandable(bound, place, memory);
        watch.writable = Scalar::of(db, &place).is_some();
        watch.address = Some(format_hex_addr(place.addr));
        watch.bit_range = symbols::format_bit_range(&place);
        watch.size = rendered.size;
        watch.raw_hex = rendered.raw_hex;
        watch.scalar_kind = rendered.scalar_kind;
        watch.value = rendered.value;
        watch.error = rendered.error;
    }

    pub(super) fn apply_eval(
        &self,
        watch: &mut Watch,
        eval: Result<EvaluatedTick, String>,
    ) -> bool {
        let old = (
            watch.value.clone(),
            watch.raw_hex.clone(),
            watch.address.clone(),
            watch.error.clone(),
        );
        match eval {
            Ok(EvaluatedTick::Place {
                place,
                rendered,
                expandable,
                writable,
                type_name,
            }) => {
                watch.place = Some(place);
                watch.type_name = type_name;
                watch.expandable = expandable;
                watch.writable = writable;
                watch.address = Some(format_hex_addr(place.addr));
                watch.bit_range = symbols::format_bit_range(&place);
                watch.size = rendered.size;
                watch.raw_hex = rendered.raw_hex;
                watch.scalar_kind = rendered.scalar_kind;
                watch.value = rendered.value;
                watch.error = rendered.error;
            }
            Ok(EvaluatedTick::Computed {
                type_name,
                value,
                raw_hex,
                scalar_kind,
                size,
            }) => {
                watch.place = None;
                watch.type_name = type_name;
                watch.expandable = false;
                watch.writable = false;
                watch.address = None;
                watch.bit_range = None;
                watch.size = size;
                watch.raw_hex = raw_hex;
                watch.scalar_kind = scalar_kind;
                watch.value = value;
                watch.error = None;
            }
            Err(error) => {
                watch.clear_resolved(error);
            }
        }
        old != (
            watch.value.clone(),
            watch.raw_hex.clone(),
            watch.address.clone(),
            watch.error.clone(),
        )
    }

    /// Expressions are resolved again against a new target or image. Children
    /// are dropped: clients expand them afresh.
    pub(crate) fn rebind(
        &self,
        sampler: &Sampler,
        bound: &Arc<Bound>,
        strict: bool,
    ) -> probe_api::Result<()> {
        let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
        let roots: Vec<_> = self
            .table
            .lock()
            .expect("watch lock")
            .entries
            .iter()
            .filter(|(_, w)| w.parent.is_none())
            .map(|(id, w)| (*id, w.expr.clone()))
            .collect();
        let mut resolved = Vec::with_capacity(roots.len());
        for (id, expr) in roots {
            let eval = eval_for_watch(bound, &expr, &mut memory, true);
            if strict {
                memory.check_transport()?;
            }
            resolved.push((id, expr, eval));
        }
        let mut table = self.table.lock().expect("watch lock");
        if !sampler.bound().is_some_and(|b| Arc::ptr_eq(&b, bound)) {
            return Err(probe_api::ProbeError::NotConnected);
        }
        table.binding = Arc::downgrade(bound);
        table.entries.retain(|_, watch| watch.parent.is_none());
        for (id, expr, eval) in resolved {
            let Some(watch) = table.entries.get_mut(&id).filter(|w| w.expr == expr) else {
                continue;
            };
            watch.expanded = false;
            self.apply_eval(watch, eval);
        }
        Ok(())
    }

    pub(crate) fn refresh_on_stop(&self) {
        self.table.lock().expect("watch lock").refresh_all = true;
    }

    /// Render every watch that is due, publishing the ones that changed.
    fn tick(&self, sampler: &Sampler) {
        let Some(bound) = sampler.bound() else { return };
        let now = Instant::now();
        enum DueItem {
            Static(u32, Place),
            Dynamic {
                id: u32,
                expr: String,
                expanded: bool,
                prev_addr: Option<u32>,
            },
        }
        let due: Vec<DueItem> = {
            let mut table = self.table.lock().expect("watch lock");
            if !table.binding.ptr_eq(&Arc::downgrade(&bound)) {
                return;
            }
            let refresh_all = std::mem::take(&mut table.refresh_all);
            table
                .entries
                .iter_mut()
                .filter_map(|(id, watch)| {
                    let is_due = refresh_all || (watch.rate_hz > 0 && watch.next_due <= now);
                    if !is_due {
                        return None;
                    }
                    if watch.dynamic {
                        if watch.rate_hz > 0 {
                            watch.next_due = now + Duration::from_secs(1) / watch.rate_hz;
                        }
                        return Some(DueItem::Dynamic {
                            id: *id,
                            expr: watch.expr.clone(),
                            expanded: watch.expanded,
                            prev_addr: watch.place.map(|p| p.addr),
                        });
                    }
                    let place = watch.place.filter(|_| !watch.expanded)?;
                    if watch.rate_hz > 0 {
                        watch.next_due = now + Duration::from_secs(1) / watch.rate_hz;
                    }
                    Some(DueItem::Static(*id, place))
                })
                .collect()
        };
        if due.is_empty() {
            return;
        }
        // The probe is used without holding the table, so clients stay responsive.
        let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
        if bound.binding.probe.kind == probe_api::ProbeKind::XrDap {
            memory.0.prefetch(due.iter().filter_map(|item| match item {
                DueItem::Static(_, place) => Some((
                    place.addr,
                    bound.binding.db.place_size(place).ok()? as usize,
                )),
                DueItem::Dynamic { .. } => None,
            }));
        }
        let outcomes: Vec<TickOutcome> = due
            .into_iter()
            .map(|item| match item {
                DueItem::Static(id, place) => {
                    TickOutcome::StaticPlace(id, render_place_full(&bound, place, &mut memory))
                }
                DueItem::Dynamic {
                    id,
                    expr,
                    expanded,
                    prev_addr,
                } => {
                    let eval = eval_for_watch(&bound, &expr, &mut memory, !expanded);
                    let new_children = if expanded {
                        match &eval {
                            Ok(EvaluatedTick::Place { place, .. })
                                if Some(place.addr) != prev_addr =>
                            {
                                Some(children_of(&bound, *place, &mut memory))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    TickOutcome::DynamicExpr(id, eval, new_children)
                }
            })
            .collect();

        let mut changed = Vec::new();
        {
            let mut table = self.table.lock().expect("watch lock");
            // A tick can have used the old ELF while reload resolved the
            // same watch ID against a new image. Never publish it there.
            if !table.binding.ptr_eq(&Arc::downgrade(&bound)) {
                return;
            }
            for outcome in outcomes {
                match outcome {
                    TickOutcome::StaticPlace(id, rendered) => {
                        if let Some(watch) = table.entries.get_mut(&id) {
                            let is_changed = watch.value != rendered.value
                                || watch.raw_hex != rendered.raw_hex
                                || watch.error != rendered.error;
                            if is_changed {
                                watch.value = rendered.value;
                                watch.raw_hex = rendered.raw_hex;
                                watch.scalar_kind = rendered.scalar_kind;
                                watch.size = rendered.size;
                                watch.error = rendered.error;
                                changed.push(watch.update_payload(id));
                            }
                        }
                    }
                    TickOutcome::DynamicExpr(id, eval, new_children) => {
                        let Some(watch) = table.entries.get_mut(&id) else {
                            continue;
                        };
                        let was_expanded = watch.expanded;
                        if was_expanded {
                            let err = eval.as_ref().err().cloned();
                            let new_place = match &eval {
                                Ok(EvaluatedTick::Place { place, .. }) => Some(*place),
                                _ => None,
                            };
                            if let Some(err) = err {
                                let had_err = watch.error.as_deref() == Some(err.as_str());
                                watch.clear_resolved(err.clone());
                                if !had_err {
                                    changed.push(watch.update_payload(id));
                                }
                                let child_ids: Vec<u32> = table
                                    .entries
                                    .iter()
                                    .filter(|(_, w)| w.parent == Some(id))
                                    .map(|(cid, _)| *cid)
                                    .collect();
                                for cid in child_ids {
                                    if let Some(child) = table.entries.get_mut(&cid) {
                                        let child_changed =
                                            child.error.as_deref() != Some(err.as_str());
                                        child.clear_resolved(err.clone());
                                        if child_changed {
                                            changed.push(child.update_payload(cid));
                                        }
                                    }
                                }
                            } else if let Some(place) = new_place {
                                let new_addr_str = format_hex_addr(place.addr);
                                let parent_changed = watch.address.as_deref()
                                    != Some(new_addr_str.as_str())
                                    || watch.error.is_some();
                                watch.place = Some(place);
                                watch.address = Some(new_addr_str);
                                watch.error = None;
                                if parent_changed {
                                    changed.push(watch.update_payload(id));
                                }
                                if let Some(children) = new_children {
                                    let child_ids: Vec<(u32, String)> = table
                                        .entries
                                        .iter()
                                        .filter(|(_, w)| w.parent == Some(id))
                                        .map(|(cid, w)| (*cid, w.name.clone()))
                                        .collect();
                                    for (cid, cname) in child_ids {
                                        if let Some((_, cplace)) =
                                            children.iter().find(|(n, _)| n == &cname)
                                        {
                                            let caddr = format_hex_addr(cplace.addr);
                                            let rendered =
                                                render_place_full(&bound, *cplace, &mut memory);
                                            if let Some(child) = table.entries.get_mut(&cid) {
                                                let c_changed = child.value != rendered.value
                                                    || child.raw_hex != rendered.raw_hex
                                                    || child.address.as_deref()
                                                        != Some(caddr.as_str())
                                                    || child.error != rendered.error;
                                                child.place = Some(*cplace);
                                                child.address = Some(caddr);
                                                child.bit_range = symbols::format_bit_range(cplace);
                                                child.size = rendered.size;
                                                child.value = rendered.value;
                                                child.raw_hex = rendered.raw_hex;
                                                child.scalar_kind = rendered.scalar_kind;
                                                child.error = rendered.error;
                                                if c_changed {
                                                    changed.push(child.update_payload(cid));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else if self.apply_eval(watch, eval) {
                            changed.push(watch.update_payload(id));
                        }
                    }
                }
            }
        }
        if !changed.is_empty() {
            let _ = self.updates.send(Arc::new(changed));
        }
    }
}

pub(crate) fn spawn_worker(sampler: &Arc<Sampler>) {
    let weak: Weak<Sampler> = Arc::downgrade(sampler);
    thread::Builder::new()
        .name("live-watch".to_owned())
        .spawn(move || {
            while let Some(sampler) = weak.upgrade() {
                sampler.watches.tick(&sampler);
                drop(sampler);
                thread::sleep(TICK);
            }
        })
        .expect("spawning the watch thread");
}
