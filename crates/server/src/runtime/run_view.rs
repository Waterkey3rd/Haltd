//! Read-only [`TimelineView`] adapter over an offline `HLREC v3` [`OpenedRun`].
//!
//! Lets the main Timeline canvas, cursor stats, search, FFT, and CSV export
//! reuse the exact binary/JSON query pipeline on sealed historical Runs with
//! arbitrary sample counts (no ring cap and no full-JSON snapshot materialization).

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use haltd_run::{BoundaryKind, OpenedRun, SampleValue};
use serde_json::json;
use tsdb::{
    Event, EventKind, RawWindow, SearchDirection, SearchHit, SearchPage, SearchQuery, SeriesMeta,
    SeriesSource, SeriesStats, SummaryAcc, TimelineView,
};

struct OfflineRunSeries {
    meta: SeriesMeta,
    ts: Vec<i64>,
    vs: Vec<f64>,
}

impl OfflineRunSeries {
    fn new(meta: SeriesMeta, mut samples: Vec<(i64, f64)>) -> Self {
        if samples.windows(2).any(|w| w[0].0 > w[1].0) {
            samples.sort_by_key(|(t, _)| *t);
        }
        let mut ts = Vec::with_capacity(samples.len());
        let mut vs = Vec::with_capacity(samples.len());
        for (t, v) in samples {
            ts.push(t);
            vs.push(v);
        }
        Self { meta, ts, vs }
    }

    fn lower_bound(&self, t: i64) -> usize {
        self.ts.partition_point(|&x| x < t)
    }

    fn min_max(&self, start: usize, end: usize) -> (f64, f64) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &v in &self.vs[start..end] {
            if v.is_finite() {
                if v < lo {
                    lo = v;
                }
                if v > hi {
                    hi = v;
                }
            }
        }
        (lo, hi)
    }
}

impl SeriesSource for OfflineRunSeries {
    fn id(&self) -> u32 {
        self.meta.id
    }

    fn meta(&self) -> SeriesMeta {
        self.meta.clone()
    }

    fn time_bounds(&self) -> Option<(i64, i64)> {
        Some((*self.ts.first()?, *self.ts.last()?))
    }

    fn total(&self) -> u64 {
        self.ts.len() as u64
    }

    fn columns(&self, t0: i64, t1: i64, min: &mut [f64], max: &mut [f64]) {
        let columns = min.len().min(max.len());
        if columns == 0 {
            return;
        }
        let span = i128::from(t1) - i128::from(t0);
        if self.ts.is_empty() || span <= 0 {
            min.fill(f64::NAN);
            max.fill(f64::NAN);
            return;
        }
        let mut idx = self.lower_bound(t0);
        let limit = self.lower_bound(t1);
        for col in 0..columns {
            let end = t0 + (span * (col as i128 + 1) / columns as i128) as i64;
            if idx >= limit || self.ts[idx] >= end {
                min[col] = f64::NAN;
                max[col] = f64::NAN;
                continue;
            }
            let mut next = idx;
            while next < limit && self.ts[next] < end {
                next += 1;
            }
            let (lo, hi) = self.min_max(idx, next);
            min[col] = if lo.is_finite() { lo } else { f64::NAN };
            max[col] = if hi.is_finite() { hi } else { f64::NAN };
            idx = next;
        }
    }

    fn raw_window(&self, t0: i64, t1: i64, max_points: usize) -> Option<RawWindow> {
        if self.ts.is_empty() {
            return Some(RawWindow::default());
        }
        let start = self.lower_bound(t0);
        let end = self.lower_bound(t1);
        let left = start.saturating_sub(1);
        let right = if end < self.ts.len() { end + 1 } else { end };
        if right.saturating_sub(left) > max_points {
            return None;
        }
        Some(RawWindow {
            t: self.ts[left..right].to_vec(),
            v: self.vs[left..right].to_vec(),
        })
    }

