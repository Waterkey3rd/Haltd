//! Live Watch and Timeline sampling (DESIGN §5.6).
//!
//! A [`Sampler`] outlives any one probe connection. Watches and series are
//! remembered by expression and resolved again whenever a target is bound.

pub mod capture_plan;
pub mod codec;
mod disconnect;
pub mod planner;
mod poll;
mod stream;
#[cfg(test)]
mod tests;
mod timeline;
pub mod timesync;
mod types;
mod watch;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use haltd_catalog::PureVisualizers as Visualizers;
use probe_api::actor::{PeriodicId, Priority, QueueStats};
use probe_api::memory::BitFieldSpec;
use probe_api::{Probe, ProbeCapabilities, SampleCaps};
use serde_json::json;
use symbols::{Place, SymbolDb};
use tokio::sync::broadcast;
use tsdb::{EventKind, Series, Tsdb};

use codec::{resolve_leaves, Leaf, Scalar};

pub use types::{
    BatchSignal, BindListener, Binding, Mode, Rate, RttAuto, SamplingConfig, SeriesStatus,
};
pub(crate) use types::{Bound, Counters, ProbeMemory};
pub use watch::{format_hex_read, EvalReadRequest, WatchInfo, WatchValue};

/// Slower than this, a hardware stream gap looks like the target having halted.
const MIN_RATE_HZ: u32 = 20;
/// Polling shares the debug port, so cap host-side poll frequency below hardware streams.
const MAX_POLL_HZ: u32 = 100;

#[derive(Clone)]
pub(crate) struct SeriesDef {
    series: Arc<Series>,
    root: String,
    leaf_name: String,
    mode: Mode,
    priority: i32,
    order: u64,
    /// None while its expression does not resolve.
    resolved: Option<Leaf>,
    actual: &'static str,
    error: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct State {
    transitioning: bool,
    bound: Option<Arc<Bound>>,
    bind_generation: u64,
    disconnect_fired: Option<Arc<AtomicBool>>,
    recovery_ready: bool,
    last_workspace: Option<PathBuf>,
    defs: Vec<SeriesDef>,
    next_order: u64,
    hss_task: Option<PeriodicId>,
    reader: Option<Arc<Mutex<stream::StreamReader>>>,
    poll_task: Option<PeriodicId>,
    hss_running: bool,
    probe_caps: ProbeCapabilities,
    sample_caps: Option<SampleCaps>,
    planned_rates: (f64, f64),
    /// Chosen in the Timeline, in Hz, with zero meaning off. Outlives any one
    /// target connection.
    chosen_rate: Option<u32>,
}

impl State {
    fn is_off(&self) -> bool {
        self.chosen_rate == Some(0)
    }

    fn effective(&self, mut config: SamplingConfig) -> SamplingConfig {
        if let Some(hz) = self.chosen_rate.filter(|hz| *hz > 0) {
            config.hss_period_us = 1_000_000 / hz;
        }
        config
    }

    fn max_rate_hz(&self) -> u32 {
        if let Some(caps) = self.sample_caps {
            caps.max_freq_hz.max(1)
        } else if self.bound.is_some() {
            self.probe_caps.max_sample_rate_hz.clamp(1, MAX_POLL_HZ)
        } else {
            1000
        }
    }

    fn min_rate_hz(&self) -> u32 {
        let max = self.max_rate_hz();
        self.sample_caps
            .map_or(MIN_RATE_HZ, |caps| caps.min_freq_hz.max(1))
            .min(max)
    }

    fn max_poll_hz(&self) -> u32 {
        if self.bound.is_some() {
            self.probe_caps.max_sample_rate_hz.clamp(1, MAX_POLL_HZ)
        } else {
            MAX_POLL_HZ
        }
    }
}

pub struct Sampler {
    tsdb: Arc<Tsdb>,
    state: Mutex<State>,
    counters: Arc<Counters>,
    pub(crate) watches: watch::Watches,
    listeners: Mutex<Vec<Arc<dyn BindListener>>>,
}

impl Sampler {
    pub fn new(tsdb: Arc<Tsdb>) -> Arc<Self> {
        let sampler = Arc::new(Self {
            tsdb,
            state: Mutex::new(State::default()),
            counters: Arc::new(Counters::default()),
            watches: watch::Watches::new(),
            listeners: Mutex::new(Vec::new()),
        });
        watch::spawn_worker(&sampler);
        sampler
    }

