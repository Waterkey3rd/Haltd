//! Bounded timestamped raw byte tap per RTT up-channel.
//!
//! Captures every non-empty hardware RTT read *before* built-in decoding so
//! live operators, `HLREC v3` recording (`LiveRunIngestor`), and `KIND_BYTES`
//! subscribers receive bounded raw history with probe-thread capture timestamps
//! regardless of whether the channel uses `text`, `struct`, `systemview`, or `raw`.

use crossbeam_queue::ArrayQueue;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, RwLock,
};

/// Maximum history per channel. The lock-free producer queue can hold as much again.
pub const RAW_TAP_MAX_CHUNKS: usize = 512;
pub(crate) const TERMINAL_HISTORY: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Terminal {
    pub(crate) bytes: VecDeque<u8>,
    pub(crate) total: u64,
}

impl Terminal {
    pub(crate) fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        self.total += data.len() as u64;
        let excess = self.bytes.len().saturating_sub(TERMINAL_HISTORY);
        self.bytes.drain(..excess);
    }

    pub(crate) fn read_since(&self, cursor: u64) -> (Vec<u8>, u64) {
        let start = self.total - self.bytes.len() as u64;
        let from = (cursor.max(start) - start) as usize;
        (self.bytes.iter().skip(from).copied().collect(), self.total)
    }
}

pub use haltd_contracts::ByteChunk as RawTapChunk;
use haltd_contracts::{read_byte_chunks_since, TimeQuality};

/// Constructed on the control thread. The sink must never block the probe actor.
pub type RecordSink = Arc<dyn Fn(Arc<RawTapChunk>) + Send + Sync>;
pub type Recorder = Arc<dyn Fn(u32, &str) -> RecordSink + Send + Sync>;

/// One writer (the probe actor). Readers never take a lock needed by the writer.
/// The decode queue shares the same allocations but has independent backpressure.
pub(crate) struct RawTapRing {
    pub(crate) sink: RwLock<Option<RecordSink>>,
    pending: ArrayQueue<Arc<RawTapChunk>>,
    history: Mutex<VecDeque<Arc<RawTapChunk>>>,
    tail: AtomicU64,
}

impl Default for RawTapRing {
    fn default() -> Self {
        Self {
            sink: RwLock::default(),
            pending: ArrayQueue::new(RAW_TAP_MAX_CHUNKS),
            history: Mutex::default(),
            tail: AtomicU64::new(0),
        }
    }
}

impl RawTapRing {
    pub(crate) fn capture(
        &self,
        channel: u32,
        host_capture_ns: i64,
        bytes: Vec<u8>,
    ) -> Arc<RawTapChunk> {
        let byte_offset = self.tail();
        let end = byte_offset
            .checked_add(bytes.len() as u64)
            .expect("RTT offset exhausted");
        let chunk = Arc::new(RawTapChunk {
            channel,
            byte_offset,
            host_capture_ns,
            raw_tick: None,
            clock_epoch: 0,
            time_quality: TimeQuality::HostCaptureOnly,
            read_boundary: true,
            bytes,
        });
        if end != byte_offset {
            // Only attach/detach takes the write lock. A racing read outside
            // the subscription belongs to neither Run.
            if let Ok(guard) = self.sink.try_read() {
                if let Some(send) = guard.as_ref() {
                    send(chunk.clone());
                }
            }
            self.pending.force_push(chunk.clone());
            self.tail.store(end, Ordering::Release);
        }
        chunk
    }

    pub(crate) fn tail(&self) -> u64 {
        self.tail.load(Ordering::Acquire)
    }

    pub(crate) fn read_since(&self, since: u64, limit: usize) -> (Vec<RawTapChunk>, u64) {
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..self.pending.len() {
            let Some(c) = self.pending.pop() else { break };
            if history.len() == RAW_TAP_MAX_CHUNKS {
                history.pop_front();
            }
            history.push_back(c);
        }
        read_byte_chunks_since(&history, since, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_is_independent_of_hot_history_and_detaches() {
        let tap = RawTapRing::default();
        tap.capture(1, 0, vec![0]);
        let bytes = Arc::new(AtomicU64::new(0));
        let captured = bytes.clone();
        *tap.sink.write().unwrap() = Some(Arc::new(move |c| {
            assert_eq!(
                c.byte_offset,
                1 + captured.fetch_add(c.bytes.len() as u64, Ordering::Relaxed)
            );
        }));
        for _ in 0..RAW_TAP_MAX_CHUNKS + 1 {
            tap.capture(1, 0, vec![1]);
        }
        *tap.sink.write().unwrap() = None;
        tap.capture(1, 0, vec![2]);
        assert_eq!(bytes.load(Ordering::Relaxed), RAW_TAP_MAX_CHUNKS as u64 + 1);
        assert_eq!(tap.read_since(0, 1).0[0].byte_offset, 3);
    }

    #[test]
    fn raw_tap_preserves_offsets_partial_slices_and_eviction_gaps() {
        let ring = RawTapRing::default();
        ring.capture(0, 1000, b"hello ".to_vec());
        ring.capture(0, 2000, b"world".to_vec());
        assert_eq!(ring.tail(), 11);

        let (chunks, next) = ring.read_since(0, 16);
        assert_eq!(next, 11);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].byte_offset, 0);
        assert_eq!(chunks[0].host_capture_ns, 1000);
        assert_eq!(chunks[1].byte_offset, 6);
        assert_eq!(chunks[1].host_capture_ns, 2000);

        // Partial offset inside the first chunk returns the exact remaining suffix.
        let (mid, next_mid) = ring.read_since(3, 16);
        assert_eq!(next_mid, 11);
        assert_eq!(mid[0].byte_offset, 3);
        assert_eq!(mid[0].bytes, b"lo ");
        assert_eq!(mid[1].bytes, b"world");

        // Eviction surfaces a visible byte_offset gap for slow subscribers.
        let wrap = RawTapRing::default();
        for i in 0..(RAW_TAP_MAX_CHUNKS as u64 + 4) {
            wrap.capture(1, i as i64 * 10, vec![i as u8; 4]);
        }
        let (after_wrap, end) = wrap.read_since(0, 2);
        assert_eq!(after_wrap.len(), 2);
        assert_eq!(after_wrap[0].byte_offset, 16);
        assert_eq!(end, 24);
    }
}
