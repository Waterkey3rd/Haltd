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
        Self {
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

    pub(crate) fn tick(&mut self, probe: &mut dyn Probe) {
        if self.payload_size == 0 {
            return;
        }
        let Some(hw) = probe.hardware_sampler() else {
            return;
        };

        let payload_size = self.payload_size;
        self.raw_timestamps.clear();
        self.frame_payloads.clear();
        let mut payload_bytes = 0u64;

        let poll_result = {
            let raw_timestamps = &mut self.raw_timestamps;
            let frame_payloads = &mut self.frame_payloads;
            hw.poll_samples(&mut self.scratch, &mut |frame| {
                if frame.payload.len() < payload_size {
                    return;
                }
                raw_timestamps.push(frame.timestamp_ticks as u32);
                frame_payloads.extend_from_slice(&frame.payload[..payload_size]);
                payload_bytes += payload_size as u64;
            })
        };
        let now = self.tsdb.now_ns();

        let stats = match poll_result {
            Ok(stats) => {
                self.disconnect.record_success();
                stats
            }
            Err(error) => {
                if self.counters.hss_errors.fetch_add(1, Ordering::Relaxed) == 0 {
                    tracing::warn!("hardware sample poll failed: {error}");
                }
                self.disconnect.record_error(&error);
                return;
            }
        };

        self.counters
            .hss_bytes
            .fetch_add(payload_bytes, Ordering::Relaxed);
        let before = (self.clock.lost, self.clock.discontinuities);
        // Call even on empty polls so QUIET_READS halt detection keeps advancing.
        self.clock.convert_into(
            &self.raw_timestamps,
            now - self.delivery_latency_ns,
            &mut self.host_times,
        );

        let clock_lost = self.clock.lost - before.0;
        self.counters.hss_lost.fetch_add(
            clock_lost + u64::from(stats.dropped_frames),
            Ordering::Relaxed,
        );
        self.counters
            .hss_halts
            .fetch_add(self.clock.discontinuities - before.1, Ordering::Relaxed);
        self.counters
            .hss_records
            .fetch_add(self.raw_timestamps.len() as u64, Ordering::Relaxed);

        if self.raw_timestamps.is_empty() {
            return;
        }
        for target in &self.targets {
            target.series.push_all(
                self.frame_payloads
                    .chunks_exact(payload_size)
                    .zip(self.host_times.iter().copied())
                    .map(|(payload, t)| (t, target.scalar.decode(&payload[target.offset..]))),
            );
        }
    }
}