    fn read_range(&self, t0: i64, t1: i64, max_points: usize) -> io::Result<RawWindow> {
        if self.ts.is_empty() || max_points == 0 || t1 <= t0 {
            return Ok(RawWindow::default());
        }
        let start = self.lower_bound(t0);
        let end = self.lower_bound(t1);
        let take = end.saturating_sub(start).min(max_points);
        Ok(RawWindow {
            t: self.ts[start..start + take].to_vec(),
            v: self.vs[start..start + take].to_vec(),
        })
    }

    fn stats(&self, t0: i64, t1: i64) -> io::Result<SeriesStats> {
        if self.ts.is_empty() || t1 <= t0 {
            return Ok(SeriesStats::default());
        }
        let start = self.lower_bound(t0);
        let end = self.lower_bound(t1);
        let mut acc = SummaryAcc::new();
        let mut prev = (start > 0).then(|| (self.ts[start - 1], self.vs[start - 1]));
        for i in start..end {
            let cur = (self.ts[i], self.vs[i]);
            acc.push(cur.0, cur.1, prev);
            prev = Some(cur);
        }
        Ok(acc.to_stats(Some(t1.saturating_sub(t0))))
    }

    fn search(&self, query: &SearchQuery) -> io::Result<SearchPage> {
        if self.ts.is_empty() || query.limit == 0 || query.t1 <= query.t0 {
            return Ok(SearchPage::default());
        }
        let start = self.lower_bound(query.t0);
        let end = self.lower_bound(query.t1);
        let mut hits = Vec::new();
        let mut next_cursor_ns = None;
        match query.direction {
            SearchDirection::Forward => {
                let scan_start = match query.cursor_ns {
                    Some(c) => self.lower_bound(c.saturating_add(1)).max(start),
                    None => start,
                };
                for i in scan_start..end {
                    let prev = (i > 0).then(|| (self.ts[i - 1], self.vs[i - 1]));
                    if query.predicate.matches(prev, self.ts[i], self.vs[i]) {
                        if hits.len() == query.limit {
                            next_cursor_ns = hits.last().map(|h: &SearchHit| h.t_ns);
                            break;
                        }
                        hits.push(SearchHit {
                            t_ns: self.ts[i],
                            value: self.vs[i],
                            index: i as u64,
                        });
                    }
                }
            }
            SearchDirection::Backward => {
                let scan_end = match query.cursor_ns {
                    Some(c) => self.lower_bound(c).min(end),
                    None => end,
                };
                for i in (start..scan_end).rev() {
                    let prev = (i > 0).then(|| (self.ts[i - 1], self.vs[i - 1]));
                    if query.predicate.matches(prev, self.ts[i], self.vs[i]) {
                        if hits.len() == query.limit {
                            next_cursor_ns = hits.last().map(|h: &SearchHit| h.t_ns);
                            break;
                        }
                        hits.push(SearchHit {
                            t_ns: self.ts[i],
                            value: self.vs[i],
                            index: i as u64,
                        });
                    }
                }
            }
        }
        Ok(SearchPage {
            hits,
            next_cursor_ns,
            scanned_ratio: 1.0,
            pruned_blocks: 0,
            scanned_blocks: 1,
        })
    }

    fn sample_before(&self, t0: i64) -> io::Result<Option<f64>> {
        let idx = self.lower_bound(t0);
        if idx == 0 {
            return Ok(None);
        }
        Ok(Some(self.vs[idx - 1]))
    }

    fn read_range_chunk(
        &self,
        t0: i64,
        t1: i64,
        cursor: u64,
        limit: usize,
    ) -> io::Result<(Vec<(i64, f64)>, u64)> {
        if self.ts.is_empty() || limit == 0 || t1 <= t0 {
            return Ok((Vec::new(), cursor));
        }
        let start = self.lower_bound(t0);
        let end = self.lower_bound(t1);
        let from = start.saturating_add(cursor as usize).min(end);
        let to = from.saturating_add(limit).min(end);
        let out = self.ts[from..to]
            .iter()
            .copied()
            .zip(self.vs[from..to].iter().copied())
            .collect();
        Ok((out, (to - start) as u64))
    }
}

