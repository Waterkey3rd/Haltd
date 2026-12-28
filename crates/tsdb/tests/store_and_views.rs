//! Integration tests for `TimelineView`, `StreamingCsvWriter`, `StreamingJsonlWriter`,
//! and live `Ring`/`Series` stats & search.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tsdb::{
    write_view_csv, CsvOptions, EventKind, SearchDirection, SearchPredicate, SearchQuery,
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
