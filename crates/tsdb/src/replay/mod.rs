//! Disk-backed segmented replay engine using `read_exact_at` + fixed-budget LRU caches.

mod cache;
mod series;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::index::{
    hlidx_path_for, read_index_directory, rebuild_index_from_hlrec, IndexDirectory,
};
use crate::lru::ByteLru;
use crate::record::{RecoveryInfo, SessionMeta};
use crate::rolling::read_manifest;
use crate::view::{SeriesSource, TimelineView};
use crate::{Event, SeriesMeta};

use cache::{ReplayCaches, ReplayInner, SegmentFiles, SeriesSegmentSlice};
pub use series::ReplaySeries;

pub const DEFAULT_FRAME_CACHE_BYTES: usize = 48 * 1024 * 1024;
pub const DEFAULT_IDX_CACHE_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_OPEN_FILES: usize = 64;

/// Configuration for [`ReplayStore`] memory and file-handle budgets.
#[derive(Clone, Copy, Debug)]
pub struct ReplayOptions {
    pub frame_cache_bytes: usize,
    pub idx_cache_bytes: usize,
    pub max_open_files: usize,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self {
            frame_cache_bytes: DEFAULT_FRAME_CACHE_BYTES,
            idx_cache_bytes: DEFAULT_IDX_CACHE_BYTES,
            max_open_files: DEFAULT_MAX_OPEN_FILES,
        }
    }
}

/// Disk-backed segmented recording viewer implementing [`TimelineView`].
pub struct ReplayStore {
    series: BTreeMap<u32, Arc<ReplaySeries>>,
    events: Vec<Event>,
    t_min_ns: Option<i64>,
    t_max_ns: Option<i64>,
    total_samples: u64,
    total_bytes: u64,
    segment_count: usize,
    session_meta: Option<SessionMeta>,
    recovery: RecoveryInfo,
    inner: Arc<ReplayInner>,
}

impl ReplayStore {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with_options(path, ReplayOptions::default())
    }

    pub fn open_with_options(path: &Path, opts: ReplayOptions) -> io::Result<Self> {
        let seg_paths = collect_segment_paths(path)?;
        if seg_paths.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no HLREC v2 segments found under {}", path.display()),
            ));
        }

        let mut segments = Vec::with_capacity(seg_paths.len());
        let mut dirs = Vec::with_capacity(seg_paths.len());
        let mut recovery = RecoveryInfo::default();
        let mut total_bytes = 0u64;
        let mut session_meta: Option<SessionMeta> = None;

        for (seg_idx, (hlrec_path, is_active)) in seg_paths.into_iter().enumerate() {
            let hlrec_len = fs::metadata(&hlrec_path)?.len();
            total_bytes = total_bytes.saturating_add(hlrec_len);
            let companion = hlidx_path_for(&hlrec_path);
            let (hlidx_path, temp_hlidx, dir) = load_or_build_segment_index(
                &hlrec_path,
                &companion,
                hlrec_len,
                is_active,
                seg_idx,
                &mut recovery,
            )?;
            if session_meta.is_none() {
                session_meta = dir.session_meta.clone();
            }
            let hlidx_len = fs::metadata(&hlidx_path)?.len();
            segments.push(SegmentFiles {
                hlrec_path,
                hlidx_path,
                hlidx_len,
                l0_span: u64::from(dir.l0_span.max(1)),
                l1_span: u64::from(dir.l1_span.max(1)),
                fanout: u64::from(dir.fanout.max(2)),
                temp_hlidx,
            });
            dirs.push(dir);
        }

        let segment_count = segments.len();
        let inner = Arc::new(ReplayInner {
            segments,
            caches: Mutex::new(ReplayCaches {
                handles: ByteLru::new(opts.max_open_files, opts.max_open_files),
                idx_pages: ByteLru::new(opts.idx_cache_bytes, usize::MAX),
                frames: ByteLru::new(opts.frame_cache_bytes, usize::MAX),
            }),
        });

        let mut per_series: BTreeMap<u32, (SeriesMeta, Vec<SeriesSegmentSlice>)> = BTreeMap::new();
        let mut events = Vec::new();
        let mut total_samples = 0u64;
        let mut t_min: Option<i64> = None;
        let mut t_max: Option<i64> = None;

        for (seg_idx, dir) in dirs.into_iter().enumerate() {
            events.extend(dir.events);
            for s_dir in dir.series {
                if s_dir.total_samples == 0 {
                    per_series
                        .entry(s_dir.meta.id)
                        .or_insert_with(|| (s_dir.meta.clone(), Vec::new()));
                    continue;
                }
                let (Some(lo), Some(hi)) = (s_dir.t_min_ns, s_dir.t_max_ns) else {
                    continue;
                };
                total_samples = total_samples.saturating_add(s_dir.total_samples);
                t_min = Some(t_min.map_or(lo, |p| p.min(lo)));
                t_max = Some(t_max.map_or(hi, |p| p.max(hi)));

                let entry = per_series
                    .entry(s_dir.meta.id)
                    .or_insert_with(|| (s_dir.meta.clone(), Vec::new()));
                let base_global_index = entry
                    .1
                    .last()
                    .map_or(0, |last| last.base_global_index + last.dir.total_samples);
                entry.1.push(SeriesSegmentSlice {
                    seg_idx,
                    dir: s_dir,
                    base_global_index,
                    t_min_ns: lo,
                    t_max_ns: hi,
                });
            }
        }

        events.sort_by_key(|e| (e.t, e.seq));
        for (i, ev) in events.iter_mut().enumerate() {
            ev.seq = (i + 1) as u64;
            t_min = Some(t_min.map_or(ev.t, |p| p.min(ev.t)));
            t_max = Some(t_max.map_or(ev.t, |p| p.max(ev.t)));
        }

        let mut series = BTreeMap::new();
        for (id, (meta, slices)) in per_series {
            let s_total: u64 = slices.iter().map(|s| s.dir.total_samples).sum();
            let s_min = slices.first().map(|s| s.t_min_ns);
            let s_max = slices.last().map(|s| s.t_max_ns);
            series.insert(
                id,
                Arc::new(ReplaySeries {
                    meta,
                    total_samples: s_total,
                    t_min_ns: s_min,
                    t_max_ns: s_max,
                    slices,
                    inner: Arc::clone(&inner),
                }),
            );
        }

        Ok(Self {
            series,
            events,
            t_min_ns: t_min,
            t_max_ns: t_max,
            total_samples,
            total_bytes,
            segment_count,
            session_meta,
            recovery,
            inner,
        })
    }

    pub fn total_samples(&self) -> u64 {
        self.total_samples
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn segment_count(&self) -> usize {
        self.segment_count
    }

    pub fn session_meta(&self) -> Option<&SessionMeta> {
        self.session_meta.as_ref()
    }

    pub fn recovery(&self) -> RecoveryInfo {
        self.recovery
    }

    pub fn cache_bytes(&self) -> usize {
        self.inner.cache_bytes()
    }
}