/// Immutable timeline view built from an offline `HLREC v3` [`OpenedRun`].
pub struct OfflineRunView {
    origin_ns: i64,
    revision: u64,
    series: BTreeMap<u32, Arc<OfflineRunSeries>>,
    events: Vec<Event>,
    bounds: Option<(i64, i64)>,
}

impl OfflineRunView {
    pub fn from_opened(run: &OpenedRun) -> Self {
        let summary = run.summary();
        let mut buckets: BTreeMap<u32, Vec<(i64, f64)>> = BTreeMap::new();
        for source in run.sources() {
            buckets.entry(source.id.0).or_default();
        }
        let mut min_t: Option<i64> = None;
        let mut max_t: Option<i64> = None;
        for batch in run.iter_batches() {
            let entry = buckets.entry(batch.source_id.0).or_default();
            for s in &batch.samples {
                let v = match s.value {
                    SampleValue::Value(x) => x,
                    SampleValue::Missing | SampleValue::Invalid => f64::NAN,
                };
                min_t = Some(min_t.map_or(s.host_capture_ns, |m| m.min(s.host_capture_ns)));
                max_t = Some(max_t.map_or(s.host_capture_ns, |m| m.max(s.host_capture_ns)));
                entry.push((s.host_capture_ns, v));
            }
        }
        let bounds = min_t.zip(max_t).or(summary.actual_bounds_ns);
        let origin_ns = bounds.map_or(summary.created_host_ns, |(lo, _)| lo);
        let names: BTreeMap<u32, String> = run
            .sources()
            .iter()
            .map(|s| (s.id.0, s.name.clone()))
            .collect();
        let mut series = BTreeMap::new();
        for (id, samples) in buckets {
            let name = names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("source_{id}"));
            let meta = SeriesMeta {
                id,
                name,
                group: None,
                color: None,
            };
            series.insert(id, Arc::new(OfflineRunSeries::new(meta, samples)));
        }
        let mut events: Vec<Event> = run
            .boundaries()
            .into_iter()
            .map(|ev| {
                let (kind, detail) = match ev.kind {
                    BoundaryKind::Reset => (EventKind::Reset, json!({"boundary": "reset"})),
                    BoundaryKind::Stop => (EventKind::Halted, json!({"boundary": "stop"})),
                    BoundaryKind::Resume => (EventKind::Resumed, json!({"boundary": "resume"})),
                    BoundaryKind::BuildChanged { firmware_digest } => (
                        EventKind::Reload,
                        json!({"boundary": "buildChanged", "firmwareDigest": firmware_digest}),
                    ),
                    BoundaryKind::Gap {
                        source_id,
                        missed_samples,
                        reason,
                    } => (
                        EventKind::SamplingChanged,
                        json!({
                            "boundary": "gap",
                            "sourceId": source_id.map(|s| s.0),
                            "missedSamples": missed_samples,
                            "reason": reason,
                        }),
                    ),
                    BoundaryKind::ClockReanchor {
                        previous_epoch,
                        new_epoch,
                    } => (
                        EventKind::SamplingChanged,
                        json!({
                            "boundary": "clockReanchor",
                            "previousEpoch": previous_epoch,
                            "newEpoch": new_epoch,
                        }),
                    ),
                    BoundaryKind::End => (EventKind::Disconnected, json!({"boundary": "end"})),
                };
                Event {
                    seq: ev.seq,
                    t: ev.host_time_ns,
                    kind,
                    detail,
                }
            })
            .collect();
        events.sort_by_key(|e| e.t);
        Self {
            origin_ns,
            revision: run.revision().0.max(1),
            series,
            events,
            bounds,
        }
    }

    pub fn origin_ns(&self) -> i64 {
        self.origin_ns
    }

    pub fn bounds_ns(&self) -> Option<(i64, i64)> {
        self.bounds
    }
}