    pub fn add_listener(&self, listener: Arc<dyn BindListener>) {
        self.listeners.lock().expect("listener lock").push(listener);
    }

    fn listeners(&self) -> Vec<Arc<dyn BindListener>> {
        self.listeners.lock().expect("listener lock").clone()
    }

    pub fn tsdb(&self) -> &Arc<Tsdb> {
        &self.tsdb
    }

    pub fn subscribe_watches(&self) -> broadcast::Receiver<Arc<Vec<WatchValue>>> {
        self.watches.updates.subscribe()
    }

    pub(crate) fn bound(&self) -> Option<Arc<Bound>> {
        let state = self.state.lock().expect("sampler lock");
        if state.transitioning {
            None
        } else {
            state.bound.clone()
        }
    }

    /// Preview drain/rebind may wait on the actor. Keep the old state readable
    /// to observers and the disconnect listener, not locked behind that I/O.
    /// A loss during either half invalidates the pending publication.
    fn transition<T>(
        &self,
        strict: bool,
        update: impl FnOnce(&mut State) -> probe_api::Result<T>,
    ) -> probe_api::Result<T> {
        let mut current = self.state.lock().expect("sampler lock");
        if current.transitioning {
            return Err(probe_api::ProbeError::ProbeBusy {
                detail: "sampler binding in progress".into(),
            });
        }
        if !strict {
            return update(&mut current);
        }
        let generation = current.bind_generation;
        let mut pending = current.clone();
        current.transitioning = true;
        drop(current);
        let result = update(&mut pending);
        let mut current = self.state.lock().expect("sampler lock");
        current.transitioning = false;
        let value = result?;
        let lost = |s: &State| {
            s.disconnect_fired
                .as_ref()
                .is_some_and(|f| f.load(Ordering::SeqCst))
        };
        if current.bind_generation != generation || lost(&current) || lost(&pending) {
            return Err(probe_api::ProbeError::NotConnected);
        }
        *current = pending;
        Ok(value)
    }

    /// Attach to a target and resolve every remembered expression against it.
    pub fn bind(self: &Arc<Self>, binding: Binding) {
        if let Err(error) = self.bind_inner(binding, false) {
            tracing::warn!("cannot replace active sampler: {error}");
        }
    }

    /// Reload requires positive acknowledgement from the actor and binding.
    pub fn try_bind(self: &Arc<Self>, binding: Binding) -> probe_api::Result<()> {
        self.bind_inner(binding, true)
    }

    fn bind_inner(self: &Arc<Self>, binding: Binding, strict: bool) -> probe_api::Result<()> {
        let binding_copy = binding.clone();
        let bound = Arc::new(Bound {
            rules: Mutex::new(Visualizers::load_with_files(&binding.visualizer_files).ok()),
            binding,
        });
        let probe_caps =
            self.transition(strict, |state| self.prepare_binding(state, &bound, strict))?;
        self.watches.rebind(self, &bound, strict)?;
        for listener in self.listeners() {
            listener.bound(&binding_copy, &probe_caps);
        }
        if strict && !self.bound().is_some_and(|b| Arc::ptr_eq(&b, &bound)) {
            return Err(probe_api::ProbeError::NotConnected);
        }
        Ok(())
    }

