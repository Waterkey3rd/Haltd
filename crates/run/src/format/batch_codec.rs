//! Lossless compressed encoding for `TAG_BATCH_COMPRESSED` (Tag 12) in `HLREC\x003\n`.
//!
//! Encapsulates delta-of-delta timestamps, contiguous/delta sequence numbers,
//! optional `raw_tick` bitmasks, optional value-kind tags, and Gorilla XOR `f64`
//! compression (bit-exact for `-0.0`, subnormals, and NaN payloads).
//!
//! Why: Live 10-channel x 1 kHz streaming wrote ~37.3 B/sample (~650 MiB / 30 min)
//! with fixed 34 B raw entries. Embedded signals have monotonic `source_seq` (+1),
//! steady host timestamps, absent `raw_tick`, and smooth `f32`-origin values;
//! packing them cuts disk volume 4–6x with zero external crates and >200 MiB/s
//! decode speed, while automatically falling back to raw `TAG_BATCH` (Tag 3)
//! whenever a batch does not shrink.

use crate::types::{Batch, Revision, RunError, RunResult, SamplePoint, SampleValue, SourceId};

const COMP_HEADER_LEN: usize = 21;
const FLAG_SEQ_CONTIGUOUS: u8 = 1 << 0;
const FLAG_HAS_RAW_TICK: u8 = 1 << 1;
const FLAG_HAS_NON_VALUE: u8 = 1 << 2;

struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn with_capacity(bytes: usize) -> Self {
        Self {
            buf: Vec::with_capacity(bytes),
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, value: u64, count: u32) {
        debug_assert!(count <= 64);
        if count == 0 {
            return;
        }
        if count == 64 {
            self.write_bits(value >> 32, 32);
            self.write_bits(value & 0xFFFF_FFFF, 32);
            return;
        }
        let masked = value & ((1u64 << count) - 1);
        let free = 64 - self.bits;
        if count < free {
            self.acc |= masked << (free - count);
            self.bits += count;
        } else {
            let overflow = count - free;
            self.acc |= masked >> overflow;
            self.buf.extend_from_slice(&self.acc.to_be_bytes());
            self.acc = if overflow == 0 {
                0
            } else {
                masked << (64 - overflow)
            };
            self.bits = overflow;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        let full_bytes = self.bits.div_ceil(8) as usize;
        if full_bytes > 0 {
            let bytes = self.acc.to_be_bytes();
            self.buf.extend_from_slice(&bytes[..full_bytes]);
        }
        self.buf
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    acc: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        while self.bits <= 56 && self.byte_pos < self.data.len() {
            self.acc |= u64::from(self.data[self.byte_pos]) << (56 - self.bits);
            self.byte_pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, count: u32) -> RunResult<u64> {
        debug_assert!(count <= 64);
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            let lo_bits = count - 32;
            let hi = self.read_bits(32)?;
            let lo = self.read_bits(lo_bits)?;
            return Ok((hi << lo_bits) | lo);
        }
        if self.bits < count {
            self.refill();
            if self.bits < count {
                return Err(RunError::CorruptFrame(
                    "truncated compressed batch bitstream".into(),
                ));
            }
        }
        let val = self.acc >> (64 - count);
        self.acc <<= count;
        self.bits -= count;
        Ok(val)
    }

    #[inline]
    fn read_bit(&mut self) -> RunResult<u64> {
        self.read_bits(1)
    }
}

#[inline]
fn sign_extend(val: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val << shift) as i64) >> shift
}

