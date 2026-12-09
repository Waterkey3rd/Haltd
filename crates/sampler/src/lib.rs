//! Live Watch and Timeline sampling (DESIGN §5.6).
//!
//! A [`Sampler`] outlives any one probe connection. Watches and series are
//! remembered by expression and resolved again whenever a target is bound.

pub mod codec;
mod disconnect;
pub mod planner;
mod poll;
mod stream;
pub mod timesync;
mod watch;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use probe_api::actor::{PeriodicId, Priority, ProbeHandle, QueueStats};
use probe_api::memory::{BitFieldSpec, CachedMemory};
use probe_api::{
    HardwareSampler, Probe, ProbeCapabilities, ProbeError, ProbeInfo, SampleCaps, SampleSourceKind,
};
use serde::Serialize;
use serde_json::json;
use symbols::{MemoryReader, Place, SymbolDb};
use tokio::sync::broadcast;
use tsdb::{EventKind, Series, Tsdb};
use visualizer::Visualizers;

use codec::{resolve_leaves, Leaf, Scalar};
use disconnect::DisconnectTracker;
use planner::{plan_poll, plan_stream, PollRange, Signal};
use poll::{PollGroup, PollReader, PollTarget};
use stream::{StreamReader, StreamTarget};
use timesync::ProbeClock;

pub use watch::{EvalReadRequest, WatchInfo, WatchValue};

/// Background cached memory reader implementing [`symbols::MemoryReader`].
pub(crate) struct ProbeMemory(CachedMemory);

impl ProbeMemory {
    pub(crate) fn with_priority(handle: ProbeHandle, priority: Priority) -> Self {
        Self(CachedMemory::with_priority(handle, priority))
    }
}

impl MemoryReader for ProbeMemory {
    fn read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        self.0.read(addr, buf).map_err(|error| error.to_string())
    }
}

/// Slower than this, a hardware stream gap looks like the target having halted.
const MIN_RATE_HZ: u32 = 20;
/// Polling shares the debug port, so cap host-side poll frequency below hardware streams.
const MAX_POLL_HZ: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Auto,
    Hss,
    Poll,
}

impl Mode {
    pub fn parse(text: Option<&str>) -> Result<Self, String> {
        match text.unwrap_or("auto") {
            "auto" => Ok(Mode::Auto),
            "hss" | "hw" | "probe-timed" => Ok(Mode::Hss),
            "poll" => Ok(Mode::Poll),
            other => Err(format!("unknown sampling mode {other:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SamplingConfig {
    pub hss_period_us: u32,
    pub watch_rate_hz: u32,
}

impl Default for SamplingConfig {
    fn default() -> Self {
        Self {
            hss_period_us: 1000,
            watch_rate_hz: 5,
        }
    }
}

/// Automatic decoding / Timeline behavior for unconfigured RTT channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RttAuto {
    pub decode: bool,
    pub timeline: bool,
}

impl Default for RttAuto {
    fn default() -> Self {
        Self {
            decode: true,
            timeline: true,
        }
    }
}

/// Everything needed to sample a connected target.
#[derive(Clone)]
pub struct Binding {
    pub handle: ProbeHandle,
    pub db: Arc<SymbolDb>,
    pub device: String,
    pub elf: PathBuf,
    pub speed_khz: u32,
    pub probe: ProbeInfo,
    /// `(start, end, is_ram)`. Empty means the memory map is unknown.
    pub memory: Vec<(u32, u32, bool)>,
    pub visualizer_files: Vec<PathBuf>,
    pub config: SamplingConfig,
    pub rtt_config: Option<PathBuf>,
    pub rtt_auto: RttAuto,
    pub workspace: Option<PathBuf>,
}

/// Told when a target becomes available or goes away.
pub trait BindListener: Send + Sync {
    fn bound(self: Arc<Self>, binding: &Binding);
    fn unbound(self: Arc<Self>);
    /// Called when active sampling loses the probe connection unexpectedly.
    /// Defaults to `unbound()`.
    fn disconnected(self: Arc<Self>, _reason: &str) {
        self.unbound();
    }
}

impl Binding {
    fn region_of(&self, addr: u32, size: u32) -> Option<bool> {
        self.memory
            .iter()
            .find(|(start, end, _)| addr >= *start && addr + size <= *end)
            .map(|(_, _, is_ram)| *is_ram)
    }
}

pub(crate) struct Bound {
    pub binding: Binding,
    pub rules: Mutex<Option<Visualizers>>,
}

/// Actual state of one sampled value.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesStatus {
    pub series_id: u32,
    pub name: String,
    pub root: String,
    pub mode: Mode,
    pub actual_mode: &'static str,
    pub rate_hz: f64,
    pub error: Option<String>,
}

/// Signal definition used for batch preset application.
#[derive(Clone, Debug)]
pub struct BatchSignal {
    pub expr: String,
    pub mode: Mode,
    pub group: Option<String>,
    pub color: Option<String>,
    pub priority: i32,
}

struct SeriesDef {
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

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) hss_records: AtomicU64,
    pub(crate) hss_lost: AtomicU64,
    pub(crate) hss_bytes: AtomicU64,
    pub(crate) hss_errors: AtomicU64,
    pub(crate) hss_halts: AtomicU64,
    pub(crate) poll_errors: AtomicU64,
    pub(crate) poll_cycles: AtomicU64,
}

#[derive(Default)]
struct State {
    bound: Option<Arc<Bound>>,
    bind_generation: u64,
    disconnect_fired: Option<Arc<AtomicBool>>,
    last_workspace: Option<PathBuf>,
    defs: Vec<SeriesDef>,
    next_order: u64,
    hss_task: Option<PeriodicId>,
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

/// The sampling rate in force, zero when sampling is off.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rate {
    pub rate_hz: u32,
    pub max_hz: u32,
}

pub struct Sampler {
    tsdb: Arc<Tsdb>,
    state: Mutex<State>,
    counters: Arc<Counters>,
    pub(crate) watches: watch::Watches,
    listeners: Mutex<Vec<Arc<dyn BindListener>>>,
}

fn load_rules(files: &[PathBuf]) -> Option<Visualizers> {
    let rules = Visualizers::with_builtin().ok()?;
    for file in files {
        if let Err(error) = rules.load_file(file) {
            tracing::warn!("cannot load {}: {error}", file.display());
        }
    }
    Some(rules)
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
        self.state.lock().expect("sampler lock").bound.clone()
    }