    fn prepare_binding(
        self: &Arc<Self>,
        state: &mut State,
        bound: &Arc<Bound>,
        strict: bool,
    ) -> probe_api::Result<ProbeCapabilities> {
        self.stop_tasks(state)?;
        state.bind_generation = state.bind_generation.wrapping_add(1);
        state.recovery_ready = false;
        state.disconnect_fired = Some(Arc::new(AtomicBool::new(false)));
        if let Some(workspace) = &bound.binding.workspace {
            state.last_workspace = Some(workspace.clone());
        }
        let handle = bound.binding.handle.clone();
        let caps = handle.call_blocking(Priority::P0, |probe: &mut dyn Probe| {
            let probe_caps = probe.capabilities();
            let sample_caps = probe
                .hardware_sampler()
                .map(|hw| hw.sample_caps())
                .transpose();
            (probe_caps, sample_caps)
        });
        let (probe_caps, sample_caps) = match caps {
            Ok((probe, sample)) if strict => (probe, sample?),
            Ok((probe, sample)) => (probe, sample.unwrap_or_default()),
            Err(e) if strict => return Err(e),
            Err(_) => Default::default(),
        };
        state.probe_caps = probe_caps.clone();
        state.sample_caps = sample_caps;
        state.bound = Some(Arc::clone(bound));
        let mut memory = ProbeMemory::with_priority(handle, Priority::P3);
        let rules = bound.rules.lock().expect("rules lock");
        let db = bound.binding.db.clone();

        // Series sharing a root are resolved together, in a single walk.
        let roots: Vec<String> = {
            let mut roots: Vec<String> = state.defs.iter().map(|d| d.root.clone()).collect();
            roots.sort();
            roots.dedup();
            roots
        };
        let mut expanded_defs: Vec<SeriesDef> = Vec::new();
        let mut remove_ids: Vec<u32> = Vec::new();
        for root in roots {
            let leaves = resolve_leaves(&db, rules.as_ref(), &root, &mut memory);
            if strict {
                memory.check_transport()?;
            }
            for def in state.defs.iter_mut().filter(|d| d.root == root) {
                match &leaves {
                    Ok(leaves) => match leaves.iter().find(|leaf| leaf.name == def.leaf_name) {
                        Some(leaf) => {
                            def.resolved = Some(leaf.clone());
                            def.error = None;
                        }
                        None if def.resolved.is_none()
                            && def.leaf_name == def.root
                            && !leaves.is_empty() =>
                        {
                            let meta = def.series.meta();
                            remove_ids.push(meta.id);
                            for leaf in leaves {
                                let series = self.tsdb.create_series(
                                    leaf.name.clone(),
                                    meta.group.clone(),
                                    meta.color.clone(),
                                );
                                expanded_defs.push(SeriesDef {
                                    series,
                                    root: root.clone(),
                                    leaf_name: leaf.name.clone(),
                                    mode: def.mode,
                                    priority: def.priority,
                                    order: def.order,
                                    resolved: Some(leaf.clone()),
                                    actual: "none",
                                    error: None,
                                });
                            }
                        }
                        None => {
                            def.resolved = None;
                            def.error = Some(format!("{} no longer exists", def.leaf_name));
                        }
                    },
                    Err(error) => {
                        def.resolved = None;
                        def.error = Some(error.clone());
                    }
                }
            }
        }
        if !remove_ids.is_empty() {
            state.defs.retain(|d| !remove_ids.contains(&d.series.id()));
            for id in remove_ids {
                self.tsdb.remove_series(id);
            }
            for def in expanded_defs {
                if !state
                    .defs
                    .iter()
                    .any(|d| d.root == def.root && d.leaf_name == def.leaf_name)
                {
                    state.defs.push(def);
                } else {
                    self.tsdb.remove_series(def.series.id());
                }
            }
        }
        drop(rules);
        if let Err(error) = self.try_replan(state, strict) {
            if strict {
                return Err(error);
            }
            tracing::warn!("cannot replan sampling: {error}");
        }
        if strict {
            // A retirement sent while START was waiting must win over its ACK.
            bound.binding.handle.call_blocking(Priority::P0, |_| ())?;
        }
        Ok(probe_caps)
    }

    /// Reload built-in rules, workspace `.haltd/` rules, and optional extra rule files
    /// without disrupting active sampling or watches. Returns count of loaded user rule files.
    pub fn reload_visualizers(
        &self,
        base_files: Option<&[PathBuf]>,
        extra_files: &[PathBuf],
    ) -> Result<usize, String> {
        let bound = self.bound().ok_or("no target is connected")?;
        let mut rules = Visualizers::with_builtin();
        let base_files: Vec<PathBuf> = match base_files {
            Some(files) => files.to_vec(),
            None => bound.binding.visualizer_files.clone(),
        };
        let mut loaded = 0usize;
        for file in base_files {
            match rules.load_rules_file(&file) {
                Ok(_) => loaded += 1,
                Err(error) => tracing::warn!("cannot load {}: {error}", file.display()),
            }
        }
        for file in extra_files {
            rules
                .load_rules_file(file)
                .map_err(|e| format!("cannot load {}: {e}", file.display()))?;
            loaded += 1;
        }
        *bound.rules.lock().expect("rules lock") = Some(rules);
        self.watches.refresh_on_stop();
        Ok(loaded)
    }

    /// Stop sampling before the target goes away or is reprogrammed.
    pub fn unbind(&self) {
        if let Err(error) = self.try_unbind() {
            tracing::warn!("cannot stop sampling: {error}");
        }
    }

