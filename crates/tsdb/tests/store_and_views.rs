//! Integration tests for `RecordingStore`, `TimelineView`, `StreamingJsonlWriter`,
//! live `Ring`/`Series` stats & search, and multi-segment `ReplayStore` edge paths.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tsdb::{
    export_recording_csv, file_modified_ms, hlidx_path_for, is_safe_filename, span_secs,
    write_view_csv, CsvOptions, EventKind, RecordingStore, ReplayStore, RollingConfig,
    RollingRecorder, SearchDirection, SearchPredicate, SearchQuery, SessionMeta,
    StreamingCsvWriter, StreamingJsonlWriter, TimelineView, Tsdb,
};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("haltd-tsdb-it-{}-{label}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn streaming_jsonl_and_non_zoh_csv_writers_cover_relative_and_absolute_modes() {
    let tmp = TempDir::new("stream");
    let tsdb = Arc::new(Tsdb::default());
    let a = tsdb.create_series("sig,a".to_owned(), Some("g".to_owned()), None);
    let b = tsdb.create_series("sig_b".to_owned(), None, None);

    let jsonl_rel = tmp.path().join("sub/rel.jsonl");
    let jsonl_abs = tmp.path().join("abs.jsonl");
    let csv_abs = tmp.path().join("abs.csv");

    let mut j_rel =
        StreamingJsonlWriter::new(tsdb.clone(), &jsonl_rel, vec![a.id(), b.id(), 999], true)
            .expect("jsonl rel");
    let j_abs = StreamingJsonlWriter::new(tsdb.clone(), &jsonl_abs, vec![a.id(), b.id()], false)
        .expect("jsonl abs");
    let mut c_abs = StreamingCsvWriter::new(
        tsdb.clone(),
        &csv_abs,
        vec![a.id(), b.id()],
        CsvOptions {
            zero_order_hold: false,
            relative_time: false,
            session_origin_ns: 1_000_000_000,
        },
        Duration::from_millis(50),
    )
    .expect("csv abs");

    assert_eq!(j_rel.stats().rows, 0);
    assert_eq!(c_abs.stats().rows, 0);
    assert_eq!(c_abs.drain_and_flush(false).expect("empty drain"), 0);

    a.push(1_000_000_000, 1.5);
    b.push(1_050_000_000, 2.5);
    a.push(1_200_000_000, 3.5);

    let r1 = j_rel.drain_and_flush(false).expect("drain rel");
    assert_eq!(r1, 3);
    assert_eq!(j_rel.stats().samples, 3);
    let rel_stats = j_rel.finish().expect("finish rel");
    assert_eq!(rel_stats.rows, 3);

    let abs_stats = j_abs.finish().expect("finish abs");
    assert_eq!(abs_stats.rows, 3);

    let csv_stats = c_abs.finish().expect("finish csv");
    assert_eq!(csv_stats.rows, 3);

    let rel_lines: Vec<serde_json::Value> = fs::read_to_string(&jsonl_rel)
        .expect("read rel")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    assert_eq!(rel_lines.len(), 3);
    assert!((rel_lines[0]["t_s"].as_f64().unwrap() - 0.0).abs() < 1e-9);
    assert!((rel_lines[1]["t_s"].as_f64().unwrap() - 0.05).abs() < 1e-9);

    let abs_lines: Vec<serde_json::Value> = fs::read_to_string(&jsonl_abs)
        .expect("read abs")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    assert!((abs_lines[0]["t_s"].as_f64().unwrap() - 1.0).abs() < 1e-9);

    let csv_text = fs::read_to_string(&csv_abs).expect("read csv");
    assert!(csv_text.starts_with("t_s,sig;a,sig_b\n"));
    assert!(csv_text.contains("0.000000000,1.5,\n"));
    assert!(csv_text.contains("0.050000000,,2.5\n"));
}

