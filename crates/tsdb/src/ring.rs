//! Ring of samples with a min/max pyramid (DESIGN §5.9).
//!
//! Samples have a global index that only grows. A pyramid level with shift
//! `s` holds one min/max per `2^s` consecutive indices, so the extremes of any
//! index range cost a few dozen lookups however many samples it spans.

// Start pyramid buckets at 2^4 = 16 samples instead of 2^2 = 4: cuts pyramid RAM by 75%
// (from ~33% to ~8.3% of raw ring size) while boundary scans inspect at most 15 extra samples.
const LEVEL_SHIFTS: [u32; 8] = [4, 6, 8, 10, 12, 14, 16, 18];

/// Grow a ring buffer without exceeding `cap`, eliminating Vec power-of-two overshoot
/// (e.g. 600k -> 1.04M or 180k -> 262k) that otherwise wastes ~40-75% extra heap RAM.
#[inline]
fn push_bounded<T>(vec: &mut Vec<T>, cap: usize, value: T) {
    if vec.len() == vec.capacity() && vec.capacity() < cap {
        let grow = vec.capacity().max(64).min(cap - vec.len());
        vec.reserve_exact(grow);
    }
    vec.push(value);
}

struct Level {
    shift: u32,
    capacity: usize,
    min: Vec<f64>,
    max: Vec<f64>,
}

impl Level {
    fn new(shift: u32, sample_capacity: usize) -> Self {
        Self {
            shift,
            capacity: (sample_capacity >> shift) + 2,
            min: Vec::new(),
            max: Vec::new(),
        }
    }

    fn push(&mut self, index: u64, value: f64) {
        let bucket = index >> self.shift;
        let slot = (bucket % self.capacity as u64) as usize;
        if slot == self.min.len() {
            push_bounded(&mut self.min, self.capacity, f64::INFINITY);
            push_bounded(&mut self.max, self.capacity, f64::NEG_INFINITY);
        }
        if index & ((1 << self.shift) - 1) == 0 {
            self.min[slot] = f64::INFINITY;
            self.max[slot] = f64::NEG_INFINITY;
        }
        // f64::min and max ignore NaN, so a NaN sample cannot poison a bucket.
        self.min[slot] = self.min[slot].min(value);
        self.max[slot] = self.max[slot].max(value);
    }

    fn get(&self, bucket: u64) -> (f64, f64) {
        let slot = (bucket % self.capacity as u64) as usize;
        (self.min[slot], self.max[slot])
    }
}

pub struct Ring {
    capacity: usize,
    t: Vec<i64>,
    v: Vec<f64>,
    total: u64,
    levels: Vec<Level>,
}

/// Raw `(t, v)` samples within a time window for zoomed-in direct rendering.
#[derive(Debug, Default, PartialEq)]
pub struct RawWindow {
    pub t: Vec<i64>,
    pub v: Vec<f64>,
}

/// Samples returned from [`Ring::read_since`].
#[derive(Debug, Default, PartialEq)]
pub struct Chunk {
    pub t: Vec<i64>,
    pub v: Vec<f64>,
    /// Pass back as the next cursor.
    pub next: u64,
    /// Samples overwritten before they could be read.
    pub dropped: u64,
}