    /// Programming requires a confirmed stop, not just cancellation of polling.
    /// Keep the reader and binding on failure so a retry must drain again.
    pub fn try_unbind(&self) -> probe_api::Result<()> {
        self.unbind_inner(false)
    }

    /// Drain a preview reload without blocking the loss notification path.
    pub fn drain_for_reload(&self) -> probe_api::Result<()> {
        self.unbind_inner(true)
    }

    fn unbind_inner(&self, strict: bool) -> probe_api::Result<()> {
        self.transition(strict, |state| {
            self.stop_tasks(state)?;
            state.bind_generation = state.bind_generation.wrapping_add(1);
            state.disconnect_fired = None;
            state.recovery_ready = false;
            state.sample_caps = None;
            state.probe_caps = ProbeCapabilities::default();
            state.bound = None;
            Ok(())
        })?;
        for listener in self.listeners() {
            listener.unbound();
        }
        Ok(())
    }

    pub(crate) fn handle_probe_disconnected(&self, generation: u64, reason: String) {
        {
            let mut state = self.state.lock().expect("sampler lock");
            if state.bind_generation != generation {
                return;
            }
            let Some(bound) = state.bound.clone() else {
                return;
            };
            let handle = &bound.binding.handle;
            if let Some(task) = state.hss_task.take() {
                let _ = handle.cancel(task);
            }
            if let Some(task) = state.poll_task.take() {
                let _ = handle.cancel(task);
            }
            state.hss_running = false;
            state.reader = None;
            state.sample_caps = None;
            state.probe_caps = ProbeCapabilities::default();
            state.bound = None;
            state.bind_generation = state.bind_generation.wrapping_add(1);
            state.disconnect_fired = None;
        }
        for listener in self.listeners() {
            listener.disconnected(&reason);
        }
        let mut state = self.state.lock().expect("sampler lock");
        if state.bind_generation == generation.wrapping_add(1) && state.bound.is_none() {
            state.recovery_ready = true;
        }
    }

    /// Loss may be detected by the control poll before a sampling task.
    pub fn transport_lost(&self, reason: String) {
        let generation = {
            let state = self.state.lock().expect("sampler lock");
            let Some(flag) = &state.disconnect_fired else {
                return;
            };
            if flag.swap(true, Ordering::SeqCst) {
                return;
            }
            state.bind_generation
        };
        self.tsdb
            .push_event(tsdb::EventKind::Disconnected, json!({"reason":reason}));
        self.handle_probe_disconnected(generation, reason);
    }

    pub fn take_recovery(&self) -> bool {
        std::mem::take(&mut self.state.lock().expect("sampler lock").recovery_ready)
    }

    /// Keep the disconnected data in the sealed recording, not the new trace.
    pub fn bind_recovered(self: &Arc<Self>, binding: Binding) {
        {
            let mut state = self.state.lock().expect("sampler lock");
            for def in &mut state.defs {
                let meta = def.series.meta();
                self.tsdb.remove_series(meta.id);
                def.series = self.tsdb.create_series(meta.name, meta.group, meta.color);
            }
        }
        self.bind(binding);
    }

    fn stop_tasks(&self, state: &mut State) -> probe_api::Result<()> {
        let Some(bound) = state.bound.clone() else {
            state.hss_task = None;
            state.poll_task = None;
            state.hss_running = false;
            return Ok(());
        };
        let handle = &bound.binding.handle;
        if let Some(task) = state.hss_task.take() {
            handle.cancel(task)?;
        }
        if let Some(task) = state.poll_task.take() {
            handle.cancel(task)?;
        }
        if state.hss_running {
            let reader = state.reader.clone();
            handle.call_blocking(Priority::P0, move |probe: &mut dyn Probe| {
                if let Some(reader) = reader {
                    return reader
                        .lock()
                        .expect("stream reader")
                        .read(probe, true)
                        .map(|_| ());
                }
                probe
                    .hardware_sampler()
                    .ok_or(probe_api::ProbeError::NotConnected)?
                    .stop_sampling()
            })??;
            state.reader = None;
            state.hss_running = false;
        }
        Ok(())
    }

    pub fn workspace(&self) -> Option<PathBuf> {
        let state = self.state.lock().expect("sampler lock");
        state
            .bound
            .as_ref()
            .and_then(|bound| bound.binding.workspace.clone())
            .or_else(|| state.last_workspace.clone())
    }