#[test]
fn timeline_view_series_source_stats_search_and_csv_on_live_tsdb() {
    let tsdb = Tsdb::default();
    let s1 = tsdb.create_series("flags".to_owned(), Some("ctrl".to_owned()), None);
    let s2 = tsdb.create_series("temp".to_owned(), None, None);

    for i in 0..40i64 {
        let t = if i >= 25 {
            i * 1_000_000 + 5_000_000 // create a >2ms gap at i == 25
        } else {
            i * 1_000_000
        };
        let v = match i {
            5 | 15 | 30 => 100.0,
            10 => 0x0Cu32 as f64,
            _ => (i % 5) as f64,
        };
        s1.push(t, v);
        if i % 2 == 0 {
            s2.push(t, 20.0 + i as f64 * 0.5);
        }
    }
    tsdb.push_event(EventKind::Halted, serde_json::json!({}));

    let view: &dyn TimelineView = &tsdb;
    assert_eq!(view.list_series().len(), 2);
    assert!(view.revision() > 0);
    let (v_lo, v_hi) = view.time_bounds().expect("bounds");
    assert!(v_hi > v_lo);
    assert_eq!(view.events_in(0, i64::MAX).len(), 1);

    let src1 = view.get_series(s1.id()).expect("s1");
    assert_eq!(src1.id(), s1.id());
    assert_eq!(src1.meta().name, "flags");
    assert_eq!(src1.total(), 40);
    let (lo, hi) = src1.time_bounds().expect("s1 bounds");
    assert_eq!((lo, hi), (0, 44_000_000));

    // Columns + raw_window + read_range + sample_before + read_range_chunk
    let (mut mn, mut mx) = (vec![0.0; 8], vec![0.0; 8]);
    src1.columns(lo, hi + 1, &mut mn, &mut mx);
    assert!(mx.iter().copied().fold(f64::NEG_INFINITY, f64::max) >= 100.0);

    let rw = src1.raw_window(5_000_000, 12_000_000, 32).expect("raw");
    assert!(!rw.t.is_empty());
    let rr = src1.read_range(5_000_000, 12_000_000, 4).expect("range");
    assert_eq!(rr.t.len(), 4);
    assert!(src1.sample_before(0).expect("before 0").is_none());
    assert!(src1.sample_before(6_000_000).expect("before 6ms").is_some());

    let (c1, next1) = src1.read_range_chunk(0, hi + 1, 0, 15).expect("chunk 1");
    assert_eq!(c1.len(), 15);
    let (c2, _) = src1
        .read_range_chunk(0, hi + 1, next1, 50)
        .expect("chunk 2");
    assert_eq!(c2.len(), 25);

    // Live stats (valid + empty range)
    let st = src1.stats(0, hi + 1).expect("stats");
    assert_eq!(st.count, 40);
    assert_eq!(st.max, Some(100.0));
    let empty_st = src1.stats(hi + 10, hi + 20).expect("empty stats");
    assert_eq!(empty_st.count, 0);

    // Forward paginated search
    let p1 = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 99.0,
                hi: 101.0,
            },
            direction: SearchDirection::Forward,
            limit: 2,
            cursor_ns: None,
        })
        .expect("fwd p1");
    assert_eq!(p1.hits.len(), 2);
    assert!(p1.next_cursor_ns.is_some());

    let p2 = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 99.0,
                hi: 101.0,
            },
            direction: SearchDirection::Forward,
            limit: 2,
            cursor_ns: p1.next_cursor_ns,
        })
        .expect("fwd p2");
    assert_eq!(p2.hits.len(), 1);
    assert!(p2.next_cursor_ns.is_none());

    // Backward paginated search
    let b1 = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 99.0,
                hi: 101.0,
            },
            direction: SearchDirection::Backward,
            limit: 2,
            cursor_ns: None,
        })
        .expect("bwd p1");
    assert_eq!(b1.hits.len(), 2);
    assert!(b1.hits[0].t_ns > b1.hits[1].t_ns);
    assert!(b1.next_cursor_ns.is_some());

    let b2 = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 99.0,
                hi: 101.0,
            },
            direction: SearchDirection::Backward,
            limit: 2,
            cursor_ns: b1.next_cursor_ns,
        })
        .expect("bwd p2");
    assert_eq!(b2.hits.len(), 1);
    assert!(b2.next_cursor_ns.is_none());

    // BitMask + GapGtUs + AbsDeltaGt + empty/limit=0 search edges
    let bit_hits = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::BitMask {
                mask: 0x0C,
                equals: 0x0C,
            },
            direction: SearchDirection::Forward,
            limit: 10,
            cursor_ns: None,
        })
        .expect("bitmask");
    assert!(!bit_hits.hits.is_empty());

    let gap_hits = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::GapGtUs(2000),
            direction: SearchDirection::Forward,
            limit: 10,
            cursor_ns: None,
        })
        .expect("gap");
    assert_eq!(gap_hits.hits.len(), 1);

    let zero_lim = src1
        .search(&SearchQuery {
            t0: 0,
            t1: hi + 1,
            predicate: SearchPredicate::AbsDeltaGt(50.0),
            direction: SearchDirection::Forward,
            limit: 0,
            cursor_ns: None,
        })
        .expect("limit 0");
    assert!(zero_lim.hits.is_empty());

    let empty_window = src1
        .search(&SearchQuery {
            t0: hi + 100,
            t1: hi + 200,
            predicate: SearchPredicate::AbsDeltaGt(1.0),
            direction: SearchDirection::Forward,
            limit: 5,
            cursor_ns: None,
        })
        .expect("empty window");
    assert!(empty_window.hits.is_empty());

    // write_view_csv with empty ids (all series), seeded ZOH at non-zero t0, and absolute time
    let mut csv_buf = Vec::new();
    let rows = write_view_csv(
        view,
        &[],
        3_000_000,
        15_000_000,
        CsvOptions {
            zero_order_hold: true,
            relative_time: false,
            session_origin_ns: 0,
        },
        &mut csv_buf,
    )
    .expect("write_view_csv");
    assert!(rows > 0);
    let csv_str = String::from_utf8(csv_buf).expect("utf8");
    assert!(csv_str.starts_with("t_s,flags,temp\n"));
}

