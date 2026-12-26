//! Cache-line-aligned summary nodes, Welford/Chan statistics, and Zone Map pruning.
//!
//! Shared as the single source of truth across live `Ring` stats/search,
//! live `.hlidx` index writing, crash recovery rebuilding, and `ReplayStore`.

use serde::{Deserialize, Serialize};

pub const FLAG_HAS_NAN: u32 = 1 << 0;
pub const FLAG_BITS_VALID: u32 = 1 << 1;
pub const FLAG_CROSSES_HALT: u32 = 1 << 2;
pub const FLAG_PARTIAL: u32 = 1 << 3;

/// Level-0 min/max envelope node for fast zoomed-out rendering (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct L0Node {
    pub t_first_ns: i64,
    pub min: f32,
    pub max: f32,
}

const _: () = assert!(std::mem::size_of::<L0Node>() == 16);

impl L0Node {
    pub const BYTE_LEN: usize = 16;

    pub fn from_bounds(t_first_ns: i64, min: f64, max: f64) -> Self {
        Self {
            t_first_ns,
            min: f64_to_f32_floor(min),
            max: f64_to_f32_ceil(max),
        }
    }

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..8].copy_from_slice(&self.t_first_ns.to_le_bytes());
        out[8..12].copy_from_slice(&self.min.to_le_bytes());
        out[12..16].copy_from_slice(&self.max.to_le_bytes());
        out
    }

    pub fn from_le_bytes(bytes: [u8; Self::BYTE_LEN]) -> Self {
        Self {
            t_first_ns: i64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
            min: f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            max: f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        }
    }
}

/// Level-1+ 64-byte cache-line-aligned summary block for LOD, stats, and Zone Map pruning.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SummaryNode {
    pub t_first_ns: i64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub m2: f64,
    pub bit_or: u32,
    pub bit_and: u32,
    pub max_abs_dv: f32,
    pub max_dt_us: u32,
    pub count: u32,
    pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<SummaryNode>() == 64);
const _: () = assert!(std::mem::align_of::<SummaryNode>() == 64);

impl SummaryNode {
    pub const BYTE_LEN: usize = 64;

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..8].copy_from_slice(&self.t_first_ns.to_le_bytes());
        out[8..16].copy_from_slice(&self.min.to_le_bytes());
        out[16..24].copy_from_slice(&self.max.to_le_bytes());
        out[24..32].copy_from_slice(&self.mean.to_le_bytes());
        out[32..40].copy_from_slice(&self.m2.to_le_bytes());
        out[40..44].copy_from_slice(&self.bit_or.to_le_bytes());
        out[44..48].copy_from_slice(&self.bit_and.to_le_bytes());
        out[48..52].copy_from_slice(&self.max_abs_dv.to_le_bytes());
        out[52..56].copy_from_slice(&self.max_dt_us.to_le_bytes());
        out[56..60].copy_from_slice(&self.count.to_le_bytes());
        out[60..64].copy_from_slice(&self.flags.to_le_bytes());
        out
    }

    pub fn from_le_bytes(b: [u8; Self::BYTE_LEN]) -> Self {
        let r8 = |o: usize| {
            [
                b[o],
                b[o + 1],
                b[o + 2],
                b[o + 3],
                b[o + 4],
                b[o + 5],
                b[o + 6],
                b[o + 7],
            ]
        };
        let r4 = |o: usize| [b[o], b[o + 1], b[o + 2], b[o + 3]];
        Self {
            t_first_ns: i64::from_le_bytes(r8(0)),
            min: f64::from_le_bytes(r8(8)),
            max: f64::from_le_bytes(r8(16)),
            mean: f64::from_le_bytes(r8(24)),
            m2: f64::from_le_bytes(r8(32)),
            bit_or: u32::from_le_bytes(r4(40)),
            bit_and: u32::from_le_bytes(r4(44)),
            max_abs_dv: f32::from_le_bytes(r4(48)),
            max_dt_us: u32::from_le_bytes(r4(52)),
            count: u32::from_le_bytes(r4(56)),
            flags: u32::from_le_bytes(r4(60)),
        }
    }

    /// Return `false` only when the block is guaranteed to contain zero matches.
    pub fn may_match(&self, pred: &SearchPredicate) -> bool {
        if self.count == 0 {
            return false;
        }
        match *pred {
            SearchPredicate::ValueIn { lo, hi } => self.max >= lo && self.min <= hi,
            SearchPredicate::ValueOut { lo, hi } => self.min < lo || self.max > hi,
            SearchPredicate::BitMask { mask, equals } => {
                if self.flags & FLAG_BITS_VALID == 0 {
                    return true;
                }
                let want = equals & mask;
                let must_clear = mask & !want;
                (self.bit_or & want) == want && (self.bit_and & must_clear) == 0
            }
            SearchPredicate::AbsDeltaGt(threshold) => f64::from(self.max_abs_dv) > threshold,
            SearchPredicate::GapGtUs(threshold_us) => self.max_dt_us > threshold_us,
        }
    }
}