    pub fn bound_symbols(&self) -> Option<(PathBuf, Arc<SymbolDb>, Option<PathBuf>)> {
        let bound = self.bound()?;
        Some((
            bound.binding.elf.clone(),
            bound.binding.db.clone(),
            bound.binding.workspace.clone(),
        ))
    }

    pub fn complete_globals(&self, query: &str, limit: usize) -> Vec<symbols::GlobalCompletion> {
        let Some(bound) = self.bound() else {
            return Vec::new();
        };
        bound.binding.db.complete_globals(query, limit)
    }

    pub fn resolve_candidates(&self, candidates: &[String]) -> Option<symbols::ResolvedSymbolExpr> {
        let bound = self.bound()?;
        Some(bound.binding.db.resolve_candidates(candidates))
    }

    pub fn status_json(&self) -> serde_json::Value {
        let state = self.state.lock().expect("sampler lock");
        match &state.bound {
            None => json!({"connected": false}),
            Some(bound) => json!({
                "connected": true,
                "device": bound.binding.device,
                "elf": bound.binding.elf,
                "speedKhz": bound.binding.speed_khz,
                "probe": bound.binding.probe,
                "capabilities": state.probe_caps,
                "hss": state.sample_caps.map(|caps| json!({
                    "kind": caps.kind,
                    "maxBlocks": caps.max_blocks,
                    "maxFreqHz": caps.max_freq_hz,
                })),
                "hssRunning": state.hss_running,
            }),
        }
    }

    pub fn stats_json(&self) -> serde_json::Value {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let counters = &self.counters;
        let mut stats = json!({
            "hss": {
                "records": load(&counters.hss_records),
                "lost": load(&counters.hss_lost),
                "skipped": load(&counters.skipped),
                "missing": load(&counters.missing),
                "failedValues": load(&counters.failed_values),
                "backlogBytes": load(&counters.backlog),
                "ringBytes": load(&counters.ring_bytes),
                "bytes": load(&counters.hss_bytes),
                "errors": load(&counters.hss_errors),
                "halts": load(&counters.hss_halts),
            },
            "poll": {
                "cycles": load(&counters.poll_cycles),
                "errors": load(&counters.poll_errors),
            },
        });
        if let Some(bound) = self.bound() {
            let names = ["P0", "P1", "P2", "P3", "P4"];
            let queues: Vec<serde_json::Value> = bound
                .binding
                .handle
                .stats()
                .iter()
                .zip(names)
                .map(|(queue, name): (&QueueStats, _)| {
                    json!({
                        "queue": name,
                        "executed": queue.executed,
                        "overruns": queue.overruns,
                        "maxDepth": queue.max_depth,
                        "p99Us": queue.run_time.p99_us,
                    })
                })
                .collect();
            stats["queues"] = json!(queues);
        }
        stats
    }

    /// Extended diagnostics statistics including underlying probe call histograms.
    /// Blocks on the probe actor queue, so must not run directly inside an async executor.
    pub fn stats_full_json(&self) -> serde_json::Value {
        let mut stats = self.stats_json();
        if let Some(bound) = self.bound() {
            let calls = bound
                .binding
                .handle
                .call_blocking(Priority::P4, |probe: &mut dyn Probe| probe.call_stats());
            if let Ok(calls) = calls {
                stats["calls"] = json!(calls.calls);
            }
        }
        stats
    }

    /// Write a scalar to the target.
    pub(crate) fn write_scalar(
        bound: &Bound,
        place: Place,
        scalar: Scalar,
        text: &str,
    ) -> Result<(), String> {
        let encoded = bound.binding.db.encode_place_value(&place, text)?;
        let bits = scalar.bits.map(|b| BitFieldSpec {
            bit_offset: b.bit_offset,
            bit_size: b.bit_size,
        });
        probe_api::memory::write_bits(
            &bound.binding.handle,
            place.addr,
            scalar.size as usize,
            bits,
            encoded,
        )
        .map_err(|error| error.to_string())
    }

    pub fn note_event(&self, kind: EventKind, detail: serde_json::Value) {
        self.tsdb.push_event(kind, detail);
        if matches!(kind, EventKind::Halted) {
            self.watches.refresh_on_stop();
        }
    }

    /// The target has stopped, however briefly: show watches at their new values.
    pub fn note_stopped(&self) {
        self.watches.refresh_on_stop();
    }
}