#[inline]
fn write_dod(w: &mut BitWriter, dod: i64) {
    if dod == 0 {
        w.write_bits(0, 1);
    } else if (-64..=63).contains(&dod) {
        w.write_bits(0b10, 2);
        w.write_bits(dod as u64, 7);
    } else if (-2048..=2047).contains(&dod) {
        w.write_bits(0b110, 3);
        w.write_bits(dod as u64, 12);
    } else if (-131_072..=131_071).contains(&dod) {
        w.write_bits(0b1110, 4);
        w.write_bits(dod as u64, 18);
    } else if (-8_388_608..=8_388_607).contains(&dod) {
        // Covers USB FS/HS host polling jitter (±8.38 ms) without falling back to raw 64-bit.
        w.write_bits(0b11110, 5);
        w.write_bits(dod as u64, 24);
    } else {
        w.write_bits(0b11111, 5);
        w.write_bits(dod as u64, 64);
    }
}

#[inline]
fn read_dod(r: &mut BitReader<'_>) -> RunResult<i64> {
    if r.read_bit()? == 0 {
        Ok(0)
    } else if r.read_bit()? == 0 {
        Ok(sign_extend(r.read_bits(7)?, 7))
    } else if r.read_bit()? == 0 {
        Ok(sign_extend(r.read_bits(12)?, 12))
    } else if r.read_bit()? == 0 {
        Ok(sign_extend(r.read_bits(18)?, 18))
    } else if r.read_bit()? == 0 {
        Ok(sign_extend(r.read_bits(24)?, 24))
    } else {
        Ok(r.read_bits(64)? as i64)
    }
}

fn write_u64_delta(w: &mut BitWriter, delta: u64) {
    if delta == 1 {
        w.write_bits(0, 1);
    } else if delta < 128 {
        w.write_bits(0b10, 2);
        w.write_bits(delta, 7);
    } else if delta < 65_536 {
        w.write_bits(0b110, 3);
        w.write_bits(delta, 16);
    } else {
        w.write_bits(0b111, 3);
        w.write_bits(delta, 64);
    }
}

fn read_u64_delta(r: &mut BitReader<'_>) -> RunResult<u64> {
    if r.read_bit()? == 0 {
        Ok(1)
    } else if r.read_bit()? == 0 {
        r.read_bits(7)
    } else if r.read_bit()? == 0 {
        r.read_bits(16)
    } else {
        r.read_bits(64)
    }
}

fn write_gorilla_f64_stream(w: &mut BitWriter, samples: &[SamplePoint]) {
    let mut prev_bits = 0u64;
    let mut has_first = false;
    let mut prev_leading = 0u32;
    let mut prev_trailing = 0u32;
    let mut prev_valid = false;
    for s in samples {
        let SampleValue::Value(v) = s.value else {
            continue;
        };
        let bits = v.to_bits();
        if !has_first {
            w.write_bits(bits, 64);
            prev_bits = bits;
            has_first = true;
            continue;
        }
        let xor = bits ^ prev_bits;
        if xor == 0 {
            w.write_bits(0, 1);
        } else {
            w.write_bits(1, 1);
            let leading = xor.leading_zeros().min(31);
            let trailing = xor.trailing_zeros();
            if prev_valid && leading >= prev_leading && trailing >= prev_trailing {
                let len = 64 - prev_leading - prev_trailing;
                w.write_bits(0, 1);
                w.write_bits(xor >> prev_trailing, len);
            } else {
                let len = 64 - leading - trailing;
                w.write_bits(1, 1);
                w.write_bits(u64::from(leading), 5);
                w.write_bits(u64::from(len - 1), 6);
                w.write_bits(xor >> trailing, len);
                prev_leading = leading;
                prev_trailing = trailing;
                prev_valid = true;
            }
        }
        prev_bits = bits;
    }
}