impl TimelineView for ReplayStore {
    fn list_series(&self) -> Vec<Arc<dyn SeriesSource>> {
        self.series
            .values()
            .map(|s| Arc::clone(s) as Arc<dyn SeriesSource>)
            .collect()
    }

    fn get_series(&self, id: u32) -> Option<Arc<dyn SeriesSource>> {
        self.series
            .get(&id)
            .map(|s| Arc::clone(s) as Arc<dyn SeriesSource>)
    }

    fn events_in(&self, t0: i64, t1: i64) -> Vec<Event> {
        let start = self.events.partition_point(|e| e.t < t0);
        let end = self.events.partition_point(|e| e.t < t1);
        self.events[start..end].to_vec()
    }

    fn time_bounds(&self) -> Option<(i64, i64)> {
        self.t_min_ns.zip(self.t_max_ns)
    }

    fn revision(&self) -> u64 {
        1
    }
}

fn collect_segment_paths(path: &Path) -> io::Result<Vec<(PathBuf, bool)>> {
    if path.is_file() {
        return Ok(vec![(path.to_path_buf(), false)]);
    }
    if !path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("recording path not found: {}", path.display()),
        ));
    }
    if let Some(mf) = read_manifest(path) {
        let mut out = Vec::new();
        for seg in mf.segments {
            let p = path.join(&seg.file);
            if p.is_file() {
                out.push((p, seg.status == "active"));
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    let mut files: Vec<PathBuf> = fs::read_dir(path)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("hlrec"))
        })
        .collect();
    files.sort();
    Ok(files.into_iter().map(|p| (p, false)).collect())
}

