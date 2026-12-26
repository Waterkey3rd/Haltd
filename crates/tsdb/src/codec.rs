//! `HLREC\x002\n` lossless block codec: delta-of-delta timestamps + Gorilla XOR f64 values
//! with automatic raw SoA fallback when a block does not shrink.

use std::io;

pub const HLREC_MAGIC_V2: &[u8; 8] = b"HLREC\x002\n";
pub const TAG_SERIES: u8 = 1;
pub const TAG_SAMPLES: u8 = 2;
pub const TAG_EVENT: u8 = 3;
pub const TAG_SESSION_META: u8 = 4;
pub const TAG_CHECKPOINT: u8 = 5;

pub const CODEC_RAW_SOA: u8 = 0;
pub const CODEC_DOD_GORILLA: u8 = 1;

const SAMPLE_HEADER_LEN: usize = 12;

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
    fn read_bits(&mut self, count: u32) -> io::Result<u64> {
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
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated compressed sample bitstream",
                ));
            }
        }
        let val = self.acc >> (64 - count);
        self.acc <<= count;
        self.bits -= count;
        Ok(val)
    }

    #[inline]
    fn read_bit(&mut self) -> io::Result<u64> {
        self.read_bits(1)
    }
}

#[inline]
fn sign_extend(val: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((val << shift) as i64) >> shift
}

