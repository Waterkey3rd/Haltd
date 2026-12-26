//! Synthetic segmented `HLREC\x002\n` + `.hlidx` generator and replay benchmark (`jlbench --synth-recording`).

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use serde::Serialize;
use tsdb::{
    hlidx_path_for, write_manifest_atomic, ReplayStore, RollingManifest, RollingSegment,
    SearchDirection, SearchPredicate, SearchQuery, SegmentFile, SeriesMeta, SessionMeta,
    TimelineView, MANIFEST_VERSION,
};

#[derive(Clone, Debug)]
pub struct SynthOptions {
    pub dir: PathBuf,
    pub total_points: u64,
    pub series_count: u32,
    pub segment_mb: u64,
    pub keep: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SynthReport {
    pub total_points: u64,
    pub series_count: u32,
    pub segments: usize,
    pub raw_bytes: u64,
    pub hlrec_bytes: u64,
    pub hlidx_bytes: u64,
    pub compression_ratio: f64,
    pub write_secs: f64,
    pub write_mpts_per_s: f64,
    pub open_ms: f64,
    pub lod_first_ms: f64,
    pub lod_hot_ms: f64,
    pub raw_window_ms: f64,
    pub stats_ms: f64,
    pub search_ms: f64,
    pub search_hits: usize,
    pub search_pruned_blocks: u64,
    pub search_scanned_blocks: u64,
    pub cache_bytes: usize,
    pub vm_rss_kb: Option<u64>,
}

fn read_vm_rss_kb() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

pub fn run_synth_benchmark(opts: &SynthOptions) -> Result<SynthReport> {
    let _ = fs::remove_dir_all(&opts.dir);
    fs::create_dir_all(&opts.dir)?;

    let series_count = opts.series_count.max(1);
    let points_per_series = (opts.total_points / u64::from(series_count)).max(1024);
    let total_points = points_per_series * u64::from(series_count);
    let seg_max_bytes = opts.segment_mb.max(1) * 1024 * 1024;
    let glitch_index = (points_per_series * 7) / 10;

    let series_metas: Vec<SeriesMeta> = (1..=series_count)
        .map(|id| SeriesMeta {
            id,
            name: format!("ch_{id:02}"),
            group: Some(format!("grp_{}", (id - 1) / 4)),
            color: None,
        })
        .collect();
    let session_meta = SessionMeta {
        version: 2,
        device: Some("SYNTH".to_owned()),
        origin_unix_ns: 1_700_000_000_000_000_000,
        rate_hz: Some(10_000),
        segment_seq: 1,
        status: "sealed".to_owned(),
        ..SessionMeta::default()
    };

    let t_write = Instant::now();
    let mut seq = 1u64;
    let mut active = SegmentFile::open_in_dir(&opts.dir, seq, &session_meta, &series_metas)?;
    let mut segments: Vec<RollingSegment> = Vec::new();

    const BATCH: usize = 4096;
    let mut times = Vec::with_capacity(BATCH);
    let mut values = Vec::with_capacity(BATCH);
    let mut written_per_series = 0u64;

    while written_per_series < points_per_series {
        let take = (points_per_series - written_per_series).min(BATCH as u64) as usize;
        times.clear();
        for i in 0..take {
            let idx = written_per_series + i as u64;
            times.push(1_700_000_000_000_000_000i64 + (idx as i64) * 100_000);
        }
        for s_idx in 0..series_count {
            values.clear();
            let id = s_idx + 1;
            let phase = f64::from(id) * 0.37;
            for i in 0..take {
                let idx = written_per_series + i as u64;
                let mut v = if s_idx % 2 == 0 {
                    // Quantized integer-like sensor reading
                    f64::from(((idx / 4) as u32).wrapping_add(id * 17) & 0x0FFF)
                } else {
                    // Smooth f32-origin sine waveform
                    f64::from(((idx as f32) * 0.005 + phase as f32).sin() * 100.0)
                };
                if id == 1 && idx == glitch_index {
                    v = 99_999.0;
                }
                values.push(v);
            }
            active.write_samples(id, &times, &values)?;
        }
        written_per_series += take as u64;

        if active.current_bytes() >= seg_max_bytes && written_per_series < points_per_series {
            seq += 1;
            let next = SegmentFile::open_in_dir(&opts.dir, seq, &session_meta, &series_metas)?;
            let old = std::mem::replace(&mut active, next);
            let (sealed, _) = old.seal("sealed")?;
            segments.push(sealed);
        }
    }
    let (sealed, _) = active.seal("sealed")?;
    segments.push(sealed);
    write_manifest_atomic(
        &opts.dir,
        &RollingManifest {
            version: MANIFEST_VERSION,
            session_id: "synth".to_owned(),
            status: "sealed".to_owned(),
            active_seq: seq,
            retention_secs: 0,
            max_size_bytes: 0,
            device: Some("SYNTH".to_owned()),
            elf: None,
            workspace: None,
            segments: segments.clone(),
        },
    )?;
    let write_secs = t_write.elapsed().as_secs_f64();

    let hlrec_bytes: u64 = segments.iter().map(|s| s.bytes).sum();
    let hlidx_bytes: u64 = segments
        .iter()
        .map(|s| fs::metadata(hlidx_path_for(&opts.dir.join(&s.file))).map_or(0, |m| m.len()))
        .sum();
    let raw_bytes = total_points * 16;

    // 1) Open ReplayStore
    let t_open = Instant::now();
    let store = ReplayStore::open(&opts.dir)?;
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
    let (t0, t1) = store.time_bounds().unwrap_or((0, 1));
    let series_list = store.list_series();

    // 2) Panoramic LOD query across all series (2000 px) - first pass & hot pass
    let mut min = vec![0.0f64; 2000];
    let mut max = vec![0.0f64; 2000];
    let t_lod1 = Instant::now();
    for s in &series_list {
        s.columns(t0, t1 + 1, &mut min, &mut max);
    }
    let lod_first_ms = t_lod1.elapsed().as_secs_f64() * 1000.0;

    let t_lod2 = Instant::now();
    for s in &series_list {
        s.columns(t0, t1 + 1, &mut min, &mut max);
    }
    let lod_hot_ms = t_lod2.elapsed().as_secs_f64() * 1000.0;

    // 3) Zoomed-in raw_window (~24k points on series 1)
    let s1 = store.get_series(1).expect("series 1");
    let raw_start = t0 + (glitch_index.saturating_sub(12_000) as i64) * 100_000;
    let raw_end = raw_start + 24_000 * 100_000;
    let t_raw = Instant::now();
    let _raw = s1.raw_window(raw_start, raw_end, 24_500);
    let raw_window_ms = t_raw.elapsed().as_secs_f64() * 1000.0;

    // 4) Full-span O(log N) stats across unaligned interior slice
    let st_t0 = t0 + 1234 * 100_000;
    let st_t1 = t1 - 1234 * 100_000;
    let t_stats = Instant::now();
    let _stats = s1.stats(st_t0, st_t1)?;
    let stats_ms = t_stats.elapsed().as_secs_f64() * 1000.0;

    // 5) Zone Map pruned search for the single rare glitch
    let t_search = Instant::now();
    let page = s1.search(&SearchQuery {
        t0,
        t1: t1 + 1,
        predicate: SearchPredicate::ValueIn {
            lo: 50_000.0,
            hi: 150_000.0,
        },
        direction: SearchDirection::Forward,
        limit: 16,
        cursor_ns: None,
    })?;
    let search_ms = t_search.elapsed().as_secs_f64() * 1000.0;

    let cache_bytes = store.cache_bytes();
    let vm_rss_kb = read_vm_rss_kb();
    drop(store);
    if !opts.keep {
        let _ = fs::remove_dir_all(&opts.dir);
    }

    Ok(SynthReport {
        total_points,
        series_count,
        segments: segments.len(),
        raw_bytes,
        hlrec_bytes,
        hlidx_bytes,
        compression_ratio: raw_bytes as f64 / hlrec_bytes.max(1) as f64,
        write_secs,
        write_mpts_per_s: (total_points as f64 / 1e6) / write_secs.max(1e-6),
        open_ms,
        lod_first_ms,
        lod_hot_ms,
        raw_window_ms,
        stats_ms,
        search_ms,
        search_hits: page.hits.len(),
        search_pruned_blocks: page.pruned_blocks,
        search_scanned_blocks: page.scanned_blocks,
        cache_bytes,
        vm_rss_kb,
    })
}
