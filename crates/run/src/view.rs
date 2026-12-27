//! Client-private [`RunView`]s bound to explicit runs and revisions.
//!
//! No global active source exists: one view can read a historical sealed run
//! while another follows a live run without interfering with each other.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::engine::{RunEngine, RunSubscriber};
use crate::reopen::OpenedRun;
use crate::types::{Batch, BoundaryEvent, QualitySnapshot, Revision, RunResult};

static NEXT_VIEW_ID: AtomicU64 = AtomicU64::new(1);

/// Unique identifier of one client-private analysis view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewId(pub u64);

/// Whether a view follows new data or stays fixed to a committed revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    LiveTail,
    Pinned(Revision),
}

/// Consistent read snapshot returned from a [`RunView`].
#[derive(Clone, Debug)]
pub struct ViewSnapshot {
    pub view_id: ViewId,
    pub run_id: String,
    pub revision: Revision,
    pub quality: QualitySnapshot,
    pub batches: Vec<Batch>,
    pub boundaries: Vec<BoundaryEvent>,
}

enum ViewSource {
    Live {
        engine: Arc<RunEngine>,
        subscriber: Option<RunSubscriber>,
    },
    Offline(Arc<OpenedRun>),
}

/// Client-private view reading one live or offline run at an explicit revision.
pub struct RunView {
    id: ViewId,
    mode: ViewMode,
    source: ViewSource,
}

impl RunView {
    pub fn open_live(engine: Arc<RunEngine>, mode: ViewMode) -> Self {
        let subscriber = matches!(mode, ViewMode::LiveTail).then(|| engine.subscribe());
        Self {
            id: ViewId(NEXT_VIEW_ID.fetch_add(1, Ordering::Relaxed)),
            mode,
            source: ViewSource::Live { engine, subscriber },
        }
    }

    pub fn open_offline(run: Arc<OpenedRun>, mode: ViewMode) -> Self {
        Self {
            id: ViewId(NEXT_VIEW_ID.fetch_add(1, Ordering::Relaxed)),
            mode,
            source: ViewSource::Offline(run),
        }
    }

    pub fn id(&self) -> ViewId {
        self.id
    }

    pub fn mode(&self) -> ViewMode {
        self.mode
    }

    pub fn run_id(&self) -> String {
        match &self.source {
            ViewSource::Live { engine, .. } => engine.run_id(),
            ViewSource::Offline(run) => run.summary().run_id.clone(),
        }
    }

    /// Pin this view to a specific revision; subsequent queries return that exact
    /// prefix or `Err(RunError::RevisionEvicted)` if rolling retention evicted it.
    pub fn pin_revision(&mut self, revision: Revision) {
        self.mode = ViewMode::Pinned(revision);
    }

    /// Read a consistent snapshot for this view's run and mode.
    pub fn snapshot(&self) -> RunResult<ViewSnapshot> {
        let requested = match self.mode {
            ViewMode::LiveTail => None,
            ViewMode::Pinned(rev) => Some(rev),
        };
        let (run_id, revision, quality, batches, boundaries) = match &self.source {
            ViewSource::Live { engine, subscriber } => {
                let skipped = subscriber.as_ref().map_or(0, RunSubscriber::skipped);
                let (rev, quality, batches, boundaries) = engine.query_up_to(requested, skipped)?;
                (engine.run_id(), rev, quality, batches, boundaries)
            }
            ViewSource::Offline(run) => {
                let (rev, quality, batches, boundaries) = run.query_up_to(requested)?;
                (
                    run.summary().run_id.clone(),
                    rev,
                    quality,
                    batches,
                    boundaries,
                )
            }
        };
        Ok(ViewSnapshot {
            view_id: self.id,
            run_id,
            revision,
            quality,
            batches,
            boundaries,
        })
    }
}
