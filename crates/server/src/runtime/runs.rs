//! Explicit independent Run keepalive, manual window pinning, and isolated client Views.
//!
//! Wraps [`haltd_run`] without touching any probe driver or legacy global
//! `App::playback`. Opening a historical run in one [`RunView`] never mutates
//! another client's live or offline view, and only an explicit active Run holds
//! a probe keepalive reference across DAP disconnect.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use haltd_contracts::{Clock, RunId, SessionId, SystemClock};
use haltd_run::{
    Batch, BoundaryKind, BundleBuilder, BundleManifest, BundleRequest, ClockSegment, FaultCard,
    OpenedBundle, OpenedRun, PinId, RawRttChunk, RedactionReport, ResolvedPlan, Revision,
    RttChannelDesc, RunConfig, RunEngine, RunError, RunMetadata, RunResult, RunSubscriber,
    RunSummary, RunView, SamplePoint, SourceDesc, SourceId, StorageBudget, TimeQuality, ViewId,
    ViewMode, ViewSnapshot, WindowCoverage,
};
use rtt::Rtt;
use tsdb::Tsdb;

use super::live_ingest::LiveRunIngestor;
use super::run_view::OfflineRunView;

/// Default max samples per preview HLREC v3 segment (~6.5 s @ 10 ch x 1 kHz, ~3 MiB active RAM).
const DEFAULT_PREVIEW_SEGMENT_SAMPLES: usize = 65_536;

/// Options for starting one explicit independent Run under the preview store.
pub struct ExplicitRunStart {
    pub dir: PathBuf,
    pub session_id: Option<SessionId>,
    pub firmware_digest: Option<String>,
    pub sources: Vec<SourceDesc>,
    pub rtt_channels: Vec<RttChannelDesc>,
    pub resolved_plan: Option<ResolvedPlan>,
    pub storage_budget: StorageBudget,
    pub clock: Option<Arc<dyn Clock>>,
    pub max_segment_samples: Option<usize>,
    pub max_retained_segments: Option<usize>,
}

/// Metadata returned when an explicit Run starts.
#[derive(Clone, Debug)]
pub struct StartedRun {
    pub run_id: String,
    pub dir: PathBuf,
    pub revision: Revision,
}

struct ActiveRun {
    run_id: String,
    dir: PathBuf,
    engine: Arc<RunEngine>,
    live_ingest: Option<LiveRunIngestor>,
}

struct RunServiceState {
    active: Option<ActiveRun>,
    sealed_dirs: BTreeMap<String, PathBuf>,
    views: BTreeMap<ViewId, RunView>,
    offline_timelines: BTreeMap<ViewId, Arc<OfflineRunView>>,
}

/// Manages explicit preview Runs and isolated client-private [`RunView`]s.
pub struct RunService {
    state: Mutex<RunServiceState>,
    flushing: AtomicBool,
}

/// Canonical RunEngine source lookup/allocation shared by live TSDB ingest and
/// direct external source fan-out so source IDs never collide across paths.
pub(super) fn ensure_run_source(engine: &RunEngine, desc: &SourceDesc) -> SourceId {
    let summary = engine.summary();
    if let Some(existing) = summary.sources.iter().find(|s| s.name == desc.name) {
        return existing.id;
    }
    let allocated = if summary.sources.iter().any(|s| s.id == desc.id) {
        SourceId(
            summary
                .sources
                .iter()
                .map(|s| s.id.0)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        )
    } else {
        desc.id
    };
    let mut reg_desc = desc.clone();
    reg_desc.id = allocated;
    let _ = engine.register_source(reg_desc);
    allocated
}

impl Default for RunService {
    fn default() -> Self {
        Self::new()
    }
}

