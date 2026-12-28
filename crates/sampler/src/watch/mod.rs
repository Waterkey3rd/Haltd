//! Live Watch: expressions rendered as text on a background thread (§5.6.3).
//!
//! Only what the client has asked for is read. A collapsed struct is one entry
//! and its members exist only after `expand`.

mod eval_rpc;
pub use eval_rpc::format_hex_read;
mod render;
mod table;

use std::time::Instant;

use probe_api::actor::Priority;
use serde::Serialize;

use crate::codec::{joined, Scalar};
use crate::{ProbeMemory, Sampler};

use render::{children_of, eval_for_watch, is_dynamic_expr};
use table::{remove_descendants, Watch, DEFAULT_RATE_HZ, MAX_RATE_HZ};

pub(crate) use table::{spawn_worker, Watches};

#[derive(Clone, Debug)]
pub struct EvalReadRequest {
    pub target: String,
    pub count: usize,
    pub width: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchValue {
    pub id: u32,
    pub value: String,
    pub raw_hex: Option<String>,
    pub address: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchInfo {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub expr: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub expandable: bool,
    pub writable: bool,
    pub rate_hz: u32,
    pub value: String,
    pub error: Option<String>,
    /// Whether `expr` is a real expression that can go on the Timeline.
    pub plottable: bool,
    pub address: Option<String>,
    pub bit_range: Option<String>,
    pub size: Option<u32>,
    pub raw_hex: Option<String>,
    pub scalar_kind: Option<&'static str>,
}

fn check_rate(rate: u32) -> Result<u32, String> {
    if rate <= MAX_RATE_HZ {
        Ok(rate)
    } else {
        Err(format!("the refresh rate must be 0 to {MAX_RATE_HZ} Hz"))
    }
}

/// The expression for a member, so that it can be plotted or watched by itself.
fn member_path(parent: &str, member: &str) -> String {
    if member == "*" {
        format!("(*{parent})")
    } else {
        joined(parent, member)
    }
}

impl Sampler {
    /// Add a watch. It is kept even if it does not resolve yet, so that a
    /// variable can come back after a rebuild.
    pub fn watch_add(&self, expression: &str, rate_hz: Option<u32>) -> Result<WatchInfo, String> {
        let bound = self.bound();
        let default_rate = bound
            .as_ref()
            .map_or(DEFAULT_RATE_HZ, |b| b.binding.config.watch_rate_hz);
        let rate_hz = check_rate(rate_hz.unwrap_or(default_rate))?;
        let parsed = symbols::parse(expression).map_err(|e| e.to_string())?;
        let dynamic = is_dynamic_expr(&parsed);
        let mut watch = Watch {
            parent: None,
            name: expression.to_owned(),
            expr: expression.to_owned(),
            rate_hz,
            place: None,
            dynamic,
            type_name: String::new(),
            expandable: false,
            writable: false,
            error: Some("no target is connected".to_owned()),
            value: String::new(),
            address: None,
            bit_range: None,
            size: None,
            raw_hex: None,
            scalar_kind: None,
            next_due: Instant::now(),
            expanded: false,
        };
        if let Some(bound) = &bound {
            let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
            let eval = eval_for_watch(bound, expression, &mut memory, true);
            self.watches.apply_eval(&mut watch, eval);
        }
        let mut table = self.watches.table.lock().expect("watch lock");
        let id = table.next_id;
        table.next_id += 1;
        let info = watch.info(id);
        table.entries.insert(id, watch);
        Ok(info)
    }

    /// Replace the expression of a root watch in place, keeping its ID and refresh rate.
    pub fn watch_modify(&self, id: u32, expression: &str) -> Result<WatchInfo, String> {
        let parsed = symbols::parse(expression).map_err(|e| e.to_string())?;
        let dynamic = is_dynamic_expr(&parsed);
        let bound = self.bound();
        let mut table = self.watches.table.lock().expect("watch lock");
        let is_root = table
            .entries
            .get(&id)
            .ok_or_else(|| format!("no watch {id}"))?
            .parent
            .is_none();
        if !is_root {
            return Err("only root watches can be edited".to_owned());
        }
        remove_descendants(&mut table, id);
        let watch = table.entries.get_mut(&id).expect("checked above");
        watch.name = expression.to_owned();
        watch.expr = expression.to_owned();
        watch.dynamic = dynamic;
        watch.expanded = false;
        watch.next_due = Instant::now();
        if let Some(bound) = &bound {
            let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
            let eval = eval_for_watch(bound, expression, &mut memory, true);
            self.watches.apply_eval(watch, eval);
        } else {
            watch.clear_resolved("no target is connected".to_owned());
        }
        Ok(watch.info(id))
    }

    pub fn watch_remove(&self, id: u32) -> Result<(), String> {
        let mut table = self.watches.table.lock().expect("watch lock");
        if table.entries.remove(&id).is_none() {
            return Err(format!("no watch {id}"));
        }
        remove_descendants(&mut table, id);
        Ok(())
    }

    /// Forget an entry's members and go back to summarizing the whole object.
    pub fn watch_collapse(&self, id: u32) -> Result<(), String> {
        let mut table = self.watches.table.lock().expect("watch lock");
        remove_descendants(&mut table, id);
        let watch = table
            .entries
            .get_mut(&id)
            .ok_or_else(|| format!("no watch {id}"))?;
        watch.expanded = false;
        watch.next_due = Instant::now();
        Ok(())
    }

    pub fn watch_list(&self) -> Vec<WatchInfo> {
        let table = self.watches.table.lock().expect("watch lock");
        table
            .entries
            .iter()
            .map(|(id, watch)| watch.info(*id))
            .collect()
    }

    /// Set the refresh rate of an entry and of whatever is open beneath it.
    pub fn watch_set_rate(&self, id: u32, rate_hz: u32) -> Result<(), String> {
        let rate_hz = check_rate(rate_hz)?;
        let mut table = self.watches.table.lock().expect("watch lock");
        if !table.entries.contains_key(&id) {
            return Err(format!("no watch {id}"));
        }
        let mut pending = vec![id];
        while let Some(current) = pending.pop() {
            pending.extend(
                table
                    .entries
                    .iter()
                    .filter(|(_, watch)| watch.parent == Some(current))
                    .map(|(child, _)| *child),
            );
            if let Some(watch) = table.entries.get_mut(&current) {
                watch.rate_hz = rate_hz;
                watch.next_due = Instant::now();
            }
        }
        Ok(())
    }

    /// Create watches for the members of an entry, replacing any existing ones.
    pub fn watch_expand(&self, id: u32) -> Result<Vec<WatchInfo>, String> {
        let bound = self.bound().ok_or("no target is connected")?;
        let (place, rate_hz, expr) = {
            let mut table = self.watches.table.lock().expect("watch lock");
            let watch = table
                .entries
                .get(&id)
                .ok_or_else(|| format!("no watch {id}"))?;
            let details = (watch.place, watch.rate_hz, watch.expr.clone());
            remove_descendants(&mut table, id);
            if let Some(watch) = table.entries.get_mut(&id) {
                watch.expanded = true;
            }
            details
        };
        let place = place.ok_or("this watch has not resolved")?;
        let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
        let children = children_of(&bound, place, &mut memory);
        let mut created = Vec::with_capacity(children.len());
        for (name, child_place) in children {
            let child_expr = member_path(&expr, &name);
            let dynamic = symbols::parse(&child_expr)
                .map(|parsed| is_dynamic_expr(&parsed))
                .unwrap_or(false);
            let mut watch = Watch {
                parent: Some(id),
                expr: child_expr,
                name,
                rate_hz,
                place: None,
                dynamic,
                type_name: String::new(),
                expandable: false,
                writable: false,
                error: None,
                value: String::new(),
                address: None,
                bit_range: None,
                size: None,
                raw_hex: None,
                scalar_kind: None,
                next_due: Instant::now(),
                expanded: false,
            };
            self.watches
                .fill_place(&mut watch, &bound, child_place, &mut memory);
            let mut table = self.watches.table.lock().expect("watch lock");
            let child = table.next_id;
            table.next_id += 1;
            created.push(watch.info(child));
            table.entries.insert(child, watch);
        }
        Ok(created)
    }

    pub fn watch_write(&self, id: u32, value: &str) -> Result<(), String> {
        let bound = self.bound().ok_or("no target is connected")?;
        let place = self
            .watches
            .table
            .lock()
            .expect("watch lock")
            .entries
            .get(&id)
            .and_then(|watch| watch.place)
            .ok_or_else(|| format!("watch {id} has no location"))?;
        let scalar =
            Scalar::of(&bound.binding.db, &place).ok_or("only numeric values can be written")?;
        Self::write_scalar(&bound, place, scalar, value)?;
        // Show the new value without waiting for the next refresh.
        self.watches.table.lock().expect("watch lock").refresh_all = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn rates_run_from_off_to_twenty_hertz() {
        assert_eq!(check_rate(0), Ok(0));
        assert_eq!(check_rate(5), Ok(5));
        assert_eq!(check_rate(20), Ok(20));
        assert!(check_rate(21).is_err());
    }

    #[test]
    fn disconnected_watch_add_uses_valid_default_rate() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = Sampler::new(tsdb);
        let added = sampler.watch_add("g_counter", None).unwrap();
        assert_eq!(added.rate_hz, 5);
        assert!(added.error.is_some());
    }

    #[test]
    fn watch_modify_replaces_expression_in_place() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = Sampler::new(tsdb);
        let first = sampler.watch_add("g_a", Some(2)).unwrap();
        let modified = sampler.watch_modify(first.id, "g_b + 1").unwrap();
        assert_eq!(modified.id, first.id);
        assert_eq!(modified.expr, "g_b + 1");
        assert_eq!(modified.rate_hz, 2);
    }

    #[test]
    fn member_paths_read_like_expressions() {
        assert_eq!(member_path("a", "b"), "a.b");
        assert_eq!(member_path("a.b", "[3]"), "a.b[3]");
        assert_eq!(member_path("a", "<Base>"), "a");
        assert_eq!(member_path("p", "*"), "(*p)");
        assert!(symbols::parse(&member_path("(*p)", "x")).is_ok());
    }
}