impl TimelineView for OfflineRunView {
    fn list_series(&self) -> Vec<Arc<dyn SeriesSource>> {
        self.series
            .values()
            .cloned()
            .map(|s| s as Arc<dyn SeriesSource>)
            .collect()
    }

    fn get_series(&self, id: u32) -> Option<Arc<dyn SeriesSource>> {
        self.series
            .get(&id)
            .cloned()
            .map(|s| s as Arc<dyn SeriesSource>)
    }

    fn events_in(&self, t0: i64, t1: i64) -> Vec<Event> {
        self.events
            .iter()
            .filter(|e| e.t >= t0 && e.t <= t1)
            .cloned()
            .collect()
    }

    fn time_bounds(&self) -> Option<(i64, i64)> {
        self.bounds
    }

    fn revision(&self) -> u64 {
        self.revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haltd_contracts::RunId;
    use haltd_run::{Batch, RunConfig, RunEngine, RunMetadata, SamplePoint, SourceDesc, SourceId};
    use tsdb::SearchPredicate;

    #[test]
    fn offline_run_view_serves_large_lod_raw_stats_and_search() {
        let tmp = std::env::temp_dir().join(format!(
            "haltd_run_view_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cfg = RunConfig::new(&tmp);
        let run_id = RunId::generate().unwrap();
        let origin = 1_000_000_000i64;
        let engine =
            RunEngine::create_with_metadata(cfg, RunMetadata::new(run_id, None, origin)).unwrap();
        engine
            .register_source(SourceDesc {
                id: SourceId(7),
                name: "g_counter".to_owned(),
                unit: Some("cnt".to_owned()),
                schema_rev: 1,
                time_quality: haltd_run::TimeQuality::HostCaptureOnly,
            })
            .unwrap();
        // Exceed the old 50k JSON snapshot cap (60k points).
        let n = 60_000usize;
        let mut samples = Vec::with_capacity(n);
        for i in 0..n {
            samples.push(SamplePoint {
                source_seq: i as u64,
                host_capture_ns: origin + (i as i64) * 1_000_000,
                raw_tick: None,
                value: if i == 100 {
                    SampleValue::Missing
                } else {
                    SampleValue::Value((i % 100) as f64)
                },
            });
        }
        engine
            .append_batch(Batch {
                source_id: SourceId(7),
                schema_rev: 1,
                samples,
            })
            .unwrap();
        let _ = engine.seal().unwrap();
        let opened = OpenedRun::open(&tmp).unwrap();
        let view = OfflineRunView::from_opened(&opened);
        assert_eq!(view.origin_ns(), origin);
        let s = view.get_series(7).unwrap();
        assert_eq!(s.total(), n as u64);

        let mut min = vec![0.0; 10];
        let mut max = vec![0.0; 10];
        s.columns(origin, origin + (n as i64) * 1_000_000, &mut min, &mut max);
        assert!(min.iter().all(|v| *v == 0.0));
        assert!(max.iter().all(|v| *v == 99.0));

        assert!(s.raw_window(origin, origin + 10_000_000_000, 100).is_none());
        let raw = s.raw_window(origin, origin + 50_000_000, 100).unwrap();
        assert_eq!(raw.t.len(), 51);

        let stats = s.stats(origin, origin + 200_000_000).unwrap();
        assert!(stats.has_nan);
        assert_eq!(stats.min, Some(0.0));
        assert_eq!(stats.max, Some(99.0));

        let hits = s
            .search(&SearchQuery {
                t0: origin,
                t1: origin + 1_000_000_000,
                predicate: SearchPredicate::ValueIn { lo: 99.0, hi: 99.0 },
                direction: SearchDirection::Forward,
                limit: 10,
                cursor_ns: None,
            })
            .unwrap();
        assert!(!hits.hits.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
