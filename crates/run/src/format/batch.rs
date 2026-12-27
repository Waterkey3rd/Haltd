//! Binary lossless encoding for `TAG_BATCH` frames in `HLREC\x003\n`.

use crate::types::{Batch, Revision, RunError, RunResult, SamplePoint, SampleValue, SourceId};

const BATCH_HEADER_LEN: usize = 20;
const SAMPLE_ENTRY_LEN: usize = 34;

#[derive(Clone, Debug)]
pub(crate) struct StoredBatch {
    pub revision: Revision,
    pub batch: Batch,
}

pub(crate) fn encode_batch(revision: Revision, batch: &Batch) -> Vec<u8> {
    let mut out = Vec::with_capacity(BATCH_HEADER_LEN + batch.samples.len() * SAMPLE_ENTRY_LEN);
    out.extend_from_slice(&batch.source_id.0.to_le_bytes());
    out.extend_from_slice(&batch.schema_rev.to_le_bytes());
    out.extend_from_slice(&(batch.samples.len() as u32).to_le_bytes());
    out.extend_from_slice(&revision.0.to_le_bytes());
    for s in &batch.samples {
        out.extend_from_slice(&s.source_seq.to_le_bytes());
        out.extend_from_slice(&s.host_capture_ns.to_le_bytes());
        match s.raw_tick {
            Some(tick) => {
                out.push(1);
                out.extend_from_slice(&tick.to_le_bytes());
            }
            None => {
                out.push(0);
                out.extend_from_slice(&0u64.to_le_bytes());
            }
        }
        match s.value {
            SampleValue::Value(v) => {
                out.push(0);
                out.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            SampleValue::Missing => {
                out.push(1);
                out.extend_from_slice(&0u64.to_le_bytes());
            }
            SampleValue::Invalid => {
                out.push(2);
                out.extend_from_slice(&0u64.to_le_bytes());
            }
        }
    }
    out
}

pub(crate) fn decode_batch(payload: &[u8]) -> RunResult<StoredBatch> {
    if payload.len() < BATCH_HEADER_LEN {
        return Err(RunError::CorruptFrame(
            "batch frame header too short".into(),
        ));
    }
    let source_id = SourceId(u32::from_le_bytes([
        payload[0], payload[1], payload[2], payload[3],
    ]));
    let schema_rev = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let count = u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]) as usize;
    let revision = Revision(u64::from_le_bytes([
        payload[12],
        payload[13],
        payload[14],
        payload[15],
        payload[16],
        payload[17],
        payload[18],
        payload[19],
    ]));
    let expected = count
        .checked_mul(SAMPLE_ENTRY_LEN)
        .and_then(|n| n.checked_add(BATCH_HEADER_LEN))
        .ok_or_else(|| RunError::CorruptFrame("batch size overflow".into()))?;
    if payload.len() != expected {
        return Err(RunError::CorruptFrame(format!(
            "batch frame expected {expected} bytes, got {}",
            payload.len()
        )));
    }

    let mut samples = Vec::with_capacity(count);
    for entry in payload[BATCH_HEADER_LEN..]
        .as_chunks::<SAMPLE_ENTRY_LEN>()
        .0
    {
        let source_seq = u64::from_le_bytes([
            entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
        ]);
        let host_capture_ns = i64::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11], entry[12], entry[13], entry[14], entry[15],
        ]);
        let raw_tick = match entry[16] {
            0 => None,
            1 => Some(u64::from_le_bytes([
                entry[17], entry[18], entry[19], entry[20], entry[21], entry[22], entry[23],
                entry[24],
            ])),
            other => {
                return Err(RunError::CorruptFrame(format!(
                    "invalid raw_tick flag {other}"
                )));
            }
        };
        let bits = u64::from_le_bytes([
            entry[26], entry[27], entry[28], entry[29], entry[30], entry[31], entry[32], entry[33],
        ]);
        let value = match entry[25] {
            0 => SampleValue::Value(f64::from_bits(bits)),
            1 => SampleValue::Missing,
            2 => SampleValue::Invalid,
            other => {
                return Err(RunError::CorruptFrame(format!(
                    "invalid sample value kind {other}"
                )));
            }
        };
        samples.push(SamplePoint {
            source_seq,
            host_capture_ns,
            raw_tick,
            value,
        });
    }
    Ok(StoredBatch {
        revision,
        batch: Batch {
            source_id,
            schema_rev,
            samples,
        },
    })
}
