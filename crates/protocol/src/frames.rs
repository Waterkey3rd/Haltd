//! Canonical 8-byte-aligned binary frame codecs shared across daemon WS, Rust plugins, and tests.
//!
//! Layout invariants (little-endian):
//! - `KIND_SAMPLES` (kind=1, ver=2):
//!   - 8 B frame header: `[u8 kind=1, u8 ver=2, u16 blocks, u32 seq]`
//!   - per block: 24 B header `[u32 series_id, u32 count, i64 first_t_ns, u32 dropped, u32 flags]`
//!     followed by 8 B-aligned `i64 t_ns[count]` and `f64 values[count]`.
//! - `KIND_BYTES` (kind=8, ver=2):
//!   - 32 B frame header: `[u8 kind=8, u8 ver=2, u16 flags, u32 channel, u64 byte_offset,
//!     i64 t_ns, u32 clock_epoch, u32 len]` followed by `u8 payload[len]`.

use crate::wire::{KIND_BYTES, KIND_SAMPLES, WIRE_VERSION};

/// Frame/block flag: sample timestamps are absolute host nanoseconds rather than origin-relative.
pub const SAMPLE_FLAG_ABSOLUTE_TIME: u32 = 1 << 0;
/// Frame/block flag: block carries derived operator output (never raw hardware evidence).
pub const SAMPLE_FLAG_DERIVED: u32 = 1 << 1;

/// Byte-frame flag: `t_ns` is absolute host nanoseconds rather than origin-relative.
pub const BYTES_FLAG_ABSOLUTE_TIME: u16 = 1 << 0;
/// Byte-frame flag: chunk ends on a driver/source read boundary.
pub const BYTES_FLAG_READ_BOUNDARY: u16 = 1 << 1;
/// New incarnation of a previously subscribed byte channel.
pub const BYTES_FLAG_RESET: u16 = 1 << 2;

pub const SAMPLES_FRAME_HDR_LEN: usize = 8;
pub const SAMPLES_BLOCK_HDR_LEN: usize = 24;
pub const BYTES_FRAME_HDR_LEN: usize = 32;

/// One decoded or encodable scalar sample block inside a `KIND_SAMPLES` frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SampleBlock<'a> {
    pub series_id: u32,
    pub dropped: u32,
    pub flags: u32,
    pub t_ns: &'a [i64],
    pub values: &'a [f64],
}

/// Owned decoded block from [`decode_samples_frame`].
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedSampleBlock {
    pub series_id: u32,
    pub dropped: u32,
    pub flags: u32,
    pub t_ns: Vec<i64>,
    pub values: Vec<f64>,
}

/// Decoded `KIND_SAMPLES` wire v2 frame.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedSamplesFrame {
    pub seq: u32,
    pub blocks: Vec<DecodedSampleBlock>,
}

/// Decoded or encodable `KIND_BYTES` wire v2 frame (zero-copy slice view).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BytesFrame<'a> {
    pub flags: u16,
    pub channel: u32,
    pub byte_offset: u64,
    pub t_ns: i64,
    pub clock_epoch: u32,
    pub payload: &'a [u8],
}

