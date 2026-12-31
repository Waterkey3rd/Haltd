//! Raw byte streams shared by recording, live operators and transports.
use serde::{Deserialize, Serialize};
use std::{borrow::Borrow, collections::VecDeque};

/// Explicit time precision contract; never fabricate precision when unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TimeQuality {
    #[default]
    Unknown,
    HostCaptureOnly,
    TargetSynced {
        estimated_error_ns: u64,
    },
}

/// One raw stream chunk captured before any protocol decoding.
///
/// `byte_offset` is assigned monotonically per channel BEFORE any drop so
/// downstream decoders and readers can detect exact byte gaps across segments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteChunk {
    pub channel: u32,
    pub byte_offset: u64,
    pub host_capture_ns: i64,
    pub raw_tick: Option<u64>,
    pub clock_epoch: u64,
    pub time_quality: TimeQuality,
    /// True when this chunk marks the boundary of one driver read call.
    pub read_boundary: bool,
    pub bytes: Vec<u8>,
}

/// A read never invents an acquisition boundary or joins separate chunks.
pub fn read_byte_chunks_since<T: Borrow<ByteChunk>>(
    chunks: &VecDeque<T>,
    since: u64,
    limit: usize,
) -> (Vec<ByteChunk>, u64) {
    let mut next = since;
    let mut out = Vec::new();
    for item in chunks {
        let chunk = item.borrow();
        let end = chunk.byte_offset.saturating_add(chunk.bytes.len() as u64);
        if end <= since {
            continue;
        }
        if chunk.byte_offset < since {
            let skip = (since - chunk.byte_offset) as usize;
            out.push(ByteChunk {
                byte_offset: since,
                read_boundary: false,
                bytes: chunk.bytes[skip..].to_vec(),
                ..*chunk
            });
        } else {
            out.push(chunk.clone());
        }
        next = end;
        if out.len() >= limit.max(1) {
            break;
        }
    }
    (out, next)
}
