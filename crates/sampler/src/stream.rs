//! Unified hardware-timed sample stream reader (`JLinkHss` and `ProbeTimed`).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use probe_api::Probe;
use tsdb::{Series, Tsdb};

use crate::codec::Scalar;
use crate::disconnect::DisconnectTracker;
use crate::timesync::ProbeClock;
use crate::Counters;

const STREAM_SCRATCH_BYTES: usize = 64 * 1024;

pub(crate) struct StreamTarget {
    pub(crate) series: Arc<Series>,
    pub(crate) offset: usize,
    pub(crate) scalar: Scalar,
}

/// Polls a probe's [`probe_api::HardwareSampler`] and feeds anchored timestamps into [`Tsdb`].
pub(crate) struct StreamReader {
    tsdb: Arc<Tsdb>,
    counters: Arc<Counters>,
    disconnect: DisconnectTracker,
    clock: ProbeClock,
    delivery_latency_ns: i64,
    payload_size: usize,
    targets: Vec<StreamTarget>,
    scratch: Vec<u8>,
    raw_timestamps: Vec<u32>,
    frame_payloads: Vec<u8>,
    host_times: Vec<i64>,
    unix_origin_ns: i64,
    missing: Vec<usize>,
}

impl StreamReader {
    pub(crate) fn new(
        tsdb: Arc<Tsdb>,
        counters: Arc<Counters>,
        disconnect: DisconnectTracker,
        clock: ProbeClock,
        delivery_latency_ns: i64,
        payload_size: usize,
        targets: Vec<StreamTarget>,
    ) -> Self {
        let unix_origin_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as i64
            - tsdb.now_ns();
        Self {
            unix_origin_ns,
            missing: Vec::new(),
            tsdb,
            counters,
            disconnect,
            clock,
            delivery_latency_ns,
            payload_size,
            targets,
            scratch: vec![0; STREAM_SCRATCH_BYTES],
            raw_timestamps: Vec::with_capacity(64),
            frame_payloads: Vec::with_capacity(payload_size.saturating_mul(64)),
            host_times: Vec::with_capacity(64),
        }
    }

    pub(crate) fn tick(&mut self, probe: &mut dyn Probe) -> bool {
        self.read(probe, false).unwrap_or_else(|e| {
            if self.counters.hss_errors.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::warn!("hardware sample poll failed: {e}");
            }
            self.disconnect.record_error(&e);
            false
        })
    }

    pub(crate) fn read(&mut self, probe: &mut dyn Probe, drain: bool) -> probe_api::Result<bool> {
        let hw = probe
            .hardware_sampler()
            .ok_or(probe_api::ProbeError::NotConnected)?;
        self.raw_timestamps.clear();
        self.host_times.clear();
        self.frame_payloads.clear();
        self.missing.clear();
        let size = self.payload_size;
        let mut collect = |f: probe_api::SampleFrame<'_>| {
            if size == 0 || f.payload.len() < size {
                return;
            }
            if let Some(us) = f.host_unix_us {
                self.host_times
                    .push(us.saturating_mul(1000).saturating_sub(self.unix_origin_ns));
            } else {
                self.raw_timestamps.push(f.timestamp_ticks as u32);
            }
            let base = self.frame_payloads.len();
            self.missing.extend(f.missing.iter().map(|n| base + n));
            self.frame_payloads.extend_from_slice(&f.payload[..size]);
        };
        let stats = if drain {
            hw.stop_and_drain(&mut collect)?
        } else {
            hw.poll_samples(&mut self.scratch, &mut collect)?
        };
        self.disconnect.record_success();
        let c = &self.counters;
        c.hss_bytes
            .fetch_add(self.frame_payloads.len() as u64, Ordering::Relaxed);
        c.skipped.fetch_add(stats.skipped.into(), Ordering::Relaxed);
        c.missing.fetch_add(stats.missing, Ordering::Relaxed);
        c.failed_values
            .fetch_add(stats.failed_values, Ordering::Relaxed);
        c.backlog.store(stats.backlog.into(), Ordering::Relaxed);
        c.ring_bytes
            .store(stats.ring_bytes.into(), Ordering::Relaxed);
        let before = (self.clock.lost, self.clock.discontinuities);
        // Only the legacy tick source needs 32-bit extension and clock tracking.
        if stats.sampling.is_none() && !drain {
            self.clock.convert_into(
                &self.raw_timestamps,
                self.tsdb.now_ns() - self.delivery_latency_ns,
                &mut self.host_times,
            );
        }
        c.hss_lost.fetch_add(
            self.clock.lost - before.0 + u64::from(stats.dropped_frames),
            Ordering::Relaxed,
        );
        c.hss_halts
            .fetch_add(self.clock.discontinuities - before.1, Ordering::Relaxed);
        c.hss_records
            .fetch_add(self.host_times.len() as u64, Ordering::Relaxed);
        if !self.host_times.is_empty() {
            let missing = &self.missing;
            self.tsdb
                .push_native_batch(self.targets.iter().map(|target| {
                    let samples = self
                        .frame_payloads
                        .chunks_exact(size)
                        .zip(self.host_times.iter().copied())
                        .enumerate()
                        .filter(move |(i, _)| {
                            missing.binary_search(&(i * size + target.offset)).is_err()
                        })
                        .map(move |(_, (payload, t))| {
                            (t, target.scalar.decode(&payload[target.offset..]))
                        });
                    (target.series.as_ref(), samples)
                }));
        }
        if !drain && stats.sampling == Some(false) {
            return Err(probe_api::ProbeError::NotConnected);
        }
        // A non-empty backlog without progress must not become a busy loop.
        Ok(!drain && (stats.pending_reads != 0 || (stats.records != 0 && stats.backlog != 0)))
    }
}