/// Encode one or more scalar blocks into a strictly 8-byte-aligned `KIND_SAMPLES` v2 frame.
///
/// Timestamps are shifted by `origin_ns` (pass `0` for already-relative or absolute frames).
pub fn encode_samples_frame(seq: u32, origin_ns: i64, blocks: &[SampleBlock<'_>]) -> Vec<u8> {
    let valid_blocks: Vec<&SampleBlock<'_>> = blocks
        .iter()
        .filter(|b| !b.t_ns.is_empty() && b.t_ns.len() == b.values.len())
        .take(u16::MAX as usize)
        .collect();
    let total_samples: usize = valid_blocks.iter().map(|b| b.t_ns.len()).sum();
    let cap =
        SAMPLES_FRAME_HDR_LEN + valid_blocks.len() * SAMPLES_BLOCK_HDR_LEN + total_samples * 16;
    let mut frame = Vec::with_capacity(cap);
    frame.extend_from_slice(&[KIND_SAMPLES, WIRE_VERSION]);
    frame.extend_from_slice(&(valid_blocks.len() as u16).to_le_bytes());
    frame.extend_from_slice(&seq.to_le_bytes());
    for block in valid_blocks {
        let count = block.t_ns.len() as u32;
        let first = block.t_ns[0].saturating_sub(origin_ns);
        frame.extend_from_slice(&block.series_id.to_le_bytes());
        frame.extend_from_slice(&count.to_le_bytes());
        frame.extend_from_slice(&first.to_le_bytes());
        frame.extend_from_slice(&block.dropped.to_le_bytes());
        frame.extend_from_slice(&block.flags.to_le_bytes());
        debug_assert_eq!(frame.len() % 8, 0);
        for &t in block.t_ns {
            frame.extend_from_slice(&t.saturating_sub(origin_ns).to_le_bytes());
        }
        for &v in block.values {
            frame.extend_from_slice(&v.to_le_bytes());
        }
    }
    frame
}

/// Decode a `KIND_SAMPLES` v2 binary frame with strict bounds validation.
pub fn decode_samples_frame(bytes: &[u8]) -> Result<DecodedSamplesFrame, String> {
    if bytes.len() < SAMPLES_FRAME_HDR_LEN {
        return Err("KIND_SAMPLES frame shorter than 8-byte header".to_owned());
    }
    if bytes[0] != KIND_SAMPLES {
        return Err(format!(
            "expected KIND_SAMPLES ({KIND_SAMPLES}), got {}",
            bytes[0]
        ));
    }
    if bytes[1] < WIRE_VERSION {
        return Err(format!(
            "unsupported KIND_SAMPLES wire version {}",
            bytes[1]
        ));
    }
    let block_count = u16::from_le_bytes([bytes[2], bytes[3]]) as usize;
    let seq = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let mut offset = SAMPLES_FRAME_HDR_LEN;
    let mut blocks = Vec::with_capacity(block_count.min(256));
    for _ in 0..block_count {
        if offset + SAMPLES_BLOCK_HDR_LEN > bytes.len() {
            return Err("truncated KIND_SAMPLES block header".to_owned());
        }
        let series_id = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap_or([0; 4]));
        let count =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap_or([0; 4])) as usize;
        let dropped =
            u32::from_le_bytes(bytes[offset + 16..offset + 20].try_into().unwrap_or([0; 4]));
        let flags =
            u32::from_le_bytes(bytes[offset + 20..offset + 24].try_into().unwrap_or([0; 4]));
        offset += SAMPLES_BLOCK_HDR_LEN;
        let payload_bytes = count
            .checked_mul(16)
            .ok_or_else(|| "KIND_SAMPLES block size overflow".to_owned())?;
        if offset + payload_bytes > bytes.len() {
            return Err("truncated KIND_SAMPLES block payload".to_owned());
        }
        let mut t_ns = Vec::with_capacity(count);
        let mut values = Vec::with_capacity(count);
        let vals_start = offset + count * 8;
        for i in 0..count {
            let t_off = offset + i * 8;
            let v_off = vals_start + i * 8;
            t_ns.push(i64::from_le_bytes(
                bytes[t_off..t_off + 8].try_into().unwrap_or([0; 8]),
            ));
            values.push(f64::from_le_bytes(
                bytes[v_off..v_off + 8].try_into().unwrap_or([0; 8]),
            ));
        }
        offset += payload_bytes;
        blocks.push(DecodedSampleBlock {
            series_id,
            dropped,
            flags,
            t_ns,
            values,
        });
    }
    Ok(DecodedSamplesFrame { seq, blocks })
}

/// Encode an 8-byte-aligned `KIND_BYTES` v2 binary frame.
pub fn encode_bytes_frame(frame_data: BytesFrame<'_>) -> Vec<u8> {
    let len = frame_data.payload.len().min(u32::MAX as usize);
    let mut out = Vec::with_capacity(BYTES_FRAME_HDR_LEN + len);
    out.extend_from_slice(&[KIND_BYTES, WIRE_VERSION]);
    out.extend_from_slice(&frame_data.flags.to_le_bytes());
    out.extend_from_slice(&frame_data.channel.to_le_bytes());
    out.extend_from_slice(&frame_data.byte_offset.to_le_bytes());
    out.extend_from_slice(&frame_data.t_ns.to_le_bytes());
    out.extend_from_slice(&frame_data.clock_epoch.to_le_bytes());
    out.extend_from_slice(&(len as u32).to_le_bytes());
    debug_assert_eq!(out.len(), BYTES_FRAME_HDR_LEN);
    out.extend_from_slice(&frame_data.payload[..len]);
    out
}