impl Ring {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            capacity,
            t: Vec::new(),
            v: Vec::new(),
            total: 0,
            levels: LEVEL_SHIFTS
                .iter()
                .filter(|shift| (1usize << **shift) <= capacity)
                .map(|shift| Level::new(*shift, capacity))
                .collect(),
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn len(&self) -> usize {
        self.total.min(self.capacity as u64) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    fn first_index(&self) -> u64 {
        self.total.saturating_sub(self.capacity as u64)
    }

    fn slot(&self, index: u64) -> usize {
        (index % self.capacity as u64) as usize
    }

    pub fn time_at(&self, index: u64) -> i64 {
        self.t[self.slot(index)]
    }

    pub fn value_at(&self, index: u64) -> f64 {
        self.v[self.slot(index)]
    }

    pub fn last_time(&self) -> Option<i64> {
        (self.total > 0).then(|| self.time_at(self.total - 1))
    }

    pub fn first_time(&self) -> Option<i64> {
        (self.total > 0).then(|| self.time_at(self.first_index()))
    }

    pub fn oldest(&self) -> Option<(i64, f64)> {
        (self.total > 0).then(|| {
            let idx = self.first_index();
            (self.time_at(idx), self.value_at(idx))
        })
    }

    pub fn latest(&self) -> Option<(i64, f64)> {
        (self.total > 0).then(|| {
            let idx = self.total - 1;
            (self.time_at(idx), self.value_at(idx))
        })
    }

    /// Append a sample. Time never goes backwards within a series, so a late
    /// timestamp is nudged to just after the previous one.
    pub fn push(&mut self, t: i64, v: f64) {
        let t = self.last_time().map_or(t, |last| t.max(last + 1));
        let slot = self.slot(self.total);
        if slot == self.t.len() {
            push_bounded(&mut self.t, self.capacity, t);
            push_bounded(&mut self.v, self.capacity, v);
        } else {
            self.t[slot] = t;
            self.v[slot] = v;
        }
        for level in &mut self.levels {
            level.push(self.total, v);
        }
        self.total += 1;
    }

    /// First index in `[from, total)` with time >= `t`.
    pub fn lower_bound(&self, from: u64, t: i64) -> u64 {
        self.lower_bound_in(from, self.total, t)
    }

    /// First index in `[from, high)` with time >= `t`.
    fn lower_bound_in(&self, from: u64, high: u64, t: i64) -> u64 {
        let mut low = from.max(self.first_index());
        let mut high = high.min(self.total);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.time_at(middle) < t {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    /// Extremes of indices `[low, high)`, using the largest buckets that fit.
    fn min_max(&self, mut low: u64, high: u64) -> (f64, f64) {
        let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
        while low < high {
            let bucket = self.levels.iter().rev().find(|level| {
                let size = 1u64 << level.shift;
                low & (size - 1) == 0 && low + size <= high
            });
            match bucket {
                Some(level) => {
                    let (bucket_min, bucket_max) = level.get(low >> level.shift);
                    min = min.min(bucket_min);
                    max = max.max(bucket_max);
                    low += 1 << level.shift;
                }
                None => {
                    let value = self.value_at(low);
                    min = min.min(value);
                    max = max.max(value);
                    low += 1;
                }
            }
        }
        (min, max)
    }

    /// Fill per-column extremes for `columns` equal time slices of `[t0, t1)`.
    /// A column with no finite sample gets NaN.
    pub fn columns(&self, t0: i64, t1: i64, min: &mut [f64], max: &mut [f64]) {
        if min.is_empty() {
            return;
        }
        let columns = min.len() as i128;
        let span = i128::from(t1 - t0);
        let mut index = self.lower_bound(0, t0);
        let limit = self.lower_bound(index, t1);
        if index >= limit {
            min.fill(f64::NAN);
            max.fill(f64::NAN);
            return;
        }
        for column in 0..min.len() {
            let end = t0 + (span * (column as i128 + 1) / columns) as i64;
            if index >= limit || self.time_at(index) >= end {
                min[column] = f64::NAN;
                max[column] = f64::NAN;
                continue;
            }
            let next = self.lower_bound_in(index, limit, end);
            let (low, high) = if next > index {
                self.min_max(index, next)
            } else {
                (f64::INFINITY, f64::NEG_INFINITY)
            };
            min[column] = if low.is_finite() { low } else { f64::NAN };
            max[column] = if high.is_finite() { high } else { f64::NAN };
            index = next;
        }
    }

    // A retained logical range spans at most two contiguous slices of each column.
    fn copy_window(&self, start: u64, len: usize) -> RawWindow {
        let offset = self.slot(start);
        let first = len.min(self.capacity - offset);
        let mut t = Vec::with_capacity(len);
        let mut v = Vec::with_capacity(len);
        t.extend_from_slice(&self.t[offset..offset + first]);
        v.extend_from_slice(&self.v[offset..offset + first]);
        t.extend_from_slice(&self.t[..len - first]);
        v.extend_from_slice(&self.v[..len - first]);
        RawWindow { t, v }
    }

    /// Return raw `(t, v)` samples covering `[t0, t1)` (plus 1 boundary sample
    /// on each side when available) if at most `max_points` samples are needed.
    pub fn raw_window(&self, t0: i64, t1: i64, max_points: usize) -> Option<RawWindow> {
        if self.total == 0 {
            return Some(RawWindow::default());
        }
        let first = self.first_index();
        let start = self.lower_bound(first, t0);
        let end = self.lower_bound(start, t1);
        let left = start.saturating_sub(1).max(first);
        let right = if end < self.total { end + 1 } else { end };
        let len = (right - left) as usize;
        if len > max_points {
            return None;
        }
        Some(self.copy_window(left, len))
    }

    pub fn read_since(&self, cursor: u64, limit: usize) -> Chunk {
        let first = self.first_index();
        let start = cursor.clamp(first, self.total);
        let end = self.total.min(start.saturating_add(limit as u64));
        let RawWindow { t, v } = self.copy_window(start, (end - start) as usize);
        Chunk {
            t,
            v,
            next: end,
            dropped: first.saturating_sub(cursor),
        }
    }

    /// Return up to `max_points` raw samples strictly inside `[t0, t1)`.
    pub fn read_range(&self, t0: i64, t1: i64, max_points: usize) -> RawWindow {
        if self.total == 0 || max_points == 0 || t1 <= t0 {
            return RawWindow::default();
        }
        let first = self.first_index();
        let start = self.lower_bound(first, t0);
        let end = self.lower_bound(start, t1);
        let take = ((end - start) as usize).min(max_points);
        self.copy_window(start, take)
    }

    /// Last sample strictly before `t0`, if any exists in the ring.
    pub fn sample_before(&self, t0: i64) -> Option<f64> {
        if self.total == 0 {
            return None;
        }
        let first = self.first_index();
        let idx = self.lower_bound(first, t0);
        (idx > first).then(|| self.value_at(idx - 1))
    }

    /// Read at most `limit` samples in `[t0, t1)` starting from logical index `cursor`.
    pub fn read_range_chunk(
        &self,
        t0: i64,
        t1: i64,
        cursor: u64,
        limit: usize,
    ) -> (Vec<(i64, f64)>, u64) {
        if self.total == 0 || limit == 0 || t1 <= t0 {
            return (Vec::new(), cursor);
        }
        let first = self.first_index();
        let range_start = self.lower_bound(first, t0);
        let start = cursor.max(range_start);
        let end = self.lower_bound(range_start, t1);
        if start >= end {
            return (Vec::new(), end);
        }
        let take_end = end.min(start.saturating_add(limit as u64));
        let mut out = Vec::with_capacity((take_end - start) as usize);
        for idx in start..take_end {
            out.push((self.time_at(idx), self.value_at(idx)));
        }
        (out, take_end)
    }

    /// Exact summary statistics over `[t0, t1)` using the shared [`crate::summary::SummaryAcc`].
    pub fn stats(&self, t0: i64, t1: i64) -> crate::summary::SeriesStats {
        use crate::summary::SummaryAcc;
        if self.total == 0 || t1 <= t0 {
            return crate::summary::SeriesStats::default();
        }
        let first = self.first_index();
        let start = self.lower_bound(first, t0);
        let end = self.lower_bound(start, t1);
        if start >= end {
            return crate::summary::SeriesStats::default();
        }
        let mut acc = SummaryAcc::new();
        let mut prev = (start > first).then(|| (self.time_at(start - 1), self.value_at(start - 1)));
        for idx in start..end {
            let sample = (self.time_at(idx), self.value_at(idx));
            acc.push(sample.0, sample.1, prev);
            prev = Some(sample);
        }
        let span = self.time_at(end - 1).saturating_sub(self.time_at(start));
        acc.to_stats(Some(span))
    }

    /// Paginated predicate search over `[query.t0, query.t1)`.
    pub fn search(&self, query: &crate::summary::SearchQuery) -> crate::summary::SearchPage {
        use crate::summary::{SearchDirection, SearchHit, SearchPage};
        if self.total == 0 || query.limit == 0 || query.t1 <= query.t0 {
            return SearchPage {
                scanned_ratio: 1.0,
                ..SearchPage::default()
            };
        }
        let first = self.first_index();
        let mut start = self.lower_bound(first, query.t0);
        let mut end = self.lower_bound(start, query.t1);
        if let Some(cursor_ns) = query.cursor_ns {
            match query.direction {
                SearchDirection::Forward => {
                    start = start.max(self.lower_bound(start, cursor_ns.saturating_add(1)));
                }
                SearchDirection::Backward => {
                    end = end.min(self.lower_bound(start, cursor_ns));
                }
            }
        }
        if start >= end {
            return SearchPage {
                scanned_ratio: 1.0,
                ..SearchPage::default()
            };
        }
        let total_span = (end - start) as f64;
        let mut hits = Vec::new();
        let mut scanned = 0u64;
        match query.direction {
            SearchDirection::Forward => {
                let mut prev =
                    (start > first).then(|| (self.time_at(start - 1), self.value_at(start - 1)));
                for idx in start..end {
                    let t = self.time_at(idx);
                    let v = self.value_at(idx);
                    scanned += 1;
                    if query.predicate.matches(prev, t, v) {
                        hits.push(SearchHit {
                            t_ns: t,
                            value: v,
                            index: idx,
                        });
                        if hits.len() >= query.limit {
                            let next = (idx + 1 < end).then_some(t);
                            return SearchPage {
                                hits,
                                next_cursor_ns: next,
                                scanned_ratio: (scanned as f64 / total_span).min(1.0),
                                pruned_blocks: 0,
                                scanned_blocks: 1,
                            };
                        }
                    }
                    prev = Some((t, v));
                }
            }
            SearchDirection::Backward => {
                for idx in (start..end).rev() {
                    let t = self.time_at(idx);
                    let v = self.value_at(idx);
                    let prev =
                        (idx > first).then(|| (self.time_at(idx - 1), self.value_at(idx - 1)));
                    scanned += 1;
                    if query.predicate.matches(prev, t, v) {
                        hits.push(SearchHit {
                            t_ns: t,
                            value: v,
                            index: idx,
                        });
                        if hits.len() >= query.limit {
                            let next = (idx > start).then_some(t);
                            return SearchPage {
                                hits,
                                next_cursor_ns: next,
                                scanned_ratio: (scanned as f64 / total_span).min(1.0),
                                pruned_blocks: 0,
                                scanned_blocks: 1,
                            };
                        }
                    }
                }
            }
        }
        SearchPage {
            hits,
            next_cursor_ns: None,
            scanned_ratio: 1.0,
            pruned_blocks: 0,
            scanned_blocks: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(capacity: usize, count: u64) -> Ring {
        let mut ring = Ring::new(capacity);
        for i in 0..count {
            ring.push(i as i64 * 1000, i as f64);
        }
        ring
    }

    fn brute(ring: &Ring, low: u64, high: u64) -> (f64, f64) {
        (low..high)
            .map(|i| ring.value_at(i))
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
                (a.min(v), b.max(v))
            })
    }

    #[test]
    fn min_max_matches_brute_force_at_many_ranges() {
        let mut ring = Ring::new(5000);
        // Deterministic but irregular values.
        let mut x = 12345u64;
        for i in 0..8000 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ring.push(i * 10, (x >> 40) as f64);
        }
        let first = ring.first_index();
        let mut y = 99u64;
        for _ in 0..2000 {
            y = y
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let a = first + (y >> 33) % 5000;
            let b = first + (y >> 7) % 5000;
            let (low, high) = (a.min(b), a.max(b) + 1);
            let high = high.min(ring.total());
            assert_eq!(
                ring.min_max(low, high),
                brute(&ring, low, high),
                "{low}..{high}"
            );
        }
    }

    #[test]
    fn columns_cover_a_time_range_with_extremes() {
        let ring = filled(100, 100);
        let (mut min, mut max) = (vec![0.0; 4], vec![0.0; 4]);
        ring.columns(0, 40_000, &mut min, &mut max);
        assert_eq!(min, [0.0, 10.0, 20.0, 30.0]);
        assert_eq!(max, [9.0, 19.0, 29.0, 39.0]);
    }

    #[test]
    fn empty_columns_are_nan() {
        let mut ring = Ring::new(10);
        ring.push(0, 1.0);
        ring.push(30, 2.0);
        let (mut min, mut max) = (vec![0.0; 4], vec![0.0; 4]);
        ring.columns(0, 40, &mut min, &mut max);
        assert_eq!(min[0], 1.0);
        assert!(min[1].is_nan() && max[2].is_nan());
        assert_eq!(max[3], 2.0);
    }

    #[test]
    fn a_nan_sample_does_not_poison_a_column() {
        let mut ring = Ring::new(64);
        for i in 0..16 {
            ring.push(i, if i == 5 { f64::NAN } else { i as f64 });
        }
        let (mut min, mut max) = ([0.0], [0.0]);
        ring.columns(0, 16, &mut min, &mut max);
        assert_eq!((min[0], max[0]), (0.0, 15.0));
    }

    #[test]
    fn old_samples_are_overwritten_and_reported_as_dropped() {
        let ring = filled(10, 25);
        assert_eq!(ring.len(), 10);
        let chunk = ring.read_since(0, 100);
        assert_eq!(chunk.dropped, 15);
        assert_eq!(chunk.v.first(), Some(&15.0));
        assert_eq!(chunk.next, 25);
    }

    #[test]
    fn reading_resumes_at_the_cursor_and_honours_the_limit() {
        let ring = filled(100, 10);
        let first = ring.read_since(0, 4);
        assert_eq!(first.v, [0.0, 1.0, 2.0, 3.0]);
        let second = ring.read_since(first.next, 100);
        assert_eq!(second.v.len(), 6);
        assert_eq!(second.dropped, 0);
    }

    #[test]
    fn time_never_runs_backwards() {
        let mut ring = Ring::new(4);
        ring.push(100, 0.0);
        ring.push(50, 1.0);
        assert_eq!(ring.time_at(1), 101);
    }

    #[test]
    fn queries_outside_the_data_are_empty() {
        let ring = filled(10, 10);
        let (mut min, mut max) = ([0.0; 2], [0.0; 2]);
        ring.columns(1_000_000, 2_000_000, &mut min, &mut max);
        assert!(min[0].is_nan() && max[1].is_nan());
    }

    #[test]
    fn columns_skips_empty_gaps_and_handles_sparse_spans() {
        let mut ring = Ring::new(64);
        ring.push(1_000, 5.0);
        ring.push(9_000, 12.0);
        let (mut min, mut max) = (vec![0.0; 10], vec![0.0; 10]);
        ring.columns(0, 10_000, &mut min, &mut max);
        assert_eq!(min[1], 5.0);
        assert_eq!(max[1], 5.0);
        assert!(min[2..9].iter().all(|v| v.is_nan()));
        assert_eq!(min[9], 12.0);
        assert_eq!(max[9], 12.0);
    }

    #[test]
    fn raw_reads_preserve_order_and_limits_across_wrap() {
        let ring = filled(5, 8); // logical 3..8 occupies slots 3, 4, 0, 1, 2
        let range = ring.read_range(4_000, 8_000, 3);
        assert_eq!(range.t, [4_000, 5_000, 6_000]);
        assert_eq!(range.v, [4.0, 5.0, 6.0]);
        let anchored = ring.raw_window(4_000, 7_000, 5).unwrap();
        assert_eq!(anchored.t, [3_000, 4_000, 5_000, 6_000, 7_000]);
        assert_eq!(anchored.v, [3.0, 4.0, 5.0, 6.0, 7.0]);
        let chunk = ring.read_since(1, 5);
        assert_eq!((chunk.next, chunk.dropped), (8, 2));
        assert_eq!(chunk.t, anchored.t);
        assert_eq!(chunk.v, anchored.v);
        assert!(ring.read_since(8, 5).t.is_empty());
        assert!(filled(5, 2).read_range(2_000, 3_000, 5).v.is_empty());
    }

    #[test]
    fn raw_window_returns_boundary_anchors_and_caps_points() {
        let ring = filled(100, 20);
        // Samples are at t = 0, 1000, ..., 19000. Query [5000, 8000) gets anchors 4000 and 8000.
        let raw = ring.raw_window(5_000, 8_000, 10).expect("within cap");
        assert_eq!(raw.t, [4_000, 5_000, 6_000, 7_000, 8_000]);
        assert_eq!(raw.v, [4.0, 5.0, 6.0, 7.0, 8.0]);
        assert!(ring.raw_window(5_000, 8_000, 4).is_none());
    }

    #[test]
    fn bounded_growth_never_overshoots_ring_or_pyramid_capacity() {
        let cap = crate::HOT_RING_CAPACITY;
        let ring = filled(cap, (cap + 2_000) as u64);
        assert_eq!(ring.len(), cap);
        assert!(
            ring.t.capacity() <= cap,
            "t overshot: {}",
            ring.t.capacity()
        );
        assert!(
            ring.v.capacity() <= cap,
            "v overshot: {}",
            ring.v.capacity()
        );
        for level in &ring.levels {
            assert!(
                level.min.capacity() <= level.capacity,
                "level {} min overshot: {} > {}",
                level.shift,
                level.min.capacity(),
                level.capacity
            );
            assert!(
                level.max.capacity() <= level.capacity,
                "level {} max overshot: {} > {}",
                level.shift,
                level.max.capacity(),
                level.capacity
            );
        }
    }
}