fn read_gorilla_f64_stream(r: &mut BitReader<'_>, value_count: usize) -> RunResult<Vec<f64>> {
    let mut out = Vec::with_capacity(value_count);
    if value_count == 0 {
        return Ok(out);
    }
    let mut prev_bits = r.read_bits(64)?;
    out.push(f64::from_bits(prev_bits));
    let mut prev_leading = 0u32;
    let mut prev_trailing = 0u32;
    let mut prev_valid = false;
    for _ in 1..value_count {
        if r.read_bit()? != 0 {
            if r.read_bit()? == 0 {
                if !prev_valid {
                    return Err(RunError::CorruptFrame(
                        "corrupt Gorilla stream: reused window before init".into(),
                    ));
                }
                let len = 64 - prev_leading - prev_trailing;
                let meaningful = r.read_bits(len)?;
                prev_bits ^= meaningful << prev_trailing;
            } else {
                let leading = r.read_bits(5)? as u32;
                let len = (r.read_bits(6)? as u32) + 1;
                if leading + len > 64 {
                    return Err(RunError::CorruptFrame(
                        "corrupt Gorilla stream: bit window exceeds 64 bits".into(),
                    ));
                }
                let trailing = 64 - leading - len;
                let meaningful = r.read_bits(len)?;
                prev_bits ^= meaningful << trailing;
                prev_leading = leading;
                prev_trailing = trailing;
                prev_valid = true;
            }
        }
        out.push(f64::from_bits(prev_bits));
    }
    Ok(out)
}

pub(crate) fn encode_batch_compressed(revision: Revision, batch: &Batch) -> Vec<u8> {
    let n = batch.samples.len();
    let seq_contiguous = n <= 1
        || batch
            .samples
            .windows(2)
            .all(|pair| pair[1].source_seq == pair[0].source_seq.wrapping_add(1));
    let has_raw_tick = batch.samples.iter().any(|s| s.raw_tick.is_some());
    let has_non_value = batch
        .samples
        .iter()
        .any(|s| !matches!(s.value, SampleValue::Value(_)));

    let mut flags = 0u8;
    if seq_contiguous {
        flags |= FLAG_SEQ_CONTIGUOUS;
    }
    if has_raw_tick {
        flags |= FLAG_HAS_RAW_TICK;
    }
    if has_non_value {
        flags |= FLAG_HAS_NON_VALUE;
    }

    let mut out = Vec::with_capacity(COMP_HEADER_LEN + n * 8 + 32);
    out.extend_from_slice(&batch.source_id.0.to_le_bytes());
    out.extend_from_slice(&batch.schema_rev.to_le_bytes());
    out.extend_from_slice(&(n as u32).to_le_bytes());
    out.extend_from_slice(&revision.0.to_le_bytes());
    out.push(flags);
    if n == 0 {
        return out;
    }

    let mut w = BitWriter::with_capacity(n * 8 + 24);
    // 1. source_seq
    let mut prev_seq = batch.samples[0].source_seq;
    w.write_bits(prev_seq, 64);
    if !seq_contiguous {
        for s in &batch.samples[1..] {
            write_u64_delta(&mut w, s.source_seq.wrapping_sub(prev_seq));
            prev_seq = s.source_seq;
        }
    }

    // 2. host_capture_ns (t0 + compact dt1 + Gorilla DoD)
    w.write_bits(batch.samples[0].host_capture_ns as u64, 64);
    if n >= 2 {
        let mut prev_dt = batch.samples[1]
            .host_capture_ns
            .wrapping_sub(batch.samples[0].host_capture_ns);
        if (-8_388_608..=8_388_607).contains(&prev_dt) {
            w.write_bits(0, 1);
            w.write_bits(prev_dt as u64, 24);
        } else {
            w.write_bits(1, 1);
            w.write_bits(prev_dt as u64, 64);
        }
        let mut prev_t = batch.samples[1].host_capture_ns;
        for s in &batch.samples[2..] {
            let dt = s.host_capture_ns.wrapping_sub(prev_t);
            write_dod(&mut w, dt.wrapping_sub(prev_dt));
            prev_t = s.host_capture_ns;
            prev_dt = dt;
        }
    }

    // 3. optional raw_tick presence mask + DoD ticks
    if has_raw_tick {
        let mut tick_idx = 0usize;
        let mut prev_tick = 0u64;
        let mut prev_dt = 0i64;
        for s in &batch.samples {
            match s.raw_tick {
                None => w.write_bits(0, 1),
                Some(tick) => {
                    w.write_bits(1, 1);
                    if tick_idx == 0 {
                        w.write_bits(tick, 64);
                    } else if tick_idx == 1 {
                        prev_dt = tick.wrapping_sub(prev_tick) as i64;
                        w.write_bits(prev_dt as u64, 64);
                    } else {
                        let dt = tick.wrapping_sub(prev_tick) as i64;
                        write_dod(&mut w, dt.wrapping_sub(prev_dt));
                        prev_dt = dt;
                    }
                    prev_tick = tick;
                    tick_idx += 1;
                }
            }
        }
    }

    // 4. value kind tags (only if Missing/Invalid present) + Gorilla f64 stream
    if has_non_value {
        for s in &batch.samples {
            let tag = match s.value {
                SampleValue::Value(_) => 0u64,
                SampleValue::Missing => 1,
                SampleValue::Invalid => 2,
            };
            w.write_bits(tag, 2);
        }
    }
    write_gorilla_f64_stream(&mut w, &batch.samples);
    out.extend_from_slice(&w.finish());
    out
}