fn load_or_build_segment_index(
    hlrec_path: &Path,
    companion: &Path,
    hlrec_len: u64,
    is_active: bool,
    seg_idx: usize,
    recovery: &mut RecoveryInfo,
) -> io::Result<(PathBuf, bool, IndexDirectory)> {
    if !is_active && companion.is_file() {
        if let Ok(dir) = read_index_directory(companion) {
            if dir.hlrec_bytes == hlrec_len {
                return Ok((companion.to_path_buf(), false, dir));
            }
        }
    }
    if !is_active {
        if let Ok((dir, recov)) = rebuild_index_from_hlrec(hlrec_path, companion) {
            merge_recovery(recovery, recov);
            return Ok((companion.to_path_buf(), false, dir));
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = std::env::temp_dir().join(format!(
        "haltd-replay-{}-{stamp}-{seg_idx}.hlidx",
        std::process::id()
    ));
    let (dir, recov) = rebuild_index_from_hlrec(hlrec_path, &temp)?;
    merge_recovery(recovery, recov);
    Ok((temp, true, dir))
}

fn merge_recovery(dst: &mut RecoveryInfo, src: RecoveryInfo) {
    dst.recovered |= src.recovered;
    dst.dropped_tail_bytes = dst
        .dropped_tail_bytes
        .saturating_add(src.dropped_tail_bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{encode_samples_v2, HLREC_MAGIC_V2, TAG_SAMPLES, TAG_SERIES};
    use crate::index::LiveIndexWriter;
    use crate::segment::write_frame;
    use crate::summary::{SearchDirection, SearchPredicate, SearchQuery};
    use std::fs::File;
    use std::io::Write;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("haltd-replay-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replay_store_matches_naive_lod_stats_and_pruned_search_across_segments() {
        let dir = temp_dir("multi-seg");
        let meta = SeriesMeta {
            id: 1,
            name: "current_mA".to_owned(),
            group: Some("motor".to_owned()),
            color: None,
        };
        let mut all_samples: Vec<(i64, f64)> = Vec::new();
        let total_pts = 50_000usize;
        for i in 0..total_pts {
            let t = i as i64 * 1_000_000;
            let mut v = (i as f64 * 0.005).sin() * 20.0 + 100.0;
            if i == 37_777 {
                v = 999.5;
            }
            all_samples.push((t, v));
        }

        for seg_idx in 0..2usize {
            let seg_path = dir.join(format!("seg_{seg_idx:06}.hlrec"));
            let idx_path = hlidx_path_for(&seg_path);
            let mut live = LiveIndexWriter::create(idx_path, None).unwrap();
            live.register_series(meta.clone());
            let mut f = File::create(&seg_path).unwrap();
            f.write_all(HLREC_MAGIC_V2).unwrap();
            let mb = serde_json::to_vec(&meta).unwrap();
            write_frame(&mut f, TAG_SERIES, &mb).unwrap();
            let mut off = (HLREC_MAGIC_V2.len() + 5 + mb.len()) as u64;

            let slice = &all_samples[seg_idx * 25_000..(seg_idx + 1) * 25_000];
            for chunk in slice.chunks(2500) {
                let ts: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
                let vs: Vec<f64> = chunk.iter().map(|(_, v)| *v).collect();
                let payload = encode_samples_v2(1, &ts, &vs);
                write_frame(&mut f, TAG_SAMPLES, &payload).unwrap();
                let fb = (5 + payload.len()) as u32;
                live.push_frame(1, off, fb, &ts, &vs).unwrap();
                off += u64::from(fb);
            }
            live.seal(off, None).unwrap();
        }

        let store = ReplayStore::open(&dir).unwrap();
        assert_eq!(store.segment_count(), 2);
        assert_eq!(store.total_samples(), total_pts as u64);
        let s = store.get_series(1).expect("series 1");

        let t0 = 5_123 * 1_000_000i64;
        let t1 = 44_321 * 1_000_000i64;
        let st = s.stats(t0, t1).unwrap();
        let slice = &all_samples[5_123..44_321];
        let n = slice.len() as f64;
        let naive_mean = slice.iter().map(|(_, v)| *v).sum::<f64>() / n;
        let naive_rms = (slice.iter().map(|(_, v)| v * v).sum::<f64>() / n).sqrt();
        assert_eq!(st.count, slice.len() as u64);
        assert_eq!(st.max, Some(999.5));
        assert!((st.mean.unwrap() - naive_mean).abs() / naive_mean.abs() < 1e-12);
        assert!((st.rms.unwrap() - naive_rms).abs() / naive_rms.abs() < 1e-12);

        let page = s
            .search(&SearchQuery {
                t0: 0,
                t1: total_pts as i64 * 1_000_000,
                predicate: SearchPredicate::ValueIn {
                    lo: 500.0,
                    hi: 1500.0,
                },
                direction: SearchDirection::Forward,
                limit: 10,
                cursor_ns: None,
            })
            .unwrap();
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].index, 37_777);
        assert_eq!(page.hits[0].value, 999.5);
        assert!(page.pruned_blocks > 0);
        assert_eq!(page.scanned_blocks, 1);

        let mut min = vec![0.0; 200];
        let mut max = vec![0.0; 200];
        s.columns(0, total_pts as i64 * 1_000_000, &mut min, &mut max);
        let peak = max
            .iter()
            .copied()
            .filter(|v| v.is_finite())
            .fold(f64::NEG_INFINITY, f64::max);
        assert_eq!(peak, 999.5);

        let raw = s
            .raw_window(37_775 * 1_000_000, 37_780 * 1_000_000, 64)
            .expect("raw window");
        assert_eq!(raw.t.len(), 7);
        assert_eq!(raw.v[3], 999.5);

        let _ = fs::remove_dir_all(&dir);
    }
}
