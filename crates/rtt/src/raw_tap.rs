//! Bounded timestamped raw byte tap per RTT up-channel.
//!
//! Captures every non-empty hardware RTT read *before* built-in decoding so
//! live operators, `HLREC v3` recording (`LiveRunIngestor`), and `KIND_BYTES`
//! subscribers receive lossless raw bytes with probe-thread capture timestamps
//! regardless of whether the channel uses `text`, `struct`, `systemview`, or `raw`.

use std::collections::VecDeque;

/// Maximum raw RTT chunks retained per up-channel (~4 MiB worst-case at 8 KiB/chunk).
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

/// One timestamped raw byte chunk captured from an RTT up-channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTapChunk {
    pub channel: u32,
    pub byte_offset: u64,
    pub host_capture_ns: i64,
    pub bytes: Vec<u8>,
}

/// Shared contract for bounded offset-indexed byte rings (hardware RTT raw tap
/// and external byte streams).
pub trait ByteChunkRecord: Clone {
    fn byte_offset(&self) -> u64;
    fn payload_len(&self) -> usize;
    fn slice_suffix(&self, skip: usize, new_offset: u64) -> Self;
}

impl ByteChunkRecord for RawTapChunk {
    fn byte_offset(&self) -> u64 {
        self.byte_offset
    }

    fn payload_len(&self) -> usize {
        self.bytes.len()
    }

    fn slice_suffix(&self, skip: usize, new_offset: u64) -> Self {
        Self {
            channel: self.channel,
            byte_offset: new_offset,
            host_capture_ns: self.host_capture_ns,
            bytes: self.bytes[skip..].to_vec(),
        }
    }
}

/// Read chunks covering bytes at or after `since_offset`, slicing any partially
/// overlapping leading chunk and preserving exact byte-offset gaps from eviction.
pub fn read_byte_chunks_since<T: ByteChunkRecord>(
    chunks: &VecDeque<T>,
    since_offset: u64,
    limit: usize,
) -> (Vec<T>, u64) {
    let cap = limit.max(1);
    let mut out = Vec::new();
    let mut next = since_offset;
    for chunk in chunks {
        let start = chunk.byte_offset();
        let chunk_end = start.saturating_add(chunk.payload_len() as u64);
        if chunk_end <= since_offset {
            continue;
        }
        if start < since_offset {
            let skip = (since_offset - start) as usize;
            out.push(chunk.slice_suffix(skip, since_offset));
        } else {
            out.push(chunk.clone());
        }
        next = chunk_end;
        if out.len() >= cap {
            break;
        }
    }
    (out, next)
}

#[derive(Default)]
pub(crate) struct RawTapRing {
    chunks: VecDeque<RawTapChunk>,
    total_bytes: u64,
    dropped_chunks: u64,
}

impl RawTapRing {
    pub(crate) fn push(&mut self, channel: u32, host_capture_ns: i64, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let byte_offset = self.total_bytes;
        self.total_bytes = self.total_bytes.saturating_add(bytes.len() as u64);
        if self.chunks.len() == RAW_TAP_MAX_CHUNKS {
            self.chunks.pop_front();
            self.dropped_chunks = self.dropped_chunks.saturating_add(1);
        }
        self.chunks.push_back(RawTapChunk {
            channel,
            byte_offset,
            host_capture_ns,
            bytes,
        });
    }

    pub(crate) fn tail(&self) -> u64 {
        self.total_bytes
    }

    /// Read chunks covering bytes at or after `since_offset`, preserving exact
    /// byte offsets so gaps from ring eviction are visible to subscribers.
    pub(crate) fn read_since(&self, since_offset: u64, limit: usize) -> (Vec<RawTapChunk>, u64) {
        read_byte_chunks_since(&self.chunks, since_offset, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_tap_preserves_offsets_partial_slices_and_eviction_gaps() {
        let mut ring = RawTapRing::default();
        ring.push(0, 1000, b"hello ".to_vec());
        ring.push(0, 2000, b"world".to_vec());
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
        let mut wrap = RawTapRing::default();
        for i in 0..(RAW_TAP_MAX_CHUNKS as u64 + 4) {
            wrap.push(1, i as i64 * 10, vec![i as u8; 4]);
        }
        let (after_wrap, end) = wrap.read_since(0, 2);
        assert_eq!(after_wrap.len(), 2);
        assert_eq!(after_wrap[0].byte_offset, 16);
        assert_eq!(end, 24);
    }
}