impl RunService {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RunServiceState {
                active: None,
                sealed_dirs: BTreeMap::new(),
                views: BTreeMap::new(),
                offline_timelines: BTreeMap::new(),
            }),
            flushing: AtomicBool::new(false),
        }
    }

    /// True ONLY while an explicit independent Run is actively recording.
    /// Offline history views and rolling buffers never set this flag.
    pub fn has_active_explicit_run(&self) -> bool {
        self.lock().active.is_some()
    }

    pub fn is_flushing(&self) -> bool {
        self.flushing.load(Ordering::SeqCst)
    }

    pub fn active_run_id(&self) -> Option<String> {
        self.lock().active.as_ref().map(|r| r.run_id.clone())
    }

    pub fn active_run_dir(&self) -> Option<PathBuf> {
        self.lock().active.as_ref().map(|r| r.dir.clone())
    }

    pub fn active_has_live_ingest(&self) -> bool {
        self.lock()
            .active
            .as_ref()
            .is_some_and(|r| r.live_ingest.is_some())
    }

    pub fn open_view_count(&self) -> usize {
        self.lock().views.len()
    }

    /// Start a new explicit Run with `HLREC v3` persistence under `req.dir`.
    pub fn start_explicit_run(&self, req: ExplicitRunStart) -> RunResult<StartedRun> {
        let mut guard = self.lock();
        if guard.active.is_some() {
            return Err(RunError::CorruptManifest(
                "an explicit preview run is already active; stop it before starting another"
                    .to_owned(),
            ));
        }

        let clock: Arc<dyn Clock> = req
            .clock
            .unwrap_or_else(|| Arc::new(SystemClock::default()));
        let run_id = RunId::generate().map_err(RunError::CreateId)?;
        let run_id_str = run_id.to_string();
        let run_dir = req.dir.join(&run_id_str);

        let mut cfg = RunConfig::new(&run_dir);
        cfg.clock = Arc::clone(&clock);
        cfg.max_segment_samples = req
            .max_segment_samples
            .unwrap_or(DEFAULT_PREVIEW_SEGMENT_SAMPLES)
            .max(1);
        cfg.max_retained_segments = req.max_retained_segments;
        cfg.storage_budget = req.storage_budget;

        let mut meta = RunMetadata::new(run_id, req.session_id, clock.now_ns());
        meta.firmware_digest = req.firmware_digest;
        meta.time_quality = TimeQuality::HostCaptureOnly;

        let engine = RunEngine::create_with_metadata(cfg, meta)?;
        if let Some(plan) = req.resolved_plan {
            engine.set_resolved_plan(plan)?;
        }
        for source in req.sources {
            engine.register_source(source)?;
        }
        for rtt_ch in req.rtt_channels {
            engine.register_rtt_channel(rtt_ch)?;
        }
        let rev = engine.revision();
        guard.active = Some(ActiveRun {
            run_id: run_id_str.clone(),
            dir: run_dir.clone(),
            engine,
            live_ingest: None,
        });
        Ok(StartedRun {
            run_id: run_id_str,
            dir: run_dir,
            revision: rev,
        })
    }

    /// Attach a non-blocking background ingestor bridging live `Tsdb` rings and
    /// `Rtt` buffers into the active Run without touching any probe thread.
    pub fn attach_live_ingest(
        &self,
        run_id: Option<&str>,
        tsdb: Arc<Tsdb>,
        rtt: Option<Arc<Rtt>>,
        poll_interval: Option<Duration>,
    ) -> RunResult<()> {
        let mut guard = self.lock();
        let active = match guard.active.as_mut() {
            Some(current) if run_id.is_none_or(|id| id == current.run_id) => current,
            Some(current) => {
                return Err(RunError::CorruptManifest(format!(
                    "requested run {} does not match active run {}",
                    run_id.unwrap_or(""),
                    current.run_id
                )));
            }
            None => {
                return Err(RunError::CorruptManifest(
                    "no active explicit preview run".to_owned(),
                ));
            }
        };
        if active.live_ingest.is_none() {
            let ingest =
                LiveRunIngestor::spawn(Arc::clone(&active.engine), tsdb, rtt, poll_interval)?;
            active.live_ingest = Some(ingest);
        }
        Ok(())
    }

    /// Directly fan out one lossless raw batch from an external `Source` into the
    /// active live-ingest Run, preserving `source_seq`, `TimeQuality`, and `Missing`/`Invalid`.
    pub fn append_live_external_batch(&self, desc: &SourceDesc, samples: Vec<SamplePoint>) -> bool {
        let engine = {
            let guard = self.lock();
            let Some(active) = guard.active.as_ref().filter(|r| r.live_ingest.is_some()) else {
                return false;
            };
            Arc::clone(&active.engine)
        };
        let source_id = ensure_run_source(&engine, desc);
        engine
            .append_batch(Batch {
                source_id,
                schema_rev: desc.schema_rev,
                samples,
            })
            .is_ok()
    }

    /// Directly fan out one external raw byte chunk (e.g. CAN/UART) into the active live-ingest Run.
    pub fn append_live_external_rtt(&self, desc: &RttChannelDesc, chunk: RawRttChunk) -> bool {
        let engine = {
            let guard = self.lock();
            let Some(active) = guard.active.as_ref().filter(|r| r.live_ingest.is_some()) else {
                return false;
            };
            Arc::clone(&active.engine)
        };
        let _ = engine.register_rtt_channel(desc.clone());
        engine.append_rtt_chunk(chunk).is_ok()
    }

    /// Open an independent bounded subscriber on the active explicit Run.
    pub fn subscribe_active_run(&self, run_id: Option<&str>) -> RunResult<RunSubscriber> {
        let engine = self.resolve_active_engine(run_id)?;
        Ok(engine.subscribe())
    }

    /// Append a batch into the active explicit Run (optionally checking `run_id`).
    pub fn append_batch(&self, run_id: Option<&str>, batch: Batch) -> RunResult<Revision> {
        let engine = self.resolve_active_engine(run_id)?;
        engine.append_batch(batch)
    }

    /// Append one raw RTT byte chunk into the active explicit Run.
    pub fn append_rtt_chunk(
        &self,
        run_id: Option<&str>,
        chunk: RawRttChunk,
    ) -> RunResult<Revision> {
        let engine = self.resolve_active_engine(run_id)?;
        engine.append_rtt_chunk(chunk)
    }

    /// Append a piecewise clock anchor/reanchor segment into the active explicit Run.
    pub fn record_clock_segment(
        &self,
        run_id: Option<&str>,
        segment: ClockSegment,
    ) -> RunResult<Revision> {
        let engine = self.resolve_active_engine(run_id)?;
        engine.record_clock_segment(segment)
    }

    /// Append a structured fault card into the active explicit Run.
    pub fn record_fault_card(&self, run_id: Option<&str>, card: FaultCard) -> RunResult<u64> {
        let engine = self.resolve_active_engine(run_id)?;
        engine.record_fault_card(card)
    }

    /// Preview redactions for a minimal offline bundle without writing files.
    pub fn preview_bundle_redaction(&self, req: &BundleRequest) -> RunResult<RedactionReport> {
        BundleBuilder::preview_redaction(req)
    }

    /// Export a minimal offline readable bundle without mutating the source run.
    pub fn export_bundle(&self, req: &BundleRequest) -> RunResult<BundleManifest> {
        BundleBuilder::export(req)
    }

    /// Open and integrity-check a minimal offline bundle without hardware or code execution.
    pub fn inspect_bundle(&self, dir: &Path) -> RunResult<OpenedBundle> {
        OpenedBundle::open(dir)
    }

    /// Leave an independent Run available for sealing. Unknown loss must
    /// not appear as zero dropped samples. Do not hold the service lock
    /// over disk operations or accidentally mark the next Run.
    pub(super) fn note_hardware_loss(&self, reason: &str) {
        let engine = self.lock().active.as_ref().map(|a| Arc::clone(&a.engine));
        if let Some(engine) = engine {
            if let Err(error) = engine.record_gap(None, None, reason) {
                tracing::warn!("cannot record hardware loss: {error}");
            }
        }
    }

    /// Append a discontinuity or lifecycle boundary event into the active explicit Run.
    pub fn append_boundary(&self, run_id: Option<&str>, kind: BoundaryKind) -> RunResult<Revision> {
        let engine = self.resolve_active_engine(run_id)?;
        engine.append_boundary(kind)
    }

    /// Manually pin `[planned_start_ns, planned_end_ns]` on the active Run without
    /// touching the probe or issuing `Halt`.
    pub fn pin_window(
        &self,
        run_id: Option<&str>,
        planned_start_ns: i64,
        planned_end_ns: i64,
    ) -> RunResult<WindowCoverage> {
        let engine = self.resolve_active_engine(run_id)?;
        let pin_id: PinId = engine.pin_window(planned_start_ns, planned_end_ns)?;
        engine.pin_coverage(pin_id)
    }

    /// Query current summary of the active explicit Run.
    pub fn active_summary(&self) -> Option<RunSummary> {
        let engine = self.lock().active.as_ref().map(|a| Arc::clone(&a.engine))?;
        Some(engine.summary())
    }

    /// Drain, seal (`HLREC v3` + `blake3` manifest), finalize open pinned windows,
    /// and release the explicit Run keepalive.
    pub fn stop_explicit_run(&self, run_id: Option<&str>) -> RunResult<(RunSummary, PathBuf)> {
        let active = {
            let mut guard = self.lock();
            match &guard.active {
                Some(current) if run_id.is_none_or(|id| id == current.run_id) => {
                    guard.active.take()
                }
                Some(current) => {
                    return Err(RunError::CorruptManifest(format!(
                        "requested run {} does not match active run {}",
                        run_id.unwrap_or(""),
                        current.run_id
                    )));
                }
                None => {
                    return Err(RunError::CorruptManifest(
                        "no active explicit preview run to stop".to_owned(),
                    ));
                }
            }
        };
        let Some(active) = active else {
            return Err(RunError::CorruptManifest(
                "no active explicit preview run to stop".to_owned(),
            ));
        };

        self.flushing.store(true, Ordering::SeqCst);
        if let Some(ingest) = active.live_ingest {
            ingest.stop_and_drain();
        }
        let sealed = active.engine.seal();
        self.flushing.store(false, Ordering::SeqCst);

        let summary = sealed?;
        self.lock()
            .sealed_dirs
            .insert(active.run_id, active.dir.clone());
        Ok((summary, active.dir))
    }

    /// Open a client-private [`RunView`] attached to the active live Run.
    pub fn open_live_view(&self, run_id: Option<&str>, mode: ViewMode) -> RunResult<ViewId> {
        let engine = self.resolve_active_engine(run_id)?;
        let view = RunView::open_live(engine, mode);
        let id = view.id();
        self.lock().views.insert(id, view);
        Ok(id)
    }

    /// Open a client-private [`RunView`] over an offline `HLREC v3` directory.
    /// Works with zero probe connected and never affects any other open View.
    pub fn open_offline_view(&self, dir: &Path, mode: ViewMode) -> RunResult<(ViewId, RunSummary)> {
        let opened = OpenedRun::open(dir)?;
        let summary = opened.summary().clone();
        let timeline = Arc::new(OfflineRunView::from_opened(&opened));
        let view = RunView::open_offline(opened, mode);
        let id = view.id();
        let mut guard = self.lock();
        guard.views.insert(id, view);
        guard.offline_timelines.insert(id, timeline);
        Ok((id, summary))
    }

    /// Return the indexed read-only [`OfflineRunView`] for an open offline view.
    pub fn offline_timeline_view(&self, view_id: ViewId) -> RunResult<Arc<OfflineRunView>> {
        self.lock()
            .offline_timelines
            .get(&view_id)
            .cloned()
            .ok_or_else(|| RunError::CorruptManifest(format!("unknown offline view {}", view_id.0)))
    }

    /// Read a consistent snapshot from one isolated client View.
    pub fn snapshot_view(&self, view_id: ViewId) -> RunResult<ViewSnapshot> {
        let guard = self.lock();
        let view = guard.views.get(&view_id).ok_or_else(|| {
            RunError::CorruptManifest(format!("unknown preview view {}", view_id.0))
        })?;
        view.snapshot()
    }

    /// Pin an existing View to a fixed revision.
    pub fn pin_view_revision(&self, view_id: ViewId, rev: Revision) -> RunResult<()> {
        let mut guard = self.lock();
        let view = guard.views.get_mut(&view_id).ok_or_else(|| {
            RunError::CorruptManifest(format!("unknown preview view {}", view_id.0))
        })?;
        view.pin_revision(rev);
        Ok(())
    }

    /// Close and drop one isolated client View.
    pub fn close_view(&self, view_id: ViewId) -> bool {
        let mut guard = self.lock();
        guard.offline_timelines.remove(&view_id);
        guard.views.remove(&view_id).is_some()
    }

    /// O(1) manifest-only summary of an offline `HLREC v3` run directory.
    pub fn read_summary(&self, dir: &Path) -> RunResult<RunSummary> {
        OpenedRun::read_summary(dir)
    }

    /// Look up the directory of a previously sealed run by `run_id`.
    pub fn sealed_run_dir(&self, run_id: &str) -> Option<PathBuf> {
        self.lock().sealed_dirs.get(run_id).cloned()
    }

    fn resolve_active_engine(&self, run_id: Option<&str>) -> RunResult<Arc<RunEngine>> {
        let guard = self.lock();
        match &guard.active {
            Some(active) if run_id.is_none_or(|id| id == active.run_id) => {
                Ok(Arc::clone(&active.engine))
            }
            Some(active) => Err(RunError::CorruptManifest(format!(
                "requested run {} does not match active run {}",
                run_id.unwrap_or(""),
                active.run_id
            ))),
            None => Err(RunError::CorruptManifest(
                "no active explicit preview run".to_owned(),
            )),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunServiceState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}
