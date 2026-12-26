//! Per-series LOD pyramid queries, O(log N) Chan statistics, and Zone Map pruned search.

use std::io;
use std::sync::Arc;

use crate::ring::RawWindow;
use crate::summary::{
    SearchDirection, SearchHit, SearchPage, SearchQuery, SeriesStats, SummaryAcc, SummaryNode,
};
use crate::view::SeriesSource;
use crate::SeriesMeta;

use super::cache::{ReplayInner, SeriesSegmentSlice};

const RAW_COLUMN_SPP_THRESHOLD: u64 = 64;

/// One series inside a [`crate::ReplayStore`], implementing [`SeriesSource`].
pub struct ReplaySeries {
    pub(super) meta: SeriesMeta,
    pub(super) total_samples: u64,
    pub(super) t_min_ns: Option<i64>,
    pub(super) t_max_ns: Option<i64>,
    pub(super) slices: Vec<SeriesSegmentSlice>,
    pub(super) inner: Arc<ReplayInner>,
}

struct SearchCtx<'a> {
    eff_t0: i64,
    eff_t1: i64,
    query: &'a SearchQuery,
    hits: Vec<SearchHit>,
    pruned_blocks: u64,
    scanned_blocks: u64,
    last_scanned: u64,
}

impl ReplaySeries {
    fn overlapping_slice_range(&self, t0: i64, t1: i64) -> (usize, usize) {
        if self.slices.is_empty() || t1 <= t0 {
            return (0, 0);
        }
        let first = self.slices.partition_point(|s| s.t_max_ns < t0);
        let mut last = first;
        while last < self.slices.len() && self.slices[last].t_min_ns < t1 {
            last += 1;
        }
        (first, last)
    }

    fn global_to_slice(&self, global_idx: u64) -> Option<(&SeriesSegmentSlice, u64)> {
        let pos = self
            .slices
            .partition_point(|s| s.base_global_index + s.dir.total_samples <= global_idx);
        let slice = self.slices.get(pos)?;
        Some((slice, global_idx - slice.base_global_index))
    }

