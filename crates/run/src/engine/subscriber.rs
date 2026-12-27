//! Independent bounded subscriber cursors; slow readers skip without stalling the run.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::types::{Batch, Revision};

/// One published item delivered to an independent [`RunSubscriber`].
#[derive(Clone, Debug)]
pub struct SubscriberBatch {
    pub revision: Revision,
    pub batch: Batch,
    pub skipped_before: u64,
}

pub(super) struct SubscriberState {
    capacity: usize,
    queue: VecDeque<(Revision, Batch)>,
    skipped: u64,
    closed: bool,
}

/// Independent bounded subscriber cursor; slow readers never stall or drop the recorder.
pub struct RunSubscriber {
    state: Arc<Mutex<SubscriberState>>,
}

impl RunSubscriber {
    pub(super) fn new(capacity: usize, closed: bool) -> (Self, Arc<Mutex<SubscriberState>>) {
        let state = Arc::new(Mutex::new(SubscriberState {
            capacity: capacity.max(1),
            queue: VecDeque::new(),
            skipped: 0,
            closed,
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }

    pub fn try_recv(&self) -> Option<SubscriberBatch> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (revision, batch) = guard.queue.pop_front()?;
        Some(SubscriberBatch {
            revision,
            batch,
            skipped_before: guard.skipped,
        })
    }

    pub fn skipped(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).skipped
    }

    pub fn is_closed(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed && guard.queue.is_empty()
    }
}

pub(super) fn push_to_subscribers(
    subscribers: &mut Vec<Arc<Mutex<SubscriberState>>>,
    rev: Revision,
    batch: &Batch,
) {
    subscribers.retain(|sub| Arc::strong_count(sub) > 1);
    for sub in subscribers {
        let mut guard = sub.lock().unwrap_or_else(|e| e.into_inner());
        if guard.queue.len() >= guard.capacity {
            guard.queue.pop_front();
            guard.skipped = guard.skipped.saturating_add(1);
        }
        guard.queue.push_back((rev, batch.clone()));
    }
}

pub(super) fn close_subscribers(subscribers: &[Arc<Mutex<SubscriberState>>]) {
    for sub in subscribers {
        sub.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
    }
}
