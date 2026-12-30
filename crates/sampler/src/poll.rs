//! Host-polled timeline sampling source (`HostPoll`).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use probe_api::{AccessWidth, Probe, ProbeError};
use tsdb::{Series, Tsdb};

use crate::codec::Scalar;
use crate::disconnect::DisconnectTracker;
use crate::Counters;

pub(crate) struct PollTarget {
    pub(crate) series: Arc<Series>,
    pub(crate) offset: usize,
    pub(crate) scalar: Scalar,
}

/// One merged read and the series decoding slices from it.
pub(crate) struct PollGroup {
    pub(crate) addr: u32,
    pub(crate) bytes: Vec<u8>,
    pub(crate) targets: Vec<PollTarget>,
}

pub(crate) struct PollReader {
    pub(crate) tsdb: Arc<Tsdb>,
    pub(crate) counters: Arc<Counters>,
    pub(crate) disconnect: DisconnectTracker,
    pub(crate) groups: Vec<PollGroup>,
}

impl PollReader {
    pub(crate) fn tick(&mut self, probe: &mut dyn Probe) {
        let mut any_ok = false;
        let mut last_err: Option<ProbeError> = None;
        let started = self.tsdb.now_ns();
        let mut batch: Vec<_> = self
            .groups
            .iter_mut()
            .map(|g| probe_api::ScatterRead::new(g.addr, &mut g.bytes, AccessWidth::Auto))
            .collect();
        if let Err(e) = probe.read_scatter(&mut batch) {
            self.counters.poll_errors.fetch_add(1, Ordering::Relaxed);
            self.disconnect.record_error(&e);
            return;
        }
        let t = started + (self.tsdb.now_ns() - started) / 2;
        let results: Vec<_> = batch.into_iter().map(|r| r.status).collect();
        let channels = self.groups.iter().zip(results).flat_map(|(group, result)| {
            let targets = match result {
                Ok(()) => {
                    any_ok = true;
                    group.targets.as_slice()
                }
                Err(err) => {
                    self.counters.poll_errors.fetch_add(1, Ordering::Relaxed);
                    last_err = Some(err);
                    &[]
                }
            };
            targets.iter().map(move |target| {
                let value = target.scalar.decode(&group.bytes[target.offset..]);
                (target.series.as_ref(), [(t, value)])
            })
        });
        self.tsdb.push_native_batch(channels);
        if any_ok {
            self.disconnect.record_success();
        } else if let Some(err) = last_err {
            self.disconnect.record_error(&err);
        }
        self.counters.poll_cycles.fetch_add(1, Ordering::Relaxed);
    }
}