/// Range statistics returned by `timeline.stats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesStats {
    pub count: u64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub mean: Option<f64>,
    pub rms: Option<f64>,
    pub std: Option<f64>,
    pub p2p: Option<f64>,
    pub max_abs_dv: Option<f64>,
    pub max_dt_us: u32,
    pub has_nan: bool,
    pub crosses_halt: bool,
    pub nonuniform_warning: bool,
}

/// Predicate evaluated by `timeline.search` (and Zone Map pruned via `SummaryNode`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SearchPredicate {
    ValueIn { lo: f64, hi: f64 },
    ValueOut { lo: f64, hi: f64 },
    BitMask { mask: u32, equals: u32 },
    AbsDeltaGt(f64),
    GapGtUs(u32),
}

impl SearchPredicate {
    /// Exact sample-level check given the current sample and optional previous sample.
    pub fn matches(&self, prev: Option<(i64, f64)>, t_ns: i64, v: f64) -> bool {
        if !v.is_finite() {
            return false;
        }
        match *self {
            Self::ValueIn { lo, hi } => v >= lo && v <= hi,
            Self::ValueOut { lo, hi } => v < lo || v > hi,
            Self::BitMask { mask, equals } => {
                as_u32_bits(v).is_some_and(|bits| (bits & mask) == (equals & mask))
            }
            Self::AbsDeltaGt(threshold) => prev
                .filter(|(_, pv)| pv.is_finite())
                .is_some_and(|(_, pv)| (v - pv).abs() > threshold),
            Self::GapGtUs(threshold_us) => prev.is_some_and(|(pt, _)| {
                let dt_ns = t_ns.saturating_sub(pt);
                dt_ns > i64::from(threshold_us) * 1_000
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchDirection {
    Forward,
    Backward,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    pub t0: i64,
    pub t1: i64,
    pub predicate: SearchPredicate,
    pub direction: SearchDirection,
    pub limit: usize,
    /// Optional exclusive cursor timestamp to resume pagination from.
    pub cursor_ns: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub t_ns: i64,
    pub value: f64,
    pub index: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub next_cursor_ns: Option<i64>,
    pub scanned_ratio: f64,
    pub pruned_blocks: u64,
    pub scanned_blocks: u64,
}

/// Convert an integer-valued `f64` within `i32::MIN..=u32::MAX` to its 32-bit bit pattern.
#[inline]
pub fn as_u32_bits(v: f64) -> Option<u32> {
    if !v.is_finite() || v.fract() != 0.0 {
        return None;
    }
    if (0.0..=4_294_967_295.0).contains(&v) {
        Some(v as u32)
    } else if (-2_147_483_648.0..0.0).contains(&v) {
        Some((v as i32) as u32)
    } else {
        None
    }
}

/// Conservative downward conversion to `f32` so an envelope min never overestimates.
#[inline]
pub fn f64_to_f32_floor(v: f64) -> f32 {
    if !v.is_finite() {
        return v as f32;
    }
    let f = v as f32;
    if f64::from(f) > v {
        f.next_down()
    } else {
        f
    }
}

/// Conservative upward conversion to `f32` so an envelope max or delta bound never underestimates.
#[inline]
pub fn f64_to_f32_ceil(v: f64) -> f32 {
    if !v.is_finite() {
        return v as f32;
    }
    let f = v as f32;
    if f64::from(f) < v {
        f.next_up()
    } else {
        f
    }
}

#[inline]
pub fn dt_ns_to_us_ceil(dt_ns: i64) -> u32 {
    if dt_ns <= 0 {
        return 0;
    }
    let us = dt_ns.saturating_add(999) / 1_000;
    us.min(i64::from(u32::MAX)) as u32
}

/// In-memory `u64`-count accumulator implementing Welford push and Chan parallel merge.
#[derive(Clone, Debug)]
pub struct SummaryAcc {
    pub t_first_ns: Option<i64>,
    pub t_last_ns: Option<i64>,
    pub count: u64,
    pub total_samples: u64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub m2: f64,
    pub bit_or: u32,
    pub bit_and: u32,
    pub bits_valid: bool,
    pub max_abs_dv: f64,
    pub max_dt_us: u32,
    pub flags: u32,
}

impl Default for SummaryAcc {
    fn default() -> Self {
        Self::new()
    }
}

impl SummaryAcc {
    pub fn new() -> Self {
        Self {
            t_first_ns: None,
            t_last_ns: None,
            count: 0,
            total_samples: 0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            mean: 0.0,
            m2: 0.0,
            bit_or: 0,
            bit_and: u32::MAX,
            bits_valid: true,
            max_abs_dv: 0.0,
            max_dt_us: 0,
            flags: 0,
        }
    }

    /// Push one sample; `prev` supplies the immediately preceding sample (even across a block boundary).
    pub fn push(&mut self, t_ns: i64, v: f64, prev: Option<(i64, f64)>) {
        if self.t_first_ns.is_none() {
            self.t_first_ns = Some(t_ns);
        }
        self.t_last_ns = Some(t_ns);
        self.total_samples += 1;

        if let Some((pt, pv)) = prev {
            let dt_us = dt_ns_to_us_ceil(t_ns.saturating_sub(pt));
            self.max_dt_us = self.max_dt_us.max(dt_us);
            if v.is_finite() && pv.is_finite() {
                self.max_abs_dv = self.max_abs_dv.max((v - pv).abs());
            }
        }

        if !v.is_finite() {
            self.flags |= FLAG_HAS_NAN;
            self.bits_valid = false;
            return;
        }

        self.count += 1;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        let delta = v - self.mean;
        self.mean += delta / self.count as f64;
        let delta2 = v - self.mean;
        self.m2 += delta * delta2;

        if self.bits_valid {
            match as_u32_bits(v) {
                Some(bits) => {
                    self.bit_or |= bits;
                    self.bit_and &= bits;
                }
                None => self.bits_valid = false,
            }
        }
    }

    /// Merge a precomputed `SummaryNode` using Chan's parallel Welford formula.
    pub fn merge_node(&mut self, node: &SummaryNode) {
        if node.count == 0 && (node.flags & FLAG_HAS_NAN) == 0 {
            return;
        }
        if self.t_first_ns.is_none() {
            self.t_first_ns = Some(node.t_first_ns);
        } else if let Some(cur) = self.t_first_ns {
            self.t_first_ns = Some(cur.min(node.t_first_ns));
        }

        self.flags |= node.flags & (FLAG_HAS_NAN | FLAG_CROSSES_HALT);
        self.max_abs_dv = self.max_abs_dv.max(f64::from(node.max_abs_dv));
        self.max_dt_us = self.max_dt_us.max(node.max_dt_us);

        let nb = u64::from(node.count);
        if nb == 0 {
            self.bits_valid = false;
            return;
        }
        self.total_samples += nb;

        let node_bits_ok = (node.flags & FLAG_BITS_VALID) != 0;
        if self.bits_valid && node_bits_ok {
            self.bit_or |= node.bit_or;
            self.bit_and &= node.bit_and;
        } else {
            self.bits_valid = false;
        }

        if self.count == 0 {
            self.count = nb;
            self.min = node.min;
            self.max = node.max;
            self.mean = node.mean;
            self.m2 = node.m2;
            return;
        }

        let na = self.count;
        let n = na + nb;
        let delta = node.mean - self.mean;
        self.mean += delta * (nb as f64 / n as f64);
        self.m2 += node.m2 + delta * delta * (na as f64 * nb as f64 / n as f64);
        self.count = n;
        self.min = self.min.min(node.min);
        self.max = self.max.max(node.max);
    }

    /// Finalize into a 64-byte `SummaryNode` (for per-segment index blocks, where `count <= u32::MAX`).
    pub fn into_node(self, partial: bool) -> SummaryNode {
        let mut flags = self.flags & (FLAG_HAS_NAN | FLAG_CROSSES_HALT);
        if self.bits_valid && self.count > 0 {
            flags |= FLAG_BITS_VALID;
        }
        if partial {
            flags |= FLAG_PARTIAL;
        }
        let (bit_or, bit_and) = if self.bits_valid && self.count > 0 {
            (self.bit_or, self.bit_and)
        } else {
            (0, 0)
        };
        SummaryNode {
            t_first_ns: self.t_first_ns.unwrap_or(0),
            min: if self.count > 0 { self.min } else { f64::NAN },
            max: if self.count > 0 { self.max } else { f64::NAN },
            mean: if self.count > 0 { self.mean } else { f64::NAN },
            m2: if self.count > 0 { self.m2 } else { 0.0 },
            bit_or,
            bit_and,
            max_abs_dv: f64_to_f32_ceil(self.max_abs_dv),
            max_dt_us: self.max_dt_us,
            count: self.count.min(u64::from(u32::MAX)) as u32,
            flags,
        }
    }

    /// Produce API-ready `SeriesStats`, flagging nonuniform sampling when `max_dt` exceeds 3x average dt.
    pub fn to_stats(&self, span_ns: Option<i64>) -> SeriesStats {
        let has_nan = (self.flags & FLAG_HAS_NAN) != 0;
        let crosses_halt = (self.flags & FLAG_CROSSES_HALT) != 0;
        if self.count == 0 {
            return SeriesStats {
                has_nan,
                crosses_halt,
                max_dt_us: self.max_dt_us,
                ..SeriesStats::default()
            };
        }
        let variance = (self.m2 / self.count as f64).max(0.0);
        let std = variance.sqrt();
        let rms = (variance + self.mean * self.mean).sqrt();
        let nonuniform_warning = crosses_halt
            || span_ns
                .filter(|&span| span > 0 && self.count > 2)
                .is_some_and(|span| {
                    let avg_dt_us = (span as f64 / (self.count - 1) as f64) / 1_000.0;
                    avg_dt_us > 0.0 && f64::from(self.max_dt_us) > avg_dt_us * 3.0
                });
        SeriesStats {
            count: self.count,
            min: Some(self.min),
            max: Some(self.max),
            mean: Some(self.mean),
            rms: Some(rms),
            std: Some(std),
            p2p: Some(self.max - self.min),
            max_abs_dv: Some(self.max_abs_dv),
            max_dt_us: self.max_dt_us,
            has_nan,
            crosses_halt,
            nonuniform_warning,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_node_roundtrip_and_chan_merge_match_naive_reference() {
        let mut samples = Vec::with_capacity(4096);
        for i in 0..4096usize {
            let t = i as i64 * 1_000_000;
            let v = (i as f64 * 0.017).sin() * 123.45 + 50.0;
            samples.push((t, v));
        }

        // Naive reference calculation
        let n = samples.len() as f64;
        let naive_mean = samples.iter().map(|(_, v)| *v).sum::<f64>() / n;
        let naive_var = samples
            .iter()
            .map(|(_, v)| (v - naive_mean).powi(2))
            .sum::<f64>()
            / n;
        let naive_rms = (samples.iter().map(|(_, v)| v * v).sum::<f64>() / n).sqrt();
        let naive_min = samples
            .iter()
            .map(|(_, v)| *v)
            .fold(f64::INFINITY, f64::min);
        let naive_max = samples
            .iter()
            .map(|(_, v)| *v)
            .fold(f64::NEG_INFINITY, f64::max);

        // Build 4 chunk nodes of 1024 samples, round-trip via LE bytes, and merge via Chan formula.
        let mut merged = SummaryAcc::new();
        let mut prev: Option<(i64, f64)> = None;
        for chunk in samples.chunks(1024) {
            let mut acc = SummaryAcc::new();
            for &(t, v) in chunk {
                acc.push(t, v, prev);
                prev = Some((t, v));
            }
            let node = SummaryNode::from_le_bytes(acc.into_node(false).to_le_bytes());
            merged.merge_node(&node);
        }
        let stats = merged.to_stats(Some(4095 * 1_000_000));
        assert_eq!(stats.count, 4096);
        assert_eq!(stats.min, Some(naive_min));
        assert_eq!(stats.max, Some(naive_max));
        assert!((stats.mean.unwrap() - naive_mean).abs() / naive_mean.abs() < 1e-12);
        assert!((stats.std.unwrap() - naive_var.sqrt()).abs() / naive_var.sqrt() < 1e-12);
        assert!((stats.rms.unwrap() - naive_rms).abs() / naive_rms < 1e-12);
        assert!(!stats.nonuniform_warning);
    }

    #[test]
    fn zone_map_pruning_never_misses_bitmask_or_boundary_glitch() {
        let mut acc1 = SummaryAcc::new();
        let mut prev = None;
        for i in 0..16 {
            let sample = (i * 1_000_000, f64::from(0x0010u32 | (i as u32 & 0x3)));
            acc1.push(sample.0, sample.1, prev);
            prev = Some(sample);
        }
        let n1 = acc1.into_node(false);
        assert!(n1.may_match(&SearchPredicate::BitMask {
            mask: 0x0013,
            equals: 0x0012,
        }));
        assert!(!n1.may_match(&SearchPredicate::BitMask {
            mask: 0x0100,
            equals: 0x0100,
        }));
        assert!(!n1.may_match(&SearchPredicate::BitMask {
            mask: 0x0010,
            equals: 0x0000,
        }));

        // Cross-boundary jump folded into node 2 must keep AbsDeltaGt & GapGtUs visible.
        let mut acc2 = SummaryAcc::new();
        acc2.push(25_000_000, 1000.0, prev);
        let n2 = acc2.into_node(true);
        assert!(n2.may_match(&SearchPredicate::AbsDeltaGt(500.0)));
        assert!(n2.may_match(&SearchPredicate::GapGtUs(5_000)));
        assert!(!n2.may_match(&SearchPredicate::GapGtUs(20_000)));
    }

    #[test]
    fn f64_to_f32_envelope_bounds_are_conservative() {
        let v = 123_456.789_012_345;
        let lo = f64_to_f32_floor(v);
        let hi = f64_to_f32_ceil(v);
        assert!(f64::from(lo) <= v);
        assert!(f64::from(hi) >= v);
        assert!(lo <= hi);
    }
}