    /// Attach to a target and resolve every remembered expression against it.
    pub fn bind(self: &Arc<Self>, binding: Binding) {
        let binding_copy = binding.clone();
        let bound = Arc::new(Bound {
            rules: Mutex::new(load_rules(&binding.visualizer_files)),
            binding,
        });
        let mut state = self.state.lock().expect("sampler lock");
        self.stop_tasks(&mut state);
        state.bind_generation = state.bind_generation.wrapping_add(1);
        state.disconnect_fired = Some(Arc::new(AtomicBool::new(false)));
        if let Some(workspace) = &bound.binding.workspace {
            state.last_workspace = Some(workspace.clone());
        }
        let handle = bound.binding.handle.clone();
        let (probe_caps, sample_caps) = handle
            .call_blocking(Priority::P0, |probe: &mut dyn Probe| {
                let probe_caps = probe.capabilities();
                let sample_caps = probe
                    .hardware_sampler()
                    .map(|hw| hw.sample_caps())
                    .transpose()
                    .ok()
                    .flatten();
                (probe_caps, sample_caps)
            })
            .unwrap_or_default();
        state.probe_caps = probe_caps;
        state.sample_caps = sample_caps;
        state.bound = Some(bound.clone());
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
        for root in roots {
            let leaves = resolve_leaves(&db, rules.as_ref(), &root, &mut memory);
            for def in state.defs.iter_mut().filter(|d| d.root == root) {
                match &leaves {
                    Ok(leaves) => match leaves.iter().find(|leaf| leaf.name == def.leaf_name) {
                        Some(leaf) => {
                            def.resolved = Some(leaf.clone());
                            def.error = None;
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
        drop(rules);
        self.replan(&mut state);
        drop(state);
        self.watches.rebind(self);
        for listener in self.listeners() {
            listener.bound(&binding_copy);
        }
    }

    /// Reload built-in rules, workspace `.haltd/` rules, and optional extra rule files
    /// without disrupting active sampling or watches. Returns count of loaded user rule files.
    pub fn reload_visualizers(
        &self,
        base_files: Option<&[PathBuf]>,
        extra_files: &[PathBuf],
    ) -> Result<usize, String> {
        let bound = self.bound().ok_or("no target is connected")?;
        let rules = Visualizers::with_builtin().map_err(|e| e.to_string())?;
        let base_files: Vec<PathBuf> = match base_files {
            Some(files) => files.to_vec(),
            None => bound.binding.visualizer_files.clone(),
        };
        let mut loaded = 0usize;
        for file in base_files {
            match rules.load_file(&file) {
                Ok(()) => loaded += 1,
                Err(error) => tracing::warn!("cannot load {}: {error}", file.display()),
            }
        }
        for file in extra_files {
            rules
                .load_file(file)
                .map_err(|e| format!("cannot load {}: {e}", file.display()))?;
            loaded += 1;
        }
        *bound.rules.lock().expect("rules lock") = Some(rules);
        self.watches.refresh_on_stop();
        Ok(loaded)
    }

    /// Stop sampling before the target goes away or is reprogrammed.
    pub fn unbind(&self) {
        for listener in self.listeners() {
            listener.unbound();
        }
        let mut state = self.state.lock().expect("sampler lock");
        state.bind_generation = state.bind_generation.wrapping_add(1);
        state.disconnect_fired = None;
        self.stop_tasks(&mut state);
        state.sample_caps = None;
        state.probe_caps = ProbeCapabilities::default();
        state.bound = None;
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
            state.sample_caps = None;
            state.probe_caps = ProbeCapabilities::default();
            state.bound = None;
            state.bind_generation = state.bind_generation.wrapping_add(1);
            state.disconnect_fired = None;
        }
        for listener in self.listeners() {
            listener.disconnected(&reason);
        }
    }

    fn stop_tasks(&self, state: &mut State) {
        let Some(bound) = state.bound.clone() else {
            state.hss_task = None;
            state.poll_task = None;
            state.hss_running = false;
            return;
        };
        let handle = &bound.binding.handle;
        if let Some(task) = state.hss_task.take() {
            let _ = handle.cancel(task);
        }
        if let Some(task) = state.poll_task.take() {
            let _ = handle.cancel(task);
        }
        if std::mem::take(&mut state.hss_running) {
            let stopped = handle.call_blocking(Priority::P0, |probe: &mut dyn Probe| {
                probe
                    .hardware_sampler()
                    .map_or(Ok(()), HardwareSampler::stop_sampling)
            });
            if !matches!(stopped, Ok(Ok(()))) {
                tracing::warn!("stopping hardware sampling failed");
            }
        }
    }

    fn signal_of(def: &SeriesDef, leaf: &Leaf) -> Signal {
        Signal {
            id: def.series.id(),
            addr: leaf.place.addr,
            size: leaf.scalar.size,
            priority: def.priority,
            order: def.order,
        }
    }

    /// Rebuild the sampling tasks for the current set of series.
    fn replan(self: &Arc<Self>, state: &mut State) {
        self.stop_tasks(state);
        let Some(bound) = state.bound.clone() else {
            return;
        };
        let binding = &bound.binding;
        if state.is_off() {
            for def in &mut state.defs {
                def.actual = "off";
            }
            state.planned_rates = (0.0, 0.0);
            self.tsdb
                .push_event(EventKind::SamplingChanged, json!({"off": true}));
            return;
        }
        let config = state.effective(binding.config);
        let generation = state.bind_generation;
        let fired = state
            .disconnect_fired
            .get_or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();

        // Which series may use which method.
        let mut hw_signals = Vec::new();
        let mut poll_ids = Vec::new();
        for def in &mut state.defs {
            def.actual = "none";
            let Some(leaf) = &def.resolved else { continue };
            def.error = None;
            let id = def.series.id();
            let region = binding.region_of(leaf.place.addr, leaf.scalar.size);
            if !binding.memory.is_empty() && region.is_none() {
                def.error = Some(format!(
                    "{:#010x} is not in known memory and may have read side effects",
                    leaf.place.addr
                ));
                continue;
            }
            let hw_allowed = state.sample_caps.is_some() && region != Some(false);
            match def.mode {
                Mode::Poll => poll_ids.push(id),
                Mode::Auto | Mode::Hss if hw_allowed => {
                    hw_signals.push(Self::signal_of(def, leaf));
                }
                Mode::Auto => poll_ids.push(id),
                Mode::Hss => {
                    def.error = Some(if state.sample_caps.is_none() {
                        "hardware sampling is not supported by this probe".to_owned()
                    } else {
                        "this address cannot use HSS".to_owned()
                    });
                }
            }
        }

        let mut hw_ids = Vec::new();
        if let (Some(caps), false) = (state.sample_caps, hw_signals.is_empty()) {
            let min_period = (1_000_000 / caps.max_freq_hz.max(1)).max(1);
            let period = config.hss_period_us.max(min_period);
            let effective_rate_hz = (1_000_000 / period.max(1)).max(1);
            let plan = plan_stream(&hw_signals, &caps, binding.speed_khz, effective_rate_hz);
            for id in &plan.demoted {
                let def = state
                    .defs
                    .iter_mut()
                    .find(|d| d.series.id() == *id)
                    .expect("planned signals come from the definitions");
                match def.mode {
                    Mode::Hss => def.error = Some("HSS capacity exceeded".to_owned()),
                    _ => poll_ids.push(*id),
                }
            }
            if !plan.blocks.is_empty() {
                let blocks = plan.blocks.clone();
                let started =
                    binding
                        .handle
                        .call_blocking(Priority::P0, move |probe: &mut dyn Probe| {
                            match probe.hardware_sampler() {
                                Some(hw) => hw.start_sampling(&blocks, period),
                                None => Err(ProbeError::Unsupported("hardware sampler".to_owned())),
                            }
                        });
                match started {
                    Ok(Ok(())) => {
                        state.hss_running = true;
                        let actual_mode = match caps.kind {
                            SampleSourceKind::JLinkHss => "hss",
                            SampleSourceKind::ProbeTimed => "probe-timed",
                        };
                        let track_loss = matches!(caps.kind, SampleSourceKind::JLinkHss);
                        let mut targets = Vec::with_capacity(plan.placements.len());
                        for (id, offset) in &plan.placements {
                            let def = state
                                .defs
                                .iter_mut()
                                .find(|d| d.series.id() == *id)
                                .expect("planned signals come from the definitions");
                            def.actual = actual_mode;
                            hw_ids.push(*id);
                            targets.push(StreamTarget {
                                series: def.series.clone(),
                                offset: *offset as usize,
                                scalar: def.resolved.as_ref().expect("planned").scalar,
                            });
                        }
                        let mut reader = StreamReader::new(
                            self.tsdb.clone(),
                            self.counters.clone(),
                            DisconnectTracker::new(
                                Arc::downgrade(self),
                                self.tsdb.clone(),
                                generation,
                                fired.clone(),
                            ),
                            ProbeClock::for_stream(period, caps.clock_tick_ns, track_loss),
                            caps.delivery_latency_ns,
                            plan.payload_size(),
                            targets,
                        );
                        state.planned_rates.0 = 1e6 / f64::from(period);
                        state.hss_task = binding
                            .handle
                            .periodic(Priority::P1, caps.read_interval, move |probe| {
                                reader.tick(probe)
                            })
                            .ok();
                    }
                    other => {
                        tracing::warn!(
                            "hardware sampling did not start ({other:?}); polling instead"
                        );
                        poll_ids.extend(plan.placements.iter().map(|(id, _)| *id));
                    }
                }
            }
        }

        let poll_signals: Vec<Signal> = state
            .defs
            .iter()
            .filter(|d| poll_ids.contains(&d.series.id()))
            .filter_map(|d| d.resolved.as_ref().map(|leaf| Self::signal_of(d, leaf)))
            .collect();
        if !poll_signals.is_empty() {
            let ranges = plan_poll(&poll_signals);
            let groups = self.poll_groups(state, &ranges);
            for def in &mut state.defs {
                if poll_ids.contains(&def.series.id()) {
                    def.actual = "poll";
                }
            }
            let mut reader = PollReader {
                tsdb: self.tsdb.clone(),
                counters: self.counters.clone(),
                disconnect: DisconnectTracker::new(
                    Arc::downgrade(self),
                    self.tsdb.clone(),
                    generation,
                    fired,
                ),
                groups,
            };
            // Polled signals follow the chosen rate, capped to what polling supports.
            let rate = (1_000_000 / config.hss_period_us.max(1)).clamp(1, state.max_poll_hz());
            state.planned_rates.1 = f64::from(rate);
            state.poll_task = binding
                .handle
                .periodic(
                    Priority::P3,
                    Duration::from_secs_f64(1.0 / f64::from(rate)),
                    move |probe| reader.tick(probe),
                )
                .ok();
        }

        self.tsdb.push_event(
            EventKind::SamplingChanged,
            json!({"hss": hw_ids.len(), "poll": poll_ids.len()}),
        );
    }

    fn poll_groups(&self, state: &State, ranges: &[PollRange]) -> Vec<PollGroup> {
        ranges
            .iter()
            .map(|range| PollGroup {
                addr: range.addr,
                bytes: vec![0; range.len as usize],
                targets: range
                    .placements
                    .iter()
                    .filter_map(|(id, offset)| {
                        let def = state.defs.iter().find(|d| d.series.id() == *id)?;
                        Some(PollTarget {
                            series: def.series.clone(),
                            offset: *offset as usize,
                            scalar: def.resolved.as_ref()?.scalar,
                        })
                    })
                    .collect(),
            })
            .collect()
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

    fn status(state: &State, def: &SeriesDef) -> SeriesStatus {
        SeriesStatus {
            series_id: def.series.id(),
            name: def.series.meta().name,
            root: def.root.clone(),
            mode: def.mode,
            actual_mode: def.actual,
            rate_hz: match def.actual {
                "hss" | "probe-timed" => state.planned_rates.0,
                "poll" => state.planned_rates.1,
                _ => 0.0,
            },
            error: def.error.clone(),
        }
    }

    pub fn rate(&self) -> Rate {
        let state = self.state.lock().expect("sampler lock");
        let configured = state
            .bound
            .as_ref()
            .map_or_else(SamplingConfig::default, |bound| bound.binding.config);
        let max_hz = state.max_rate_hz();
        Rate {
            rate_hz: if state.is_off() {
                0
            } else {
                (1_000_000 / state.effective(configured).hss_period_us.max(1)).min(max_hz)
            },
            max_hz,
        }
    }

    /// Change the rate of everything sampled for the Timeline. Zero stops
    /// sampling, leaving the series in place for when it starts again.
    pub fn set_rate(self: &Arc<Self>, hz: u32) -> Result<Rate, String> {
        {
            let mut state = self.state.lock().expect("sampler lock");
            let min = state.min_rate_hz();
            let max = state.max_rate_hz();
            if hz != 0 && !(min..=max).contains(&hz) {
                return Err(format!("the rate must be off, or {min} to {max} Hz"));
            }
            state.chosen_rate = Some(hz);
            self.replan(&mut state);
        }
        Ok(self.rate())
    }

    /// Start sampling an expression. Aggregates become one series per scalar.
    pub fn timeline_add(
        self: &Arc<Self>,
        expression: &str,
        mode: Mode,
        group: Option<String>,
        color: Option<String>,
        priority: i32,
    ) -> Result<Vec<SeriesStatus>, String> {
        let mut state = self.state.lock().expect("sampler lock");
        let bound = state.bound.clone().ok_or("no target is connected")?;
        let leaves = {
            let mut memory = ProbeMemory::with_priority(bound.binding.handle.clone(), Priority::P3);
            let rules = bound.rules.lock().expect("rules lock");
            resolve_leaves(&bound.binding.db, rules.as_ref(), expression, &mut memory)?
        };
        let mut created = Vec::with_capacity(leaves.len());
        for leaf in leaves {
            if state
                .defs
                .iter()
                .any(|d| d.root == expression && d.leaf_name == leaf.name)
            {
                continue;
            }
            let series = self
                .tsdb
                .create_series(leaf.name.clone(), group.clone(), color.clone());
            created.push(series.id());
            let order = state.next_order;
            state.next_order += 1;
            state.defs.push(SeriesDef {
                series,
                root: expression.to_owned(),
                leaf_name: leaf.name.clone(),
                mode,
                priority,
                order,
                resolved: Some(leaf),
                actual: "none",
                error: None,
            });
        }
        self.replan(&mut state);
        Ok(state
            .defs
            .iter()
            .filter(|d| created.contains(&d.series.id()))
            .map(|def| Self::status(&state, def))
            .collect())
    }

    pub fn timeline_remove(self: &Arc<Self>, series_id: u32) -> Result<(), String> {
        let mut state = self.state.lock().expect("sampler lock");
        let before = state.defs.len();
        state.defs.retain(|d| d.series.id() != series_id);
        if state.defs.len() == before {
            return Err(format!("no series {series_id}"));
        }
        self.tsdb.remove_series(series_id);
        self.replan(&mut state);
        Ok(())
    }

    /// Remove every sampled expression in one pass with a single HSS replan.
    pub fn timeline_clear(self: &Arc<Self>) {
        let mut state = self.state.lock().expect("sampler lock");
        for def in state.defs.drain(..) {
            self.tsdb.remove_series(def.series.id());
        }
        self.replan(&mut state);
    }

    /// Apply a batch of Timeline signals (replacing or appending) and replan once.
    /// Individual unresolved expressions stay visible with an error instead of
    /// aborting the whole preset.
    pub fn timeline_apply_batch(
        self: &Arc<Self>,
        replace: bool,
        rate_hz: Option<u32>,
        items: &[BatchSignal],
    ) -> Result<Vec<SeriesStatus>, String> {
        let mut state = self.state.lock().expect("sampler lock");
        if let Some(hz) = rate_hz {
            let min = state.min_rate_hz();
            let max = state.max_rate_hz();
            if hz != 0 && !(min..=max).contains(&hz) {
                return Err(format!("the rate must be off, or {min} to {max} Hz"));
            }
            state.chosen_rate = Some(hz);
        }
        if replace {
            for def in state.defs.drain(..) {
                self.tsdb.remove_series(def.series.id());
            }
        }
        let bound = state.bound.clone();
        let mut memory = bound
            .as_ref()
            .map(|b| ProbeMemory::with_priority(b.binding.handle.clone(), Priority::P3));
        let mut created = Vec::new();
        for item in items {
            let resolved = match (&bound, memory.as_mut()) {
                (Some(b), Some(mem)) => {
                    let rules = b.rules.lock().expect("rules lock");
                    resolve_leaves(&b.binding.db, rules.as_ref(), &item.expr, mem)
                }
                _ => Err("no target is connected".to_owned()),
            };
            match resolved {
                Ok(leaves) => {
                    for leaf in leaves {
                        if state
                            .defs
                            .iter()
                            .any(|d| d.root == item.expr && d.leaf_name == leaf.name)
                        {
                            continue;
                        }
                        let series = self.tsdb.create_series(
                            leaf.name.clone(),
                            item.group.clone(),
                            item.color.clone(),
                        );
                        created.push(series.id());
                        let order = state.next_order;
                        state.next_order += 1;
                        state.defs.push(SeriesDef {
                            series,
                            root: item.expr.clone(),
                            leaf_name: leaf.name.clone(),
                            mode: item.mode,
                            priority: item.priority,
                            order,
                            resolved: Some(leaf),
                            actual: "none",
                            error: None,
                        });
                    }
                }
                Err(error) => {
                    if state
                        .defs
                        .iter()
                        .any(|d| d.root == item.expr && d.leaf_name == item.expr)
                    {
                        continue;
                    }
                    let series = self.tsdb.create_series(
                        item.expr.clone(),
                        item.group.clone(),
                        item.color.clone(),
                    );
                    created.push(series.id());
                    let order = state.next_order;
                    state.next_order += 1;
                    state.defs.push(SeriesDef {
                        series,
                        root: item.expr.clone(),
                        leaf_name: item.expr.clone(),
                        mode: item.mode,
                        priority: item.priority,
                        order,
                        resolved: None,
                        actual: "none",
                        error: Some(error),
                    });
                }
            }
        }
        self.replan(&mut state);
        Ok(state
            .defs
            .iter()
            .filter(|d| created.contains(&d.series.id()))
            .map(|def| Self::status(&state, def))
            .collect())
    }

    pub fn timeline_list(&self) -> Vec<SeriesStatus> {
        let state = self.state.lock().expect("sampler lock");
        state
            .defs
            .iter()
            .map(|def| Self::status(&state, def))
            .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_batch_handles_disconnected_signals_and_clear() {
        let tsdb = Arc::new(Tsdb::default());
        let sampler = Sampler::new(tsdb.clone());
        let added = sampler
            .timeline_apply_batch(
                true,
                Some(200),
                &[BatchSignal {
                    expr: "g_val".to_owned(),
                    mode: Mode::Hss,
                    group: Some("Motor".to_owned()),
                    color: Some("#4dabf7".to_owned()),
                    priority: 0,
                }],
            )
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].mode, Mode::Hss);
        assert_eq!(added[0].actual_mode, "none");
        assert!(added[0].error.is_some());
        assert_eq!(sampler.rate().rate_hz, 200);

        sampler.timeline_clear();
        assert!(sampler.timeline_list().is_empty());
        assert!(tsdb.list().is_empty());
    }

    fn minimal_arm_elf() -> Vec<u8> {
        let mut hdr = vec![0u8; 52];
        hdr[0..4].copy_from_slice(b"\x7fELF");
        hdr[4] = 1; // ELFCLASS32
        hdr[5] = 1; // ELFDATA2LSB
        hdr[6] = 1; // EV_CURRENT
        hdr[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        hdr[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
        hdr[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
        hdr[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
        hdr
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stats_json_does_not_block_inside_tokio_runtime() {
        let elf_path = std::env::temp_dir().join(format!(
            "haltd-sampler-stats-test-{}.elf",
            std::process::id()
        ));
        std::fs::write(&elf_path, minimal_arm_elf()).expect("write minimal ELF");
        let db = Arc::new(
            SymbolDb::load(
                &elf_path,
                &symbols::LoadOptions {
                    cache_dir: None,
                    no_cache: true,
                },
            )
            .expect("load minimal ELF"),
        );
        let _ = std::fs::remove_file(&elf_path);

        let actor = probe_api::actor::ProbeActor::spawn(Box::new(probe_mock::MockProbe::new()));
        let handle = actor.handle();
        let tsdb = Arc::new(Tsdb::default());
        let sampler = Sampler::new(tsdb);

        // Binding talks synchronously to the probe actor (just like DAP's dedicated thread).
        tokio::task::spawn_blocking({
            let sampler = sampler.clone();
            let handle = handle.clone();
            let elf_path = elf_path.clone();
            move || {
                let probe = handle
                    .call_blocking(Priority::P0, |p| p.info())
                    .expect("probe info");
                sampler.bind(Binding {
                    handle,
                    db,
                    device: "STM32F103C8".to_owned(),
                    elf: elf_path,
                    speed_khz: 4000,
                    probe,
                    memory: Vec::new(),
                    visualizer_files: Vec::new(),
                    config: SamplingConfig::default(),
                    rtt_config: None,
                    rtt_auto: RttAuto::default(),
                    workspace: None,
                });
            }
        })
        .await
        .expect("bind join");

        // `stats_json` must run cleanly inline inside a Tokio worker thread without blocking/panicking.
        let stats = tokio::spawn({
            let sampler = sampler.clone();
            async move { sampler.stats_json() }
        })
        .await
        .expect("tokio task join");
        assert!(stats["queues"].is_array());
        assert!(stats["calls"].is_null());

        let full = tokio::task::spawn_blocking({
            let sampler = sampler.clone();
            move || sampler.stats_full_json()
        })
        .await
        .expect("spawn_blocking join");
        assert!(full["calls"].is_object());

        tokio::task::spawn_blocking(move || {
            sampler.unbind();
            let _ = actor.shutdown();
        })
        .await
        .expect("unbind join");
    }

    fn compile_test_elf(tag: &str, c_source: &str) -> Option<(PathBuf, PathBuf, Arc<SymbolDb>)> {
        let dir = std::env::temp_dir().join(format!("haltd-sampler-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("fw.c");
        let elf = dir.join("fw.elf");
        std::fs::write(&src, c_source).unwrap();
        let compiled = std::process::Command::new("arm-none-eabi-gcc")
            .args([
                "-mcpu=cortex-m4",
                "-mthumb",
                "-O0",
                "-g",
                "-gdwarf-5",
                "-nostdlib",
                "-Wl,-e,entry",
                "-Wl,-Ttext=0x08000000",
                "-Wl,-Tdata=0x20000000",
            ])
            .arg(&src)
            .arg("-o")
            .arg(&elf)
            .status()
            .is_ok_and(|s| s.success());
        if !compiled {
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        }
        let db = Arc::new(
            SymbolDb::load(
                &elf,
                &symbols::LoadOptions {
                    cache_dir: None,
                    no_cache: true,
                },
            )
            .expect("load compiled ELF"),
        );
        Some((dir, elf, db))
    }

    #[test]
    fn probe_disconnect_emits_event_stops_tasks_notifies_listener_and_preserves_tsdb() {
        struct RecordingListener {
            disconnected: Mutex<Option<String>>,
        }
        impl BindListener for RecordingListener {
            fn bound(self: Arc<Self>, _binding: &Binding) {}
            fn unbound(self: Arc<Self>) {}
            fn disconnected(self: Arc<Self>, reason: &str) {
                *self.disconnected.lock().unwrap() = Some(reason.to_owned());
            }
        }

        let Some((dir, elf, db)) =
            compile_test_elf("disc", "int g_val = 42;\nvoid entry(void) {}\n")
        else {
            return;
        };

        let mut mock = probe_mock::MockProbe::new();
        mock.add_region(0x2000_0000, 42u32.to_le_bytes().to_vec());
        let inject_disconnect = mock.mock_disconnect_handle();
        let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
        let handle = actor.handle();
        let probe = handle
            .call_blocking(Priority::P0, |p| p.info())
            .expect("probe info");

        let tsdb = Arc::new(Tsdb::default());
        let sampler = Sampler::new(tsdb.clone());
        let listener = Arc::new(RecordingListener {
            disconnected: Mutex::new(None),
        });
        sampler.add_listener(listener.clone());
        sampler.bind(Binding {
            handle,
            db,
            device: "STM32F103C8".to_owned(),
            elf,
            speed_khz: 4000,
            probe,
            memory: vec![(0x2000_0000, 0x2000_1000, true)],
            visualizer_files: Vec::new(),
            config: SamplingConfig {
                hss_period_us: 10_000, // 100 Hz
                watch_rate_hz: 5,
            },
            rtt_config: None,
            rtt_auto: RttAuto::default(),
            workspace: None,
        });
        let added = sampler
            .timeline_add("g_val", Mode::Poll, None, None, 0)
            .expect("add g_val");
        let series_id = added[0].series_id;

        // Wait until at least one sample arrives in Tsdb.
        let started = std::time::Instant::now();
        while tsdb.get(series_id).map_or(0, |s| s.total()) < 2
            && started.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        let samples_before = tsdb.get(series_id).unwrap().total();
        assert!(samples_before >= 2, "expected initial samples in Tsdb");

        // Trigger simulated probe disconnect while polling.
        inject_disconnect.store(true, Ordering::SeqCst);

        let wait = std::time::Instant::now();
        while (sampler.bound_symbols().is_some() || listener.disconnected.lock().unwrap().is_none())
            && wait.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(15));
        }

        assert!(sampler.bound_symbols().is_none(), "expected bound cleared");
        assert!(
            listener.disconnected.lock().unwrap().is_some(),
            "expected disconnected callback"
        );
        assert!(
            tsdb.events_since(0)
                .iter()
                .any(|e| e.kind == EventKind::Disconnected),
            "expected EventKind::Disconnected in Tsdb"
        );
        assert!(
            tsdb.get(series_id).unwrap().total() >= samples_before,
            "existing Tsdb samples must be preserved on disconnect"
        );

        let _ = actor.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_only_probe_falls_back_in_auto_clamps_max_hz_and_rejects_explicit_hss() {
        let Some((dir, elf, db)) = compile_test_elf(
            "poll-only",
            "int g_val = 42;\nint g_hss = 99;\nvoid entry(void) {}\n",
        ) else {
            return;
        };

        let mut mock = probe_mock::MockProbe::new();
        mock.set_capabilities(ProbeCapabilities {
            supports_hw_sampler: false,
            max_sample_rate_hz: 60,
            ..ProbeCapabilities::default()
        });
        let mut ram = vec![0u8; 8];
        ram[0..4].copy_from_slice(&42u32.to_le_bytes());
        ram[4..8].copy_from_slice(&99u32.to_le_bytes());
        mock.add_region(0x2000_0000, ram);

        let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
        let handle = actor.handle();
        let probe = handle
            .call_blocking(Priority::P0, |p| p.info())
            .expect("probe info");

        let tsdb = Arc::new(Tsdb::default());
        let sampler = Sampler::new(tsdb.clone());
        sampler.bind(Binding {
            handle,
            db,
            device: "STM32F407VG".to_owned(),
            elf,
            speed_khz: 4000,
            probe,
            memory: vec![(0x2000_0000, 0x2000_1000, true)],
            visualizer_files: Vec::new(),
            config: SamplingConfig::default(), // 1000 us -> must clamp to 60 Hz
            rtt_config: None,
            rtt_auto: RttAuto::default(),
            workspace: None,
        });

        let rate = sampler.rate();
        assert_eq!(rate.max_hz, 60);
        assert_eq!(rate.rate_hz, 60);
        assert!(sampler.set_rate(100).is_err());
        let updated = sampler.set_rate(50).expect("set 50 Hz");
        assert_eq!(updated.rate_hz, 50);
        assert_eq!(updated.max_hz, 60);

        let auto_added = sampler
            .timeline_add("g_val", Mode::Auto, None, None, 0)
            .expect("add g_val");
        assert_eq!(auto_added[0].actual_mode, "poll");
        assert_eq!(auto_added[0].rate_hz, 50.0);
        assert!(auto_added[0].error.is_none());

        let hss_added = sampler
            .timeline_add("g_hss", Mode::Hss, None, None, 0)
            .expect("add g_hss");
        assert_eq!(hss_added[0].actual_mode, "none");
        assert_eq!(
            hss_added[0].error.as_deref(),
            Some("hardware sampling is not supported by this probe")
        );

        let started = std::time::Instant::now();
        let series_id = auto_added[0].series_id;
        while tsdb.get(series_id).map_or(0, |s| s.total()) == 0
            && started.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        let chunk = tsdb.get(series_id).unwrap().read_since(0, 8);
        assert!(!chunk.v.is_empty());
        assert_eq!(chunk.v[0], 42.0);

        sampler.unbind();
        let _ = actor.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_timed_stream_anchors_timestamps_writes_tsdb_and_counts_dropped_frames() {
        let Some((dir, elf, db)) =
            compile_test_elf("probe-timed", "int g_val = 42;\nvoid entry(void) {}\n")
        else {
            return;
        };

        let mut mock = probe_mock::MockProbe::new();
        mock.set_sample_source_kind(SampleSourceKind::ProbeTimed);
        mock.set_capabilities(ProbeCapabilities {
            supports_hw_sampler: true,
            max_sample_rate_hz: 10_000,
            ..ProbeCapabilities::default()
        });
        mock.add_region(0x2000_0000, 42u32.to_le_bytes().to_vec());
        mock.queue_timed_frame(1_000, 100i32.to_le_bytes().to_vec());
        mock.queue_timed_frame(2_000, 200i32.to_le_bytes().to_vec());
        mock.queue_timed_frame(10_000, 300i32.to_le_bytes().to_vec());
        mock.queue_timed_dropped(5);

        let actor = probe_api::actor::ProbeActor::spawn(Box::new(mock));
        let handle = actor.handle();
        let probe = handle
            .call_blocking(Priority::P0, |p| p.info())
            .expect("probe info");

        let tsdb = Arc::new(Tsdb::default());
        let sampler = Sampler::new(tsdb.clone());
        sampler.bind(Binding {
            handle,
            db,
            device: "STM32F407VG".to_owned(),
            elf,
            speed_khz: 4000,
            probe,
            memory: vec![(0x2000_0000, 0x2000_1000, true)],
            visualizer_files: Vec::new(),
            config: SamplingConfig::default(),
            rtt_config: None,
            rtt_auto: RttAuto::default(),
            workspace: None,
        });

        let added = sampler
            .timeline_add("g_val", Mode::Auto, None, None, 0)
            .expect("add g_val");
        assert_eq!(added[0].actual_mode, "probe-timed");
        assert_eq!(added[0].rate_hz, 1000.0);
        assert_eq!(sampler.rate().max_hz, 10_000);
        let status = sampler.status_json();
        assert_eq!(status["hss"]["kind"], "probe-timed");
        assert_eq!(status["hssRunning"], true);

        let series_id = added[0].series_id;
        let started = std::time::Instant::now();
        while tsdb.get(series_id).map_or(0, |s| s.total()) < 3
            && started.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(10));
        }

        let chunk = tsdb.get(series_id).unwrap().read_since(0, 16);
        assert_eq!(chunk.v, vec![100.0, 200.0, 300.0]);
        assert_eq!(chunk.t[1] - chunk.t[0], 1_000_000);
        assert_eq!(chunk.t[2] - chunk.t[1], 8_000_000);

        let stats = sampler.stats_json();
        assert_eq!(stats["hss"]["records"], 3);
        assert_eq!(stats["hss"]["lost"], 5);

        sampler.unbind();
        let _ = actor.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
