use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use probe_api::actor::Priority;
use probe_api::{Probe, ProbeError, SampleSourceKind};
use serde_json::json;
use tsdb::EventKind;

use crate::codec::{resolve_leaves, Leaf};
use crate::disconnect::DisconnectTracker;
use crate::planner::{plan_poll, plan_stream, PollRange, Signal};
use crate::poll::{PollGroup, PollReader, PollTarget};
use crate::stream::{StreamReader, StreamTarget};
use crate::timesync::ProbeClock;
use crate::{
    BatchSignal, Mode, ProbeMemory, Rate, Sampler, SamplingConfig, SeriesDef, SeriesStatus, State,
};

impl Sampler {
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
    pub(crate) fn replan(self: &Arc<Self>, state: &mut State) {
        if let Err(error) = self.try_replan(state, false) {
            tracing::warn!("cannot replan sampling: {error}");
        }
    }

    pub(crate) fn try_replan(
        self: &Arc<Self>,
        state: &mut State,
        strict: bool,
    ) -> probe_api::Result<()> {
        self.stop_tasks(state)?;
        let Some(bound) = state.bound.clone() else {
            return Ok(());
        };
        let binding = &bound.binding;
        if state.is_off() {
            for def in &mut state.defs {
                def.actual = "off";
            }
            state.planned_rates = (0.0, 0.0);
            self.tsdb
                .push_event(EventKind::SamplingChanged, json!({"off": true}));
            return Ok(());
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
                                Some(hw) => hw
                                    .start_sampling(&blocks, period)
                                    .map(|()| hw.poll_interval().unwrap_or(caps.read_interval)),
                                None => Err(ProbeError::Unsupported("hardware sampler".to_owned())),
                            }
                        });
                match started {
                    Ok(Ok(interval)) => {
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
                        let reader = StreamReader::new(
                            self.tsdb.clone(),
                            self.counters.clone(),
                            DisconnectTracker::new(
                                Arc::downgrade(self),
                                self.tsdb.clone(),
                                generation,
                                fired.clone(),
                            )
                            .for_probe(&binding.probe),
                            ProbeClock::for_stream(period, caps.clock_tick_ns, track_loss),
                            caps.delivery_latency_ns,
                            plan.payload_size(),
                            targets,
                        );
                        state.planned_rates.0 = 1e6 / f64::from(period);
                        let reader = Arc::new(std::sync::Mutex::new(reader));
                        state.reader = Some(reader.clone());
                        match binding.handle.periodic_drain(interval, move |probe| {
                            reader.lock().expect("stream reader").tick(probe)
                        }) {
                            Ok(task) => state.hss_task = Some(task),
                            Err(e) if strict => return Err(e),
                            Err(e) => {
                                if let Err(error) = self.stop_tasks(state) {
                                    tracing::warn!("cannot stop unscheduled stream: {error}");
                                }
                                tracing::warn!("cannot schedule hardware stream: {e}");
                                return Ok(());
                            }
                        }
                    }
                    Ok(Err(error)) | Err(error) if strict => return Err(error),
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
                )
                .for_probe(&binding.probe),
                groups,
            };
            // Polled signals follow the chosen rate, capped to what polling supports.
            let rate = (1_000_000 / config.hss_period_us.max(1)).clamp(1, state.max_poll_hz());
            state.planned_rates.1 = f64::from(rate);
            state.poll_task = Some(binding.handle.periodic(
                Priority::P3,
                Duration::from_secs_f64(1.0 / f64::from(rate)),
                move |probe| reader.tick(probe),
            )?);
        }

        self.tsdb.push_event(
            EventKind::SamplingChanged,
            json!({"hss": hw_ids.len(), "poll": poll_ids.len()}),
        );
        Ok(())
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
            if state.transitioning {
                return Err("sampler binding in progress".into());
            }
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
    /// When offline (no target connected), queues an unbound placeholder series
    /// so users can organize, hide, recolor, or remove expressions before debugging.
    pub fn timeline_add(
        self: &Arc<Self>,
        expression: &str,
        mode: Mode,
        group: Option<String>,
        color: Option<String>,
        priority: i32,
    ) -> Result<Vec<SeriesStatus>, String> {
        let expression = expression.trim();
        if expression.is_empty() {
            return Err("expression cannot be empty".to_owned());
        }
        let mut state = self.state.lock().expect("sampler lock");
        if state.transitioning {
            return Err("sampler binding in progress".into());
        }
        let Some(bound) = state.bound.clone() else {
            if let Some(existing) = state
                .defs
                .iter()
                .find(|d| d.root == expression && d.leaf_name == expression)
            {
                return Ok(vec![Self::status(&state, existing)]);
            }
            let series = self.tsdb.create_series(expression.to_owned(), group, color);
            let id = series.id();
            let order = state.next_order;
            state.next_order += 1;
            state.defs.push(SeriesDef {
                series,
                root: expression.to_owned(),
                leaf_name: expression.to_owned(),
                mode,
                priority,
                order,
                resolved: None,
                actual: "none",
                error: Some("no target is connected".to_owned()),
            });
            return Ok(state
                .defs
                .iter()
                .filter(|d| d.series.id() == id)
                .map(|def| Self::status(&state, def))
                .collect());
        };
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
        if state.transitioning {
            return Err("sampler binding in progress".into());
        }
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
        if state.transitioning {
            return;
        }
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
        if state.transitioning {
            return Err("sampler binding in progress".into());
        }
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
            let Some(b) = bound.as_ref() else {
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
                    error: Some("no target is connected".to_owned()),
                });
                continue;
            };
            let resolved = match memory.as_mut() {
                Some(mem) => {
                    let rules = b.rules.lock().expect("rules lock");
                    resolve_leaves(&b.binding.db, rules.as_ref(), &item.expr, mem)
                }
                None => Err("no target is connected".to_owned()),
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
}

#[cfg(test)]
mod offline_tests {
    use std::sync::Arc;

    use tsdb::Tsdb;

    use super::*;

    #[test]
    fn offline_timeline_add_batch_and_remove_preserve_clean_queued_series() {
        let sampler = Sampler::new(Arc::new(Tsdb::default()));

        let added = sampler
            .timeline_add("g_pid.kp", Mode::Hss, Some("FOC".into()), None, 0)
            .expect("offline timeline_add should succeed");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].name, "g_pid.kp");
        assert_eq!(added[0].actual_mode, "none");
        assert_eq!(added[0].error.as_deref(), Some("no target is connected"));

        // Deduplicate identical offline expression.
        let dup = sampler
            .timeline_add("g_pid.kp", Mode::Hss, None, None, 0)
            .expect("duplicate offline add returns existing");
        assert_eq!(dup[0].series_id, added[0].series_id);
        assert_eq!(sampler.timeline_list().len(), 1);

        let batch = sampler
            .timeline_apply_batch(
                false,
                None,
                &[BatchSignal {
                    expr: "g_pid.ki".into(),
                    mode: Mode::Auto,
                    group: Some("FOC".into()),
                    color: None,
                    priority: 0,
                }],
            )
            .expect("offline batch should succeed");
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].actual_mode, "none");
        assert_eq!(batch[0].error.as_deref(), Some("no target is connected"));
        assert_eq!(sampler.timeline_list().len(), 2);

        sampler
            .timeline_remove(added[0].series_id)
            .expect("offline remove should succeed");
        let remaining = sampler.timeline_list();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "g_pid.ki");
    }
}