    fn sample_at_global(&self, global_idx: u64) -> io::Result<(i64, f64)> {
        let (slice, local) = self.global_to_slice(global_idx).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "global sample index out of range",
            )
        })?;
        self.inner.sample_at(slice, local)
    }

    fn lower_bound_global(&self, t: i64) -> io::Result<u64> {
        if self.slices.is_empty() {
            return Ok(0);
        }
        let pos = self.slices.partition_point(|s| s.t_max_ns < t);
        let Some(slice) = self.slices.get(pos) else {
            return Ok(self.total_samples);
        };
        let local = self.inner.lower_bound_in_slice(slice, t)?;
        Ok(slice.base_global_index + local)
    }

    fn columns_from_pyramid(
        &self,
        t0: i64,
        t1: i64,
        spp: u64,
        s_lo: usize,
        s_hi: usize,
        min: &mut [f64],
        max: &mut [f64],
    ) -> io::Result<()> {
        let width = min.len();
        let scale = width as f64 / (t1 - t0) as f64;
        let col_of = |t: i64| -> Option<usize> {
            if t < t0 || t >= t1 {
                return None;
            }
            let c = ((t - t0) as f64 * scale) as usize;
            Some(c.min(width - 1))
        };

        for slice in &self.slices[s_lo..s_hi] {
            let seg = &self.inner.segments[slice.seg_idx];
            let local_lo = self.inner.lower_bound_in_slice(slice, t0)?;
            let local_hi = self.inner.lower_bound_in_slice(slice, t1)?;
            if local_lo >= local_hi {
                continue;
            }

            // Pick coarsest summary level with level.span <= spp (or within 2x when very close),
            // otherwise use batched page scan over L0.
            let chosen_level = slice
                .dir
                .levels
                .iter()
                .rev()
                .find(|lvl| lvl.span <= spp && lvl.count > 0);

            if let Some(level) = chosen_level {
                let n_lo = local_lo / level.span;
                let n_hi = local_hi.div_ceil(level.span).min(level.count);
                self.inner
                    .visit_summary_range(slice.seg_idx, level, n_lo, n_hi, |node| {
                        if node.count == 0 {
                            return;
                        }
                        if let Some(c) = col_of(node.t_first_ns.max(t0)) {
                            if node.min.is_finite() {
                                min[c] = if min[c].is_nan() {
                                    node.min
                                } else {
                                    min[c].min(node.min)
                                };
                            }
                            if node.max.is_finite() {
                                max[c] = if max[c].is_nan() {
                                    node.max
                                } else {
                                    max[c].max(node.max)
                                };
                            }
                        }
                    })?;
            } else {
                let l0_span = seg.l0_span;
                let n_lo = local_lo / l0_span;
                let n_hi = local_hi.div_ceil(l0_span).min(slice.dir.l0_count);
                self.inner
                    .visit_l0_range(slice.seg_idx, &slice.dir, n_lo, n_hi, |node| {
                        let lo_v = f64::from(node.min);
                        let hi_v = f64::from(node.max);
                        if !lo_v.is_finite() || !hi_v.is_finite() {
                            return;
                        }
                        if let Some(c) = col_of(node.t_first_ns.max(t0)) {
                            min[c] = if min[c].is_nan() {
                                lo_v
                            } else {
                                min[c].min(lo_v)
                            };
                            max[c] = if max[c].is_nan() {
                                hi_v
                            } else {
                                max[c].max(hi_v)
                            };
                        }
                    })?;
            }
        }
        Ok(())
    }

    fn merge_l1_range(
        &self,
        slice: &SeriesSegmentSlice,
        mut l1_lo: u64,
        l1_hi: u64,
        acc: &mut SummaryAcc,
    ) -> io::Result<()> {
        let levels = &slice.dir.levels;
        if levels.is_empty() || l1_lo >= l1_hi {
            return Ok(());
        }
        let fanout = self.inner.segments[slice.seg_idx].fanout;
        while l1_lo < l1_hi {
            let mut chosen = (0usize, 1u64);
            let mut step = 1u64;
            for lvl_idx in 1..levels.len() {
                let next_step = step.saturating_mul(fanout);
                if l1_lo.is_multiple_of(next_step) && l1_lo + next_step <= l1_hi {
                    chosen = (lvl_idx, next_step);
                    step = next_step;
                } else {
                    break;
                }
            }
            let (lvl_idx, l1_step) = chosen;
            let node_idx = l1_lo / l1_step;
            let node = self
                .inner
                .read_summary_node(slice.seg_idx, &levels[lvl_idx], node_idx)?;
            acc.merge_node(&node);
            l1_lo += l1_step;
        }
        Ok(())
    }

    fn search_subtree(
        &self,
        slice: &SeriesSegmentSlice,
        lvl_idx: usize,
        node_idx: u64,
        ctx: &mut SearchCtx<'_>,
    ) -> io::Result<bool> {
        let level = &slice.dir.levels[lvl_idx];
        let node = self
            .inner
            .read_summary_node(slice.seg_idx, level, node_idx)?;
        let node_t_start = node.t_first_ns;
        let node_t_end = if node_idx + 1 < level.count {
            self.inner
                .read_summary_node(slice.seg_idx, level, node_idx + 1)?
                .t_first_ns
        } else {
            slice.t_max_ns.saturating_add(1)
        };
        if node_t_end <= ctx.eff_t0 || node_t_start >= ctx.eff_t1 {
            return Ok(false);
        }
        if !node.may_match(&ctx.query.predicate) {
            ctx.pruned_blocks += 1;
            return Ok(false);
        }

        if lvl_idx == 0 {
            return self.search_leaf(slice, node_idx, ctx);
        }

        let fanout = self.inner.segments[slice.seg_idx].fanout;
        let child_lvl = lvl_idx - 1;
        let child_lo = node_idx * fanout;
        let child_hi = ((node_idx + 1) * fanout).min(slice.dir.levels[child_lvl].count);
        match ctx.query.direction {
            SearchDirection::Forward => {
                for child in child_lo..child_hi {
                    if self.search_subtree(slice, child_lvl, child, ctx)? {
                        return Ok(true);
                    }
                }
            }
            SearchDirection::Backward => {
                for child in (child_lo..child_hi).rev() {
                    if self.search_subtree(slice, child_lvl, child, ctx)? {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn search_leaf(
        &self,
        slice: &SeriesSegmentSlice,
        node_idx: u64,
        ctx: &mut SearchCtx<'_>,
    ) -> io::Result<bool> {
        ctx.scanned_blocks += 1;
        let l1_span = self.inner.segments[slice.seg_idx].l1_span;
        let block_lo = node_idx * l1_span;
        let block_hi = ((node_idx + 1) * l1_span).min(slice.dir.total_samples);
        let mut raw_t = Vec::with_capacity((block_hi - block_lo) as usize);
        let mut raw_v = Vec::with_capacity((block_hi - block_lo) as usize);
        self.inner
            .visit_local_range(slice, block_lo, block_hi, |_, t, v| {
                raw_t.push(t);
                raw_v.push(v);
                true
            })?;
        let prev_before = if block_lo > 0 {
            Some(self.inner.sample_at(slice, block_lo - 1)?)
        } else if slice.base_global_index > 0 {
            Some(self.sample_at_global(slice.base_global_index - 1)?)
        } else {
            None
        };

        match ctx.query.direction {
            SearchDirection::Forward => {
                let mut prev = prev_before;
                for (i, (&t, &v)) in raw_t.iter().zip(&raw_v).enumerate() {
                    let global_idx = slice.base_global_index + block_lo + i as u64;
                    ctx.last_scanned = global_idx;
                    if t >= ctx.eff_t0 && t < ctx.eff_t1 && ctx.query.predicate.matches(prev, t, v)
                    {
                        ctx.hits.push(SearchHit {
                            t_ns: t,
                            value: v,
                            index: global_idx,
                        });
                        if ctx.hits.len() >= ctx.query.limit {
                            return Ok(true);
                        }
                    }
                    prev = Some((t, v));
                }
            }
            SearchDirection::Backward => {
                for i in (0..raw_t.len()).rev() {
                    let t = raw_t[i];
                    let v = raw_v[i];
                    let prev = if i > 0 {
                        Some((raw_t[i - 1], raw_v[i - 1]))
                    } else {
                        prev_before
                    };
                    let global_idx = slice.base_global_index + block_lo + i as u64;
                    ctx.last_scanned = global_idx;
                    if t >= ctx.eff_t0 && t < ctx.eff_t1 && ctx.query.predicate.matches(prev, t, v)
                    {
                        ctx.hits.push(SearchHit {
                            t_ns: t,
                            value: v,
                            index: global_idx,
                        });
                        if ctx.hits.len() >= ctx.query.limit {
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    }
}

impl SeriesSource for ReplaySeries {
    fn id(&self) -> u32 {
        self.meta.id
    }

    fn meta(&self) -> SeriesMeta {
        self.meta.clone()
    }

    fn time_bounds(&self) -> Option<(i64, i64)> {
        self.t_min_ns.zip(self.t_max_ns)
    }

    fn total(&self) -> u64 {
        self.total_samples
    }

    fn columns(&self, t0: i64, t1: i64, min: &mut [f64], max: &mut [f64]) {
        min.fill(f64::NAN);
        max.fill(f64::NAN);
        if min.is_empty() || t1 <= t0 {
            return;
        }
        let (s_lo, s_hi) = self.overlapping_slice_range(t0, t1);
        if s_lo >= s_hi {
            return;
        }
        let Ok(g_lo) = self.lower_bound_global(t0) else {
            return;
        };
        let Ok(g_hi) = self.lower_bound_global(t1) else {
            return;
        };
        if g_lo >= g_hi {
            return;
        }
        let spp = (g_hi - g_lo) / (min.len() as u64).max(1);
        if spp >= RAW_COLUMN_SPP_THRESHOLD {
            let _ = self.columns_from_pyramid(t0, t1, spp, s_lo, s_hi, min, max);
            return;
        }
        let cols = min.len() as i128;
        let span_ns = i128::from(t1 - t0);
        for slice in &self.slices[s_lo..s_hi] {
            let Ok(lo) = self.inner.lower_bound_in_slice(slice, t0) else {
                return;
            };
            let Ok(hi) = self.inner.lower_bound_in_slice(slice, t1) else {
                return;
            };
            let _ = self.inner.visit_local_range(slice, lo, hi, |_, t, v| {
                if v.is_finite() && t >= t0 && t < t1 {
                    let c = ((i128::from(t - t0) * cols / span_ns) as usize).min(min.len() - 1);
                    min[c] = if min[c].is_nan() { v } else { min[c].min(v) };
                    max[c] = if max[c].is_nan() { v } else { max[c].max(v) };
                }
                true
            });
        }
    }

    fn raw_window(&self, t0: i64, t1: i64, max_points: usize) -> Option<RawWindow> {
        if self.total_samples == 0 || t1 <= t0 {
            return Some(RawWindow::default());
        }
        let start = self.lower_bound_global(t0).ok()?;
        let end = self.lower_bound_global(t1).ok()?;
        let left = start.saturating_sub(1);
        let right = (end + 1).min(self.total_samples);
        let len = (right - left) as usize;
        if len > max_points {
            return None;
        }
        let mut t = Vec::with_capacity(len);
        let mut v = Vec::with_capacity(len);
        let mut cur = left;
        while cur < right {
            let (slice, local_lo) = self.global_to_slice(cur)?;
            let local_hi = (right - slice.base_global_index).min(slice.dir.total_samples);
            self.inner
                .visit_local_range(slice, local_lo, local_hi, |_, ts, val| {
                    t.push(ts);
                    v.push(val);
                    true
                })
                .ok()?;
            cur = slice.base_global_index + local_hi;
        }
        Some(RawWindow { t, v })
    }

    fn read_range(&self, t0: i64, t1: i64, max_points: usize) -> io::Result<RawWindow> {
        if self.total_samples == 0 || max_points == 0 || t1 <= t0 {
            return Ok(RawWindow::default());
        }
        let start = self.lower_bound_global(t0)?;
        let end = self.lower_bound_global(t1)?;
        let right = end.min(start.saturating_add(max_points as u64));
        let len = (right - start) as usize;
        let mut t = Vec::with_capacity(len);
        let mut v = Vec::with_capacity(len);
        let mut cur = start;
        while cur < right {
            let Some((slice, local_lo)) = self.global_to_slice(cur) else {
                break;
            };
            let local_hi = (right - slice.base_global_index).min(slice.dir.total_samples);
            self.inner
                .visit_local_range(slice, local_lo, local_hi, |_, ts, val| {
                    t.push(ts);
                    v.push(val);
                    true
                })?;
            cur = slice.base_global_index + local_hi;
        }
        Ok(RawWindow { t, v })
    }

    fn stats(&self, t0: i64, t1: i64) -> io::Result<SeriesStats> {
        let (s_lo, s_hi) = self.overlapping_slice_range(t0, t1);
        if s_lo >= s_hi {
            return Ok(SeriesStats::default());
        }
        let mut acc = SummaryAcc::new();
        let mut first_t: Option<i64> = None;
        let mut last_t: Option<i64> = None;

        for slice in &self.slices[s_lo..s_hi] {
            let lo = self.inner.lower_bound_in_slice(slice, t0)?;
            let hi = self.inner.lower_bound_in_slice(slice, t1)?;
            if lo >= hi {
                continue;
            }
            let (seg_first_t, _) = self.inner.sample_at(slice, lo)?;
            let (seg_last_t, _) = self.inner.sample_at(slice, hi - 1)?;
            first_t = Some(first_t.map_or(seg_first_t, |p| p.min(seg_first_t)));
            last_t = Some(last_t.map_or(seg_last_t, |p| p.max(seg_last_t)));

            let l1_span = self.inner.segments[slice.seg_idx].l1_span;
            let l1_start = lo.div_ceil(l1_span);
            let l1_end = hi / l1_span;

            if l1_start >= l1_end || slice.dir.levels.is_empty() {
                let mut prev = if lo > 0 {
                    Some(self.inner.sample_at(slice, lo - 1)?)
                } else if slice.base_global_index > 0 {
                    Some(self.sample_at_global(slice.base_global_index - 1)?)
                } else {
                    None
                };
                self.inner.visit_local_range(slice, lo, hi, |_, t, v| {
                    acc.push(t, v, prev);
                    prev = Some((t, v));
                    true
                })?;
            } else {
                let left_end = l1_start * l1_span;
                if lo < left_end {
                    let mut prev = if lo > 0 {
                        Some(self.inner.sample_at(slice, lo - 1)?)
                    } else if slice.base_global_index > 0 {
                        Some(self.sample_at_global(slice.base_global_index - 1)?)
                    } else {
                        None
                    };
                    self.inner
                        .visit_local_range(slice, lo, left_end, |_, t, v| {
                            acc.push(t, v, prev);
                            prev = Some((t, v));
                            true
                        })?;
                }
                self.merge_l1_range(slice, l1_start, l1_end, &mut acc)?;
                let right_start = l1_end * l1_span;
                if right_start < hi {
                    let mut prev = Some(self.inner.sample_at(slice, right_start - 1)?);
                    self.inner
                        .visit_local_range(slice, right_start, hi, |_, t, v| {
                            acc.push(t, v, prev);
                            prev = Some((t, v));
                            true
                        })?;
                }
            }
        }
        let span = first_t.zip(last_t).map(|(a, b)| b.saturating_sub(a));
        Ok(acc.to_stats(span))
    }

    fn search(&self, query: &SearchQuery) -> io::Result<SearchPage> {
        if self.total_samples == 0 || query.limit == 0 || query.t1 <= query.t0 {
            return Ok(SearchPage {
                scanned_ratio: 1.0,
                ..SearchPage::default()
            });
        }
        let (eff_t0, eff_t1) = match (query.cursor_ns, query.direction) {
            (Some(c), SearchDirection::Forward) => (query.t0.max(c.saturating_add(1)), query.t1),
            (Some(c), SearchDirection::Backward) => (query.t0, query.t1.min(c)),
            (None, _) => (query.t0, query.t1),
        };
        if eff_t1 <= eff_t0 {
            return Ok(SearchPage {
                scanned_ratio: 1.0,
                ..SearchPage::default()
            });
        }
        let (s_lo, s_hi) = self.overlapping_slice_range(eff_t0, eff_t1);
        if s_lo >= s_hi {
            return Ok(SearchPage {
                scanned_ratio: 1.0,
                ..SearchPage::default()
            });
        }
        let g_lo = self.lower_bound_global(eff_t0)?;
        let g_hi = self.lower_bound_global(eff_t1)?;
        let total_span = (g_hi.saturating_sub(g_lo)).max(1) as f64;

        let mut ctx = SearchCtx {
            eff_t0,
            eff_t1,
            query,
            hits: Vec::new(),
            pruned_blocks: 0,
            scanned_blocks: 0,
            last_scanned: match query.direction {
                SearchDirection::Forward => g_lo,
                SearchDirection::Backward => g_hi,
            },
        };
        let mut truncated = false;
        let slice_indices: Vec<usize> = match query.direction {
            SearchDirection::Forward => (s_lo..s_hi).collect(),
            SearchDirection::Backward => (s_lo..s_hi).rev().collect(),
        };

        for s_idx in slice_indices {
            let slice = &self.slices[s_idx];
            if let Some(ref root_dto) = slice.dir.root {
                let root = SummaryNode::from(root_dto);
                if !root.may_match(&query.predicate) {
                    ctx.pruned_blocks += 1;
                    continue;
                }
            }
            if slice.dir.levels.is_empty() {
                continue;
            }
            let top_lvl = slice.dir.levels.len() - 1;
            let top_count = slice.dir.levels[top_lvl].count;
            let top_nodes: Vec<u64> = match query.direction {
                SearchDirection::Forward => (0..top_count).collect(),
                SearchDirection::Backward => (0..top_count).rev().collect(),
            };
            for node_idx in top_nodes {
                if self.search_subtree(slice, top_lvl, node_idx, &mut ctx)? {
                    truncated = true;
                    break;
                }
            }
            if truncated {
                break;
            }
        }

        let (next_cursor_ns, scanned_ratio) = if truncated {
            let progressed = match query.direction {
                SearchDirection::Forward => ctx.last_scanned.saturating_sub(g_lo) + 1,
                SearchDirection::Backward => g_hi.saturating_sub(ctx.last_scanned),
            };
            (
                ctx.hits.last().map(|h| h.t_ns),
                (progressed as f64 / total_span).clamp(0.0, 1.0),
            )
        } else {
            (None, 1.0)
        };

        Ok(SearchPage {
            hits: ctx.hits,
            next_cursor_ns,
            scanned_ratio,
            pruned_blocks: ctx.pruned_blocks,
            scanned_blocks: ctx.scanned_blocks,
        })
    }

    fn sample_before(&self, t0: i64) -> io::Result<Option<f64>> {
        let idx = self.lower_bound_global(t0)?;
        if idx == 0 {
            return Ok(None);
        }
        Ok(Some(self.sample_at_global(idx - 1)?.1))
    }

    fn read_range_chunk(
        &self,
        t0: i64,
        t1: i64,
        cursor: u64,
        limit: usize,
    ) -> io::Result<(Vec<(i64, f64)>, u64)> {
        if self.total_samples == 0 || limit == 0 || t1 <= t0 {
            return Ok((Vec::new(), cursor));
        }
        let range_start = self.lower_bound_global(t0)?;
        let start = cursor.max(range_start);
        let end = self.lower_bound_global(t1)?;
        if start >= end {
            return Ok((Vec::new(), end));
        }
        let right = end.min(start.saturating_add(limit as u64));
        let mut out = Vec::with_capacity((right - start) as usize);
        let mut cur = start;
        while cur < right {
            let Some((slice, local_lo)) = self.global_to_slice(cur) else {
                break;
            };
            let local_hi = (right - slice.base_global_index).min(slice.dir.total_samples);
            self.inner
                .visit_local_range(slice, local_lo, local_hi, |_, t, v| {
                    out.push((t, v));
                    true
                })?;
            cur = slice.base_global_index + local_hi;
        }
        Ok((out, right))
    }
}