#[test]
fn recording_store_lifecycle_and_replay_series_edge_paths() {
    let tmp = TempDir::new("store");
    let store = RecordingStore::for_workspace(tmp.path());
    assert_eq!(store.root(), tmp.path().join(".haltd/recordings"));
    assert!(!store.rolling_has_artifacts());
    assert!(store.rolling_entry().expect("none").is_none());
    assert!(store.list_all().expect("empty list").is_empty());
    assert!(store.save_rolling(None, None, None, None, None).is_err());
    assert!(store
        .export_target_csv(
            "rolling",
            &tmp.path().join("x.csv"),
            &[],
            CsvOptions::default()
        )
        .is_err());
    assert!(store
        .export_target_csv(
            "latest",
            &tmp.path().join("x.csv"),
            &[],
            CsvOptions::default()
        )
        .is_err());
    assert_eq!(store.delete_rolling().expect("del empty"), (0, 0));

    // Populate a multi-segment rolling recording (enough points to build multi-level .hlidx)
    let tsdb = Arc::new(Tsdb::default());
    let s1 = tsdb.create_series("iq_a".to_owned(), Some("motor".to_owned()), None);
    let s2 = tsdb.create_series("vd_v".to_owned(), None, None);

    let mut cfg = RollingConfig::with_dir(store.rolling_dir());
    cfg.segment_max_bytes = 16 * 1024; // force multiple segments
    cfg.flush_interval_ms = 20;
    cfg.session_meta = SessionMeta {
        version: 2,
        device: Some("STM32H743".to_owned()),
        elf: Some("build/app.elf".to_owned()),
        workspace: Some(tmp.path().to_string_lossy().into_owned()),
        status: "active".to_owned(),
        ..SessionMeta::default()
    };
    let rec = RollingRecorder::start(tsdb.clone(), cfg).expect("start rolling");
    assert_eq!(rec.dir(), store.rolling_dir());
    let base_t = tsdb.now_ns();
    let n_total = 9_000i64;
    for i in 0..n_total {
        let t = base_t + i * 1_000_000;
        let v = if i == 500 || i == 4_500 || i == 8_500 {
            999.0
        } else {
            (i as f64 * 0.01).sin() * 10.0
        };
        s1.push(t, v);
        if i % 4 == 0 {
            s2.push(t, (i % 100) as f64);
        }
        if i % 2_000 == 1_999 {
            std::thread::sleep(Duration::from_millis(35));
        }
    }
    tsdb.push_event(EventKind::Reload, serde_json::json!({"ok": true}));
    let _ = rec.status();
    let _ = rec.stats();
    rec.flush_and_seal("sealed").expect("seal");

    assert!(store.rolling_has_artifacts());
    let roll_entry = store.rolling_entry().expect("entry").expect("some rolling");
    assert_eq!(roll_entry.id, "rolling");
    assert!(roll_entry.segments >= 2);
    assert!(roll_entry.samples >= n_total as u64);
    assert!(roll_entry.span_secs > 1.0);

    // 1) Save full rolling as segmented directory copy
    let saved_full = store
        .save_rolling(None, None, None, None, None)
        .expect("save full");
    assert!(saved_full.path.is_dir());
    assert!(saved_full.samples >= n_total as u64);

    // 2) Save time-sliced rolling as a new directory via last_ns
    let sliced_dir = store.default_saved_path("slice").expect("slice path");
    let saved_slice_dir = store
        .save_rolling(None, None, Some(2_000_000_000), Some(&sliced_dir), None)
        .expect("save slice dir");
    assert!(saved_slice_dir.path.is_dir());
    assert!(saved_slice_dir.samples > 0 && saved_slice_dir.samples < saved_full.samples);

    // 3) Save time-sliced rolling as standalone .hlrec file
    let single_hlrec = store.saved_dir().join("clip.hlrec");
    let saved_single = store
        .save_rolling(
            Some(base_t + 1_000 * 1_000_000),
            Some(base_t + 3_000 * 1_000_000),
            None,
            Some(&single_hlrec),
            None,
        )
        .expect("save single");
    assert!(saved_single.path.is_file());
    assert!(hlidx_path_for(&single_hlrec).is_file());

    // Remove clip's .hlidx to exercise list_saved rebuild fallback!
    fs::remove_file(hlidx_path_for(&single_hlrec)).expect("rm hlidx");

    let all = store.list_all().expect("list_all");
    assert_eq!(all.len(), 4); // rolling + 2 dirs + 1 standalone .hlrec
    assert!(hlidx_path_for(&single_hlrec).is_file()); // rebuilt on list_saved

    // resolve_saved_path checks
    assert_eq!(store.resolve_saved_path("clip"), Some(single_hlrec.clone()));
    assert_eq!(
        store.resolve_saved_path("clip.hlrec"),
        Some(single_hlrec.clone())
    );
    assert_eq!(
        store.resolve_saved_path(&single_hlrec.to_string_lossy()),
        Some(single_hlrec.clone())
    );
    assert!(store.resolve_saved_path("../escape").is_none());
    assert!(store.resolve_saved_path("nonexistent").is_none());

    // export_target_csv: rolling, latest (saved), named, filtered, missing
    let csv_roll = tmp.path().join("out/roll.csv");
    let (_, r_rows) = store
        .export_target_csv(
            "rolling",
            &csv_roll,
            &["iq_a".to_owned()],
            CsvOptions::default(),
        )
        .expect("export rolling");
    assert_eq!(r_rows, n_total as u64);

    let csv_latest = tmp.path().join("out/latest.csv");
    let (_, l_rows) = store
        .export_target_csv("latest", &csv_latest, &[], CsvOptions::default())
        .expect("export latest");
    assert!(l_rows > 0);

    let csv_clip = tmp.path().join("out/clip.csv");
    let (_, c_rows) = store
        .export_target_csv("clip", &csv_clip, &[], CsvOptions::default())
        .expect("export clip");
    assert!(c_rows > 0);

    assert!(store
        .export_target_csv("missing_id", &csv_clip, &[], CsvOptions::default())
        .is_err());

    // Also exercise export_recording_csv directly
    let direct_csv = tmp.path().join("out/direct.csv");
    let d_rows = export_recording_csv(
        &single_hlrec,
        &direct_csv,
        None,
        CsvOptions {
            zero_order_hold: true,
            relative_time: true,
            session_origin_ns: 0,
        },
    )
    .expect("export_recording_csv");
    assert_eq!(d_rows, c_rows);

    // Exercise ReplayStore / ReplaySeries edge paths on multi-segment saved_full
    let replay = ReplayStore::open(&saved_full.path).expect("open replay");
    let (r_lo, r_hi) = replay.time_bounds().expect("replay bounds");
    let r_s1 = replay
        .list_series()
        .into_iter()
        .find(|s| s.meta().name == "iq_a")
        .expect("iq_a");

    // 1) High-SPP pyramid query (spp >= 64 triggers columns_from_pyramid, both summary level & L0)
    let (mut mn_coarse, mut mx_coarse) = (vec![0.0; 16], vec![0.0; 16]);
    r_s1.columns(r_lo, r_hi + 1, &mut mn_coarse, &mut mx_coarse);
    assert!(mx_coarse.iter().copied().fold(f64::NEG_INFINITY, f64::max) >= 999.0);

    // Medium-SPP hitting L0 fallback (64 <= spp < l1_span=256)
    let (mut mn_l0, mut mx_l0) = (vec![0.0; 90], vec![0.0; 90]);
    r_s1.columns(r_lo, r_hi + 1, &mut mn_l0, &mut mx_l0);
    assert!(mx_l0.iter().copied().fold(f64::NEG_INFINITY, f64::max) >= 999.0);

    // Empty / reversed / out-of-range columns
    let (mut mn_e, mut mx_e) = (vec![0.0; 4], vec![0.0; 4]);
    r_s1.columns(r_hi + 10, r_lo, &mut mn_e, &mut mx_e);
    assert!(mn_e.iter().all(|v| v.is_nan()));
    r_s1.columns(r_hi + 1_000_000, r_hi + 2_000_000, &mut mn_e, &mut mx_e);
    assert!(mn_e.iter().all(|v| v.is_nan()));

    // 2) raw_window (empty, anchored, and over max_points = None) + read_range + sample_before
    assert!(r_s1
        .raw_window(r_lo, r_lo, 10)
        .expect("empty rw")
        .t
        .is_empty());
    assert!(r_s1.raw_window(r_lo, r_hi + 1, 10).is_none());
    let anchored = r_s1
        .raw_window(r_lo + 10_000_000, r_lo + 20_000_000, 64)
        .expect("anchored rw");
    assert_eq!(anchored.t.first(), Some(&(r_lo + 9_000_000)));
    let ranged = r_s1
        .read_range(r_lo + 10_000_000, r_hi + 1, 5)
        .expect("read_range");
    assert_eq!(ranged.t.len(), 5);
    assert!(r_s1.read_range(r_lo, r_hi, 0).expect("0").t.is_empty());
    assert!(r_s1.sample_before(r_lo).expect("before lo").is_none());
    assert!(r_s1
        .sample_before(r_lo + 5_000_000)
        .expect("before mid")
        .is_some());
    assert!(r_s1
        .read_range_chunk(r_lo, r_lo, 0, 10)
        .expect("empty chunk")
        .0
        .is_empty());

    // 3) Backward paginated search across multiple segments + edge cases
    let rb1 = r_s1
        .search(&SearchQuery {
            t0: r_lo,
            t1: r_hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 990.0,
                hi: 1005.0,
            },
            direction: SearchDirection::Backward,
            limit: 2,
            cursor_ns: None,
        })
        .expect("replay bwd 1");
    assert_eq!(rb1.hits.len(), 2);
    assert!(rb1.hits[0].t_ns > rb1.hits[1].t_ns);
    assert!(rb1.next_cursor_ns.is_some());

    let rb2 = r_s1
        .search(&SearchQuery {
            t0: r_lo,
            t1: r_hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 990.0,
                hi: 1005.0,
            },
            direction: SearchDirection::Backward,
            limit: 2,
            cursor_ns: rb1.next_cursor_ns,
        })
        .expect("replay bwd 2");
    assert_eq!(rb2.hits.len(), 1);
    assert!(rb2.next_cursor_ns.is_none());

    // Out-of-range / empty / zero-limit / pruned-root search
    assert!(r_s1
        .search(&SearchQuery {
            t0: r_lo,
            t1: r_hi + 1,
            predicate: SearchPredicate::ValueIn {
                lo: 5000.0,
                hi: 6000.0,
            },
            direction: SearchDirection::Forward,
            limit: 5,
            cursor_ns: None,
        })
        .expect("pruned")
        .hits
        .is_empty());
    assert!(r_s1
        .search(&SearchQuery {
            t0: r_hi + 10,
            t1: r_hi + 20,
            predicate: SearchPredicate::ValueIn { lo: 0.0, hi: 1.0 },
            direction: SearchDirection::Forward,
            limit: 5,
            cursor_ns: None,
        })
        .expect("oob")
        .hits
        .is_empty());
    assert!(r_s1
        .search(&SearchQuery {
            t0: r_lo,
            t1: r_hi + 1,
            predicate: SearchPredicate::ValueIn { lo: 0.0, hi: 1.0 },
            direction: SearchDirection::Forward,
            limit: 0,
            cursor_ns: None,
        })
        .expect("lim0")
        .hits
        .is_empty());
    assert!(r_s1
        .search(&SearchQuery {
            t0: r_lo,
            t1: r_hi + 1,
            predicate: SearchPredicate::ValueIn { lo: 0.0, hi: 1.0 },
            direction: SearchDirection::Forward,
            limit: 5,
            cursor_ns: Some(r_hi + 10),
        })
        .expect("past cursor")
        .hits
        .is_empty());

    // Stats on non-overlapping range + narrow sub-L1 range
    assert_eq!(
        r_s1.stats(r_hi + 10, r_hi + 20).expect("oob stats").count,
        0
    );
    let tiny_st = r_s1
        .stats(r_lo + 10_000_000, r_lo + 20_000_000)
        .expect("tiny stats");
    assert_eq!(tiny_st.count, 10);

    // rolling_entry fallback when manifest.json is missing
    fs::remove_file(store.rolling_dir().join("manifest.json")).expect("rm manifest");
    let fallback_roll = store
        .rolling_entry()
        .expect("fallback entry")
        .expect("some");
    assert_eq!(fallback_roll.id, "rolling");
    assert!(fallback_roll.samples >= n_total as u64);

    // delete_saved (errors + file + dir) & prune
    assert!(store.delete_saved("../bad").is_err());
    assert!(store.delete_saved("missing.hlrec").is_err());
    assert!(store.delete_saved("clip.hlrec").expect("del clip") > 0);
    let full_name = saved_full
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(store.delete_saved(&full_name).expect("del dir") > 0);

    // Prune with keep_days=7 keeps fresh recordings; keep_days=0 with include_rolling removes all
    let kept = store.prune(7, false).expect("prune 7");
    assert_eq!(kept.deleted, 0);

    // Test "latest" fallback to rolling after removing saved dir
    let slice_name = saved_slice_dir
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    store.delete_saved(&slice_name).expect("del slice");
    let (_, latest_roll_rows) = store
        .export_target_csv("latest", &csv_latest, &[], CsvOptions::default())
        .expect("latest falls back to rolling");
    assert_eq!(latest_roll_rows, n_total as u64);

    let pruned = store.prune(0, true).expect("prune all");
    assert!(pruned.deleted > 0 && pruned.freed_bytes > 0);
    assert!(!store.rolling_has_artifacts());

    // Helper coverage
    assert!(is_safe_filename("good-1.hlrec"));
    assert!(!is_safe_filename(""));
    assert!(!is_safe_filename("a/b"));
    assert_eq!(file_modified_ms(&tmp.path().join("nope")), 0);
    assert_eq!(span_secs(Some(10), Some(10)), 0.0);
    assert_eq!(span_secs(None, Some(10)), 0.0);
    assert!((span_secs(Some(0), Some(2_500_000_000)) - 2.5).abs() < 1e-9);
}