fn encode_dod_gorilla(times: &[i64], values: &[f64]) -> Vec<u8> {
    let n = times.len();
    if n == 0 {
        return Vec::new();
    }
    let mut w = BitWriter::with_capacity(n * 6 + 16);

    // Timestamps: t0 (64b), dt1 (64b if n >= 2), then Gorilla bucketed delta-of-delta.
    w.write_bits(times[0] as u64, 64);
    if n >= 2 {
        let mut prev_dt = times[1].wrapping_sub(times[0]);
        w.write_bits(prev_dt as u64, 64);
        let mut prev_t = times[1];
        for &t in &times[2..] {
            let dt = t.wrapping_sub(prev_t);
            let dod = dt.wrapping_sub(prev_dt);
            if dod == 0 {
                w.write_bits(0, 1);
            } else if (-64..=63).contains(&dod) {
                w.write_bits(0b10, 2);
                w.write_bits(dod as u64, 7);
            } else if (-256..=255).contains(&dod) {
                w.write_bits(0b110, 3);
                w.write_bits(dod as u64, 9);
            } else if (-2048..=2047).contains(&dod) {
                w.write_bits(0b1110, 4);
                w.write_bits(dod as u64, 12);
            } else if (-131_072..=131_071).contains(&dod) {
                w.write_bits(0b11110, 5);
                w.write_bits(dod as u64, 18);
            } else {
                w.write_bits(0b11111, 5);
                w.write_bits(dod as u64, 64);
            }
            prev_t = t;
            prev_dt = dt;
        }
    }

    // Values: first f64 raw, then Gorilla XOR with 6-bit (len - 1) encoding.
    let mut prev_bits = values[0].to_bits();
    w.write_bits(prev_bits, 64);
    let mut prev_leading = 0u32;
    let mut prev_trailing = 0u32;
    let mut prev_valid = false;
    for &v in &values[1..] {
        let bits = v.to_bits();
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

    w.finish()
}

fn decode_dod_gorilla(data: &[u8], count: usize) -> io::Result<(Vec<i64>, Vec<f64>)> {
    if count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut r = BitReader::new(data);
    let mut times = Vec::with_capacity(count);
    let mut prev_t = r.read_bits(64)? as i64;
    times.push(prev_t);
    if count >= 2 {
        let mut prev_dt = r.read_bits(64)? as i64;
        prev_t = prev_t.wrapping_add(prev_dt);
        times.push(prev_t);
        for _ in 2..count {
            let dod = if r.read_bit()? == 0 {
                0
            } else if r.read_bit()? == 0 {
                sign_extend(r.read_bits(7)?, 7)
            } else if r.read_bit()? == 0 {
                sign_extend(r.read_bits(9)?, 9)
            } else if r.read_bit()? == 0 {
                sign_extend(r.read_bits(12)?, 12)
            } else if r.read_bit()? == 0 {
                sign_extend(r.read_bits(18)?, 18)
            } else {
                r.read_bits(64)? as i64
            };
            prev_dt = prev_dt.wrapping_add(dod);
            prev_t = prev_t.wrapping_add(prev_dt);
            times.push(prev_t);
        }
    }

    let mut values = Vec::with_capacity(count);
    let mut prev_bits = r.read_bits(64)?;
    values.push(f64::from_bits(prev_bits));
    let mut prev_leading = 0u32;
    let mut prev_trailing = 0u32;
    let mut prev_valid = false;
    for _ in 1..count {
        if r.read_bit()? != 0 {
            if r.read_bit()? == 0 {
                if !prev_valid {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "corrupt Gorilla block: reused window before init",
                    ));
                }
                let len = 64 - prev_leading - prev_trailing;
                let meaningful = r.read_bits(len)?;
                prev_bits ^= meaningful << prev_trailing;
            } else {
                let leading = r.read_bits(5)? as u32;
                let len = (r.read_bits(6)? as u32) + 1;
                if leading + len > 64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "corrupt Gorilla block: bit window exceeds 64 bits",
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
        values.push(f64::from_bits(prev_bits));
    }

    Ok((times, values))
}

/// Encode a `TAG_SAMPLES` v2 payload, automatically falling back to raw SoA if compression does not shrink.
pub fn encode_samples_v2(series_id: u32, times: &[i64], values: &[f64]) -> Vec<u8> {
    debug_assert_eq!(times.len(), values.len());
    let count = times.len();
    let raw_bytes = count.saturating_mul(16);
    let compressed = encode_dod_gorilla(times, values);
    let use_compressed = count > 0 && compressed.len() < raw_bytes;

    let body_len = if use_compressed {
        compressed.len()
    } else {
        raw_bytes
    };
    let mut out = Vec::with_capacity(SAMPLE_HEADER_LEN + body_len);
    out.extend_from_slice(&series_id.to_le_bytes());
    out.extend_from_slice(&(count as u32).to_le_bytes());
    let codec = if use_compressed {
        CODEC_DOD_GORILLA
    } else {
        CODEC_RAW_SOA
    };
    out.extend_from_slice(&[codec, 0, 0, 0]);
    if use_compressed {
        out.extend_from_slice(&compressed);
    } else {
        for &t in times {
            out.extend_from_slice(&t.to_le_bytes());
        }
        for &v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

/// Decode a `TAG_SAMPLES` v2 payload into `(series_id, times, values)`.
pub fn decode_samples_v2(payload: &[u8]) -> io::Result<(u32, Vec<i64>, Vec<f64>)> {
    if payload.len() < SAMPLE_HEADER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "corrupt TAG_SAMPLES v2 frame: header shorter than 12 bytes",
        ));
    }
    let series_id = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let count = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
    let codec = payload[8];
    let body = &payload[SAMPLE_HEADER_LEN..];

    match codec {
        CODEC_RAW_SOA => {
            let expected = count.checked_mul(16).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "sample count overflow")
            })?;
            if body.len() != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "corrupt raw TAG_SAMPLES v2 frame: expected {expected} bytes, got {}",
                        body.len()
                    ),
                ));
            }
            let mid = count * 8;
            let mut times = Vec::with_capacity(count);
            let mut values = Vec::with_capacity(count);
            for chunk in body[..mid].as_chunks::<8>().0 {
                times.push(i64::from_le_bytes(*chunk));
            }
            for chunk in body[mid..].as_chunks::<8>().0 {
                values.push(f64::from_le_bytes(*chunk));
            }
            Ok((series_id, times, values))
        }
        CODEC_DOD_GORILLA => {
            let (times, values) = decode_dod_gorilla(body, count)?;
            Ok((series_id, times, values))
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported TAG_SAMPLES v2 codec {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_bit_exact(series_id: u32, times: &[i64], values: &[f64]) -> Vec<u8> {
        let encoded = encode_samples_v2(series_id, times, values);
        let (dec_id, dec_t, dec_v) = decode_samples_v2(&encoded).expect("decode v2");
        assert_eq!(dec_id, series_id);
        assert_eq!(dec_t, times);
        assert_eq!(dec_v.len(), values.len());
        for (a, b) in dec_v.iter().zip(values) {
            assert_eq!(a.to_bits(), b.to_bits(), "bit mismatch for {a} vs {b}");
        }
        encoded
    }

    #[test]
    fn roundtrip_covers_empty_tiny_special_floats_and_extreme_timestamps() {
        assert_bit_exact(1, &[], &[]);
        assert_bit_exact(2, &[42], &[-0.0]);
        assert_bit_exact(
            3,
            &[i64::MIN, 0, i64::MAX, i64::MAX - 1],
            &[
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::MIN_POSITIVE,
            ],
        );
        // Custom quiet NaN payload & subnormal preserved bit-for-bit.
        let custom_nan = f64::from_bits(0x7ff8_0000_0000_1234);
        let subnormal = f64::from_bits(1);
        assert_bit_exact(
            4,
            &[10, 20, 30, 10_000_000],
            &[0.0, -0.0, custom_nan, subnormal],
        );

        // Exact signed bucket edges for delta-of-delta + wide 57..=64-bit XOR windows.
        let dods = [
            0, -64, 63, 64, -65, -256, 255, 256, -2048, 2047, 2048, -131_072, 131_071, 131_072,
        ];
        let mut ts = vec![1_000_000i64, 2_000_000];
        let mut dt = 1_000_000i64;
        for &d in &dods {
            dt += d;
            ts.push(ts.last().copied().unwrap() + dt);
        }
        let vs: Vec<f64> = (0..ts.len())
            .map(|i| {
                f64::from_bits(if i % 2 == 0 {
                    0x3ff0_0000_0000_0000
                } else {
                    0xbff0_0000_0000_0001u64 ^ (i as u64)
                })
            })
            .collect();
        assert_bit_exact(5, &ts, &vs);
    }

    #[test]
    fn compression_achieves_strong_ratio_on_embedded_signals_and_falls_back_on_random() {
        // 1) HSS constant / quantized integer signal (10k pts)
        let n = 10_000usize;
        let t_hss: Vec<i64> = (0..n)
            .map(|i| 1_700_000_000_000_000_000i64 + i as i64 * 1_000_000 + ((i % 5) as i64 * 10))
            .collect();
        let v_int: Vec<f64> = (0..n).map(|i| f64::from((i / 8) as u32 & 0xFF)).collect();
        let enc_int = assert_bit_exact(7, &t_hss, &v_int);
        assert_eq!(enc_int[8], CODEC_DOD_GORILLA);
        assert!(
            enc_int.len() * 8 < n * 16,
            "expected >8x compression on quantized HSS signal, got {} bytes for {} raw",
            enc_int.len(),
            n * 16
        );

        // 2) Smooth f32-origin RTT sine wave (10k pts)
        let v_sine: Vec<f64> = (0..n)
            .map(|i| f64::from((i as f32 * 0.01).sin() * 100.0))
            .collect();
        let enc_sine = assert_bit_exact(8, &t_hss, &v_sine);
        assert_eq!(enc_sine[8], CODEC_DOD_GORILLA);
        assert!(
            enc_sine.len() * 3 < n * 16,
            "expected >3x compression on f32 sine wave, got {} bytes for {} raw",
            enc_sine.len(),
            n * 16
        );

        // 3) High-entropy pseudo-random timestamps + f64 bits should safely fall back to raw SoA.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_u64 = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let t_rand: Vec<i64> = (0..512).map(|_| next_u64() as i64).collect();
        let v_rand: Vec<f64> = (0..512).map(|_| f64::from_bits(next_u64())).collect();
        let enc_rand = assert_bit_exact(9, &t_rand, &v_rand);
        assert_eq!(enc_rand[8], CODEC_RAW_SOA);
    }
}