/// Upper bound on samples per compressed batch frame to prevent OOM DoS on corrupt headers.
const MAX_COMPRESSED_BATCH_SAMPLES: usize = 4_000_000;

pub(crate) fn decode_batch_compressed(payload: &[u8]) -> RunResult<super::StoredBatch> {
    if payload.len() < COMP_HEADER_LEN {
        return Err(RunError::CorruptFrame(
            "compressed batch frame header too short".into(),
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
    let flags = payload[20];
    let unknown_flags = flags & !(FLAG_SEQ_CONTIGUOUS | FLAG_HAS_RAW_TICK | FLAG_HAS_NON_VALUE);
    if unknown_flags != 0 {
        return Err(RunError::CorruptFrame(format!(
            "unsupported compressed batch flags {flags:#x}"
        )));
    }
    if count == 0 {
        return Ok(super::StoredBatch {
            revision,
            batch: Batch {
                source_id,
                schema_rev,
                samples: Vec::new(),
            },
        });
    }

    // Validate `count` against actual payload bit budget BEFORE allocating
    // vectors so a malformed header with `count = u32::MAX` cannot OOM-abort.
    let remaining_bits = (payload.len() - COMP_HEADER_LEN).saturating_mul(8);
    // Beyond the initial 64-bit seq + 64-bit timestamp, each additional sample
    // consumes at least 1 bit in timestamps and 1 bit in Gorilla values.
    let max_possible = remaining_bits.saturating_sub(128) / 2 + 2;
    if count > MAX_COMPRESSED_BATCH_SAMPLES || count > max_possible {
        return Err(RunError::CorruptFrame(format!(
            "compressed batch sample count {count} exceeds payload capacity ({} bytes)",
            payload.len()
        )));
    }

    let mut r = BitReader::new(&payload[COMP_HEADER_LEN..]);
    let seq_contiguous = flags & FLAG_SEQ_CONTIGUOUS != 0;
    let has_raw_tick = flags & FLAG_HAS_RAW_TICK != 0;
    let has_non_value = flags & FLAG_HAS_NON_VALUE != 0;

    // 1. source_seq
    let mut seqs = Vec::with_capacity(count);
    let mut prev_seq = r.read_bits(64)?;
    seqs.push(prev_seq);
    if seq_contiguous {
        for _ in 1..count {
            prev_seq = prev_seq.wrapping_add(1);
            seqs.push(prev_seq);
        }
    } else {
        for _ in 1..count {
            prev_seq = prev_seq.wrapping_add(read_u64_delta(&mut r)?);
            seqs.push(prev_seq);
        }
    }

    // 2. host_capture_ns
    let mut times = Vec::with_capacity(count);
    let mut prev_t = r.read_bits(64)? as i64;
    times.push(prev_t);
    if count >= 2 {
        let mut prev_dt = if r.read_bit()? == 0 {
            sign_extend(r.read_bits(24)?, 24)
        } else {
            r.read_bits(64)? as i64
        };
        prev_t = prev_t.wrapping_add(prev_dt);
        times.push(prev_t);
        for _ in 2..count {
            let dod = read_dod(&mut r)?;
            prev_dt = prev_dt.wrapping_add(dod);
            prev_t = prev_t.wrapping_add(prev_dt);
            times.push(prev_t);
        }
    }

    // 3. raw_tick
    let mut ticks = vec![None; count];
    if has_raw_tick {
        let mut tick_idx = 0usize;
        let mut prev_tick = 0u64;
        let mut prev_dt = 0i64;
        for slot in &mut ticks {
            if r.read_bit()? != 0 {
                let tick = if tick_idx == 0 {
                    r.read_bits(64)?
                } else if tick_idx == 1 {
                    prev_dt = r.read_bits(64)? as i64;
                    prev_tick.wrapping_add(prev_dt as u64)
                } else {
                    let dod = read_dod(&mut r)?;
                    prev_dt = prev_dt.wrapping_add(dod);
                    prev_tick.wrapping_add(prev_dt as u64)
                };
                prev_tick = tick;
                tick_idx += 1;
                *slot = Some(tick);
            }
        }
    }

    // 4. value tags + Gorilla f64 stream
    let mut kinds = Vec::new();
    let value_count = if has_non_value {
        kinds.reserve_exact(count);
        let mut vc = 0usize;
        for _ in 0..count {
            let tag = r.read_bits(2)? as u8;
            if tag > 2 {
                return Err(RunError::CorruptFrame(format!(
                    "invalid compressed sample value kind {tag}"
                )));
            }
            if tag == 0 {
                vc += 1;
            }
            kinds.push(tag);
        }
        vc
    } else {
        count
    };
    let values = read_gorilla_f64_stream(&mut r, value_count)?;
    let mut val_iter = values.into_iter();
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        let value = if has_non_value {
            match kinds[i] {
                0 => SampleValue::Value(val_iter.next().ok_or_else(|| {
                    RunError::CorruptFrame("compressed value stream underflow".into())
                })?),
                1 => SampleValue::Missing,
                _ => SampleValue::Invalid,
            }
        } else {
            SampleValue::Value(val_iter.next().ok_or_else(|| {
                RunError::CorruptFrame("compressed value stream underflow".into())
            })?)
        };
        samples.push(SamplePoint {
            source_seq: seqs[i],
            host_capture_ns: times[i],
            raw_tick: ticks[i],
            value,
        });
    }

    Ok(super::StoredBatch {
        revision,
        batch: Batch {
            source_id,
            schema_rev,
            samples,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::batch::{decode_batch, encode_batch};

    fn assert_matches_reference(rev: Revision, batch: &Batch) -> Vec<u8> {
        let raw_dec = decode_batch(&encode_batch(rev, batch)).expect("reference raw decode");
        let comp = encode_batch_compressed(rev, batch);
        let comp_dec = decode_batch_compressed(&comp).expect("compressed decode");
        assert_eq!(comp_dec.revision, raw_dec.revision);
        assert_eq!(comp_dec.batch.source_id, raw_dec.batch.source_id);
        assert_eq!(comp_dec.batch.schema_rev, raw_dec.batch.schema_rev);
        assert_eq!(comp_dec.batch.samples.len(), raw_dec.batch.samples.len());
        for (a, b) in comp_dec.batch.samples.iter().zip(&raw_dec.batch.samples) {
            assert_eq!(a.source_seq, b.source_seq);
            assert_eq!(a.host_capture_ns, b.host_capture_ns);
            assert_eq!(a.raw_tick, b.raw_tick);
            match (a.value, b.value) {
                (SampleValue::Value(va), SampleValue::Value(vb)) => {
                    assert_eq!(va.to_bits(), vb.to_bits(), "bit mismatch {va} vs {vb}");
                }
                (va, vb) => assert_eq!(va, vb),
            }
        }
        comp
    }

    #[test]
    fn differential_roundtrip_preserves_extremes_special_floats_ticks_and_gaps() {
        // Empty, 1-sample, special IEEE-754 bits, mixed raw_tick, gaps, Missing/Invalid
        let cases = [
            Batch {
                source_id: SourceId(1),
                schema_rev: 1,
                samples: vec![],
            },
            Batch {
                source_id: SourceId(2),
                schema_rev: 3,
                samples: vec![SamplePoint {
                    source_seq: u64::MAX,
                    host_capture_ns: i64::MIN,
                    raw_tick: Some(42),
                    value: SampleValue::Value(-0.0),
                }],
            },
            Batch {
                source_id: SourceId(3),
                schema_rev: 2,
                samples: vec![
                    SamplePoint {
                        source_seq: 10,
                        host_capture_ns: 1_700_000_000_000_000_000,
                        raw_tick: Some(1000),
                        value: SampleValue::Value(f64::from_bits(1)),
                    },
                    SamplePoint {
                        source_seq: 15, // gap (+5)
                        host_capture_ns: 1_700_000_000_001_000_000,
                        raw_tick: None,
                        value: SampleValue::Missing,
                    },
                    SamplePoint {
                        source_seq: 100_000, // large gap
                        host_capture_ns: 1_700_000_000_002_000_123,
                        raw_tick: Some(2000),
                        value: SampleValue::Value(f64::from_bits(0x7ff8_0000_0000_1234)),
                    },
                    SamplePoint {
                        source_seq: 100_001,
                        host_capture_ns: 1_700_000_000_003_000_000,
                        raw_tick: Some(3005),
                        value: SampleValue::Invalid,
                    },
                    SamplePoint {
                        source_seq: u64::MAX,
                        host_capture_ns: i64::MAX,
                        raw_tick: Some(u64::MAX),
                        value: SampleValue::Value(f64::INFINITY),
                    },
                ],
            },
        ];
        for (i, b) in cases.iter().enumerate() {
            assert_matches_reference(Revision(i as u64 + 1), b);
        }
    }

    #[test]
    fn compresses_live_embedded_hss_batches_at_least_4x_smaller_than_raw() {
        // Simulate 40-sample live ingest batch @ 1 kHz (smooth f32 sine + minor jitter)
        let samples: Vec<SamplePoint> = (0..40u64)
            .map(|i| SamplePoint {
                source_seq: 10_000 + i,
                host_capture_ns: 1_798_438_000_000_000_000
                    + (i as i64) * 1_000_000
                    + ((i % 3) as i64) * 12,
                raw_tick: None,
                value: SampleValue::finite(f64::from((i as f32 * 0.05).sin() * 12.5)),
            })
            .collect();
        let batch = Batch {
            source_id: SourceId(1),
            schema_rev: 1,
            samples,
        };
        let raw_len = encode_batch(Revision(1), &batch).len();
        let comp = assert_matches_reference(Revision(1), &batch);
        assert!(
            comp.len() * 4 < raw_len,
            "expected >4x compression on 40-sample f32 HSS batch: comp={} B vs raw={} B",
            comp.len(),
            raw_len
        );
    }

    #[test]
    fn rejects_crafted_compressed_batch_allocation_bomb_without_oom() {
        let mut payload = vec![0u8; COMP_HEADER_LEN + 4];
        payload[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        let err = decode_batch_compressed(&payload).unwrap_err();
        assert!(matches!(err, RunError::CorruptFrame(_)), "{err:?}");
    }
}