/// Zero-copy decode of a `KIND_BYTES` v2 binary frame.
pub fn decode_bytes_frame(bytes: &[u8]) -> Result<BytesFrame<'_>, String> {
    if bytes.len() < BYTES_FRAME_HDR_LEN {
        return Err("KIND_BYTES frame shorter than 32-byte header".to_owned());
    }
    if bytes[0] != KIND_BYTES {
        return Err(format!(
            "expected KIND_BYTES ({KIND_BYTES}), got {}",
            bytes[0]
        ));
    }
    if bytes[1] < WIRE_VERSION {
        return Err(format!("unsupported KIND_BYTES wire version {}", bytes[1]));
    }
    let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
    let channel = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let byte_offset = u64::from_le_bytes(bytes[8..16].try_into().unwrap_or([0; 8]));
    let t_ns = i64::from_le_bytes(bytes[16..24].try_into().unwrap_or([0; 8]));
    let clock_epoch = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    let len = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]) as usize;
    let end = BYTES_FRAME_HDR_LEN
        .checked_add(len)
        .ok_or_else(|| "KIND_BYTES payload length overflow".to_owned())?;
    if end > bytes.len() {
        return Err("truncated KIND_BYTES payload".to_owned());
    }
    Ok(BytesFrame {
        flags,
        channel,
        byte_offset,
        t_ns,
        clock_epoch,
        payload: &bytes[BYTES_FRAME_HDR_LEN..end],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_frame_roundtrip_preserves_seq_dropped_flags_and_alignment() {
        let ts = [1_001_000i64, 1_002_000, 1_003_000];
        let vs = [1.25f64, -2.5, 3.75];
        let encoded = encode_samples_frame(
            42,
            1_000_000,
            &[SampleBlock {
                series_id: 7,
                dropped: 13,
                flags: SAMPLE_FLAG_DERIVED,
                t_ns: &ts,
                values: &vs,
            }],
        );
        assert_eq!(encoded.len() % 8, 0);
        let decoded = decode_samples_frame(&encoded).unwrap();
        assert_eq!(decoded.seq, 42);
        assert_eq!(decoded.blocks.len(), 1);
        assert_eq!(decoded.blocks[0].series_id, 7);
        assert_eq!(decoded.blocks[0].dropped, 13);
        assert_eq!(decoded.blocks[0].flags, SAMPLE_FLAG_DERIVED);
        assert_eq!(decoded.blocks[0].t_ns, vec![1_000, 2_000, 3_000]);
        assert_eq!(decoded.blocks[0].values, vs);
    }

    #[test]
    fn bytes_frame_roundtrip_is_8b_aligned_and_zero_copy() {
        let raw = b"\xAA\x55\x01\x02\x03";
        let frame = BytesFrame {
            flags: BYTES_FLAG_ABSOLUTE_TIME | BYTES_FLAG_READ_BOUNDARY,
            channel: 16,
            byte_offset: 1024,
            t_ns: 9_876_543_210,
            clock_epoch: 2,
            payload: raw,
        };
        let encoded = encode_bytes_frame(frame);
        assert_eq!(encoded.len(), BYTES_FRAME_HDR_LEN + raw.len());
        let decoded = decode_bytes_frame(&encoded).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn decode_samples_frame_rejects_malformed_and_truncated_inputs() {
        assert!(decode_samples_frame(&[1, 2, 0]).is_err());
        assert!(decode_samples_frame(&[99, WIRE_VERSION, 0, 0, 0, 0, 0, 0]).is_err());
        assert!(decode_samples_frame(&[KIND_SAMPLES, 1, 0, 0, 0, 0, 0, 0]).is_err());
        // Claims 1 block with no block header bytes.
        assert!(decode_samples_frame(&[KIND_SAMPLES, WIRE_VERSION, 1, 0, 0, 0, 0, 0]).is_err());
        // Valid header + block header claiming 2 samples, missing payload.
        let mut trunc_payload = vec![KIND_SAMPLES, WIRE_VERSION, 1, 0, 0, 0, 0, 0];
        trunc_payload.extend_from_slice(&7u32.to_le_bytes()); // series_id
        trunc_payload.extend_from_slice(&2u32.to_le_bytes()); // count = 2
        trunc_payload.extend_from_slice(&[0u8; 16]);
        assert!(decode_samples_frame(&trunc_payload).is_err());
        // Encoder silently drops empty or mismatched blocks.
        let empty = encode_samples_frame(
            1,
            0,
            &[
                SampleBlock {
                    series_id: 1,
                    dropped: 0,
                    flags: 0,
                    t_ns: &[],
                    values: &[],
                },
                SampleBlock {
                    series_id: 2,
                    dropped: 0,
                    flags: 0,
                    t_ns: &[10],
                    values: &[1.0, 2.0],
                },
            ],
        );
        let dec = decode_samples_frame(&empty).unwrap();
        assert_eq!(dec.seq, 1);
        assert!(dec.blocks.is_empty());
    }

    #[test]
    fn decode_bytes_frame_rejects_malformed_and_truncated_inputs() {
        assert!(decode_bytes_frame(&[KIND_BYTES; 8]).is_err());
        let mut wrong_kind = vec![0u8; BYTES_FRAME_HDR_LEN];
        wrong_kind[0] = KIND_SAMPLES;
        wrong_kind[1] = WIRE_VERSION;
        assert!(decode_bytes_frame(&wrong_kind).is_err());
        let mut old_ver = vec![0u8; BYTES_FRAME_HDR_LEN];
        old_ver[0] = KIND_BYTES;
        old_ver[1] = 1;
        assert!(decode_bytes_frame(&old_ver).is_err());
        let mut trunc = encode_bytes_frame(BytesFrame {
            flags: 0,
            channel: 16,
            byte_offset: 0,
            t_ns: 0,
            clock_epoch: 0,
            payload: b"hello",
        });
        trunc.pop();
        assert!(decode_bytes_frame(&trunc).is_err());
    }
}
