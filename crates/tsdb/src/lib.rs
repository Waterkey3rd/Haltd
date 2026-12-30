//! Time-series hot-ring storage shared by every data source (DESIGN §5.9).

mod ring;
mod stream_export;
mod summary;
mod view;

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use haltd_contracts::{Clock, SystemClock};
use serde::{Deserialize, Serialize};

pub use ring::{Chunk, RawWindow, Ring};
pub use stream_export::{StreamingCsvWriter, StreamingJsonlWriter, StreamingStats};
pub use summary::{
    L0Node, SearchDirection, SearchHit, SearchPage, SearchPredicate, SearchQuery, SeriesStats,
    SummaryAcc, SummaryNode, FLAG_BITS_VALID, FLAG_CROSSES_HALT, FLAG_HAS_NAN, FLAG_PARTIAL,
};
pub use view::{write_view_csv, SeriesSource, TimelineView};

/// Options controlling CSV export alignment and time column origin.
#[derive(Clone, Copy, Debug)]
pub struct CsvOptions {
    /// Fill missing timestamps on mixed-rate series with each column's last known sample.
    pub zero_order_hold: bool,
    /// Shift `t_s` so the earliest exported sample sits at `0.000000000`.
    pub relative_time: bool,
    /// Reference epoch subtracted when `relative_time` is `false`.
    pub session_origin_ns: i64,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            zero_order_hold: false,
            relative_time: true,
            session_origin_ns: 0,
        }
    }
}

/// 1 kHz for two minutes (v2 hot RAM ring; older history lives in sealed HLREC v3 segments).
pub const HOT_RING_CAPACITY: usize = 120_000;
const MAX_EVENTS: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesMeta {
    pub id: u32,
    pub name: String,
    pub group: Option<String>,
    pub color: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u16)]
pub enum EventKind {
    Halted = 1,
    Resumed = 2,
    Reset = 3,
    Reload = 4,
    SamplingChanged = 5,
    Fault = 6,
    Disconnected = 7,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub t: i64,
    pub kind: EventKind,
    pub detail: serde_json::Value,
}

type ChangeListener = Arc<dyn Fn() + Send + Sync>;

struct ChangeHub {
    revision: AtomicU64,
    listeners: RwLock<Vec<ChangeListener>>,
}

impl ChangeHub {
    fn new() -> Self {
        Self {
            revision: AtomicU64::new(1),
            listeners: RwLock::new(Vec::new()),
        }
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        let listeners = self.listeners.read().unwrap_or_else(|err| err.into_inner());
        for listener in listeners.iter() {
            listener();
        }
    }

    fn subscribe(&self, listener: ChangeListener) {
        self.listeners
            .write()
            .unwrap_or_else(|err| err.into_inner())
            .push(listener);
    }
}

/// Recording eligibility is fixed before publication, even for detached rings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeriesOrigin {
    Native,
    ExternalSource,
    Derived,
}

pub struct Series {
    origin: SeriesOrigin,
    meta: RwLock<SeriesMeta>,
    data: Mutex<Ring>,
    hub: Arc<ChangeHub>,
}

impl Series {
    pub fn origin(&self) -> SeriesOrigin {
        self.origin
    }

    pub fn id(&self) -> u32 {
        self.meta.read().expect("meta lock").id
    }

    pub fn meta(&self) -> SeriesMeta {
        self.meta.read().expect("meta lock").clone()
    }

    pub fn push(&self, t: i64, v: f64) {
        {
            self.data.lock().expect("ring lock").push(t, v);
        }
        self.hub.bump();
    }

    /// Append many samples under one lock, for high-rate writers.
    pub fn push_all(&self, samples: impl IntoIterator<Item = (i64, f64)>) {
        if self.append(samples) {
            self.hub.bump();
        }
    }

    fn append(&self, samples: impl IntoIterator<Item = (i64, f64)>) -> bool {
        let mut ring = self.data.lock().expect("ring lock");
        let before = ring.total();
        for (t, v) in samples {
            ring.push(t, v);
        }
        ring.total() > before
    }

    pub fn read_since(&self, cursor: u64, limit: usize) -> Chunk {
        self.data
            .lock()
            .expect("ring lock")
            .read_since(cursor, limit)
    }

    pub fn total(&self) -> u64 {
        self.data.lock().expect("ring lock").total()
    }

    pub fn latest(&self) -> Option<(i64, f64)> {
        self.data.lock().expect("ring lock").latest()
    }

    pub fn oldest(&self) -> Option<(i64, f64)> {
        self.data.lock().expect("ring lock").oldest()
    }

    pub fn columns(&self, t0: i64, t1: i64, min: &mut [f64], max: &mut [f64]) {
        self.data
            .lock()
            .expect("ring lock")
            .columns(t0, t1, min, max);
    }

    pub fn raw_window(&self, t0: i64, t1: i64, max_points: usize) -> Option<RawWindow> {
        self.data
            .lock()
            .expect("ring lock")
            .raw_window(t0, t1, max_points)
    }

    pub fn read_range(&self, t0: i64, t1: i64, max_points: usize) -> RawWindow {
        self.data
            .lock()
            .expect("ring lock")
            .read_range(t0, t1, max_points)
    }

    pub fn sample_before(&self, t0: i64) -> Option<f64> {
        self.data.lock().expect("ring lock").sample_before(t0)
    }

    pub fn read_range_chunk(
        &self,
        t0: i64,
        t1: i64,
        cursor: u64,
        limit: usize,
    ) -> (Vec<(i64, f64)>, u64) {
        self.data
            .lock()
            .expect("ring lock")
            .read_range_chunk(t0, t1, cursor, limit)
    }

    pub fn stats(&self, t0: i64, t1: i64) -> SeriesStats {
        self.data.lock().expect("ring lock").stats(t0, t1)
    }

    pub fn search(&self, query: &SearchQuery) -> SearchPage {
        self.data.lock().expect("ring lock").search(query)
    }
}

pub struct Tsdb {
    native_batch: Mutex<()>,
    series: RwLock<BTreeMap<u32, Arc<Series>>>,
    events: Mutex<VecDeque<Event>>,
    next_id: AtomicU32,
    next_event: AtomicU64,
    hub: Arc<ChangeHub>,
    clock: Arc<dyn Clock>,
    capacity: usize,
}

impl Default for Tsdb {
    fn default() -> Self {
        Self::with_capacity(HOT_RING_CAPACITY)
    }
}

impl Tsdb {
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_clock(capacity, Arc::new(SystemClock::default()))
    }

    /// Inject the host observation clock. Explicit sample timestamps are unchanged.
    pub fn with_clock(capacity: usize, clock: Arc<dyn Clock>) -> Self {
        Self {
            native_batch: Mutex::new(()),
            series: RwLock::new(BTreeMap::new()),
            events: Mutex::new(VecDeque::new()),
            next_id: AtomicU32::new(1),
            next_event: AtomicU64::new(1),
            hub: Arc::new(ChangeHub::new()),
            clock,
            capacity,
        }
    }

    /// Earliest and latest timestamps stored across all series and events.
    pub fn time_bounds(&self) -> Option<(i64, i64)> {
        let mut t_min: Option<i64> = None;
        let mut t_max: Option<i64> = None;
        for s in self.list() {
            if let Some((t, _)) = s.oldest() {
                t_min = Some(t_min.map_or(t, |p| p.min(t)));
            }
            if let Some((t, _)) = s.latest() {
                t_max = Some(t_max.map_or(t, |p| p.max(t)));
            }
        }
        if let Ok(events) = self.events.lock() {
            if let Some(first) = events.front() {
                t_min = Some(t_min.map_or(first.t, |p| p.min(first.t)));
            }
            if let Some(last) = events.back() {
                t_max = Some(t_max.map_or(last.t, |p| p.max(last.t)));
            }
        }
        t_min.zip(t_max)
    }

    /// Publish one completed probe read. Only recorder boundaries need to see all
    /// its channels together. Notify listeners after releasing the batch lock.
    pub fn push_native_batch<'a, I>(&self, channels: impl IntoIterator<Item = (&'a Series, I)>)
    where
        I: IntoIterator<Item = (i64, f64)>,
    {
        let mut changed = false;
        {
            let _batch = self.native_batch.lock().expect("native batch lock");
            for (series, samples) in channels {
                debug_assert_eq!(series.origin(), SeriesOrigin::Native);
                debug_assert!(Arc::ptr_eq(&self.hub, &series.hub));
                changed |= series.append(samples);
            }
        }
        if changed {
            self.hub.bump();
        }
    }

    /// Capture independent series positions between probe batches. Registration
    /// and disk I/O must run after this returns, never under the batch lock.
    pub fn native_watermarks(&self) -> Vec<(Arc<Series>, u64)> {
        let _batch = self.native_batch.lock().expect("native batch lock");
        self.list()
            .into_iter()
            .filter(|s| s.origin() == SeriesOrigin::Native)
            .map(|s| {
                let total = s.total();
                (s, total)
            })
            .collect()
    }

    pub fn total_samples(&self) -> u64 {
        self.list().into_iter().map(|s| s.total()).sum()
    }

    pub fn revision(&self) -> u64 {
        self.hub.revision()
    }

    pub fn on_change(&self, listener: ChangeListener) {
        self.hub.subscribe(listener);
    }

    /// Host observation time in nanoseconds. The default clock is Unix-anchored.
    pub fn now_ns(&self) -> i64 {
        self.clock.now_ns()
    }

    pub fn create_series(
        &self,
        name: String,
        group: Option<String>,
        color: Option<String>,
    ) -> Arc<Series> {
        self.create_series_with_origin(name, group, color, SeriesOrigin::Native)
    }

    pub fn create_series_with_origin(
        &self,
        name: String,
        group: Option<String>,
        color: Option<String>,
        origin: SeriesOrigin,
    ) -> Arc<Series> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let series = Arc::new(Series {
            origin,
            meta: RwLock::new(SeriesMeta {
                id,
                name,
                group,
                color,
            }),
            data: Mutex::new(Ring::new(self.capacity)),
            hub: Arc::clone(&self.hub),
        });
        self.series
            .write()
            .expect("series lock")
            .insert(id, series.clone());
        series
    }

    pub fn remove_series(&self, id: u32) -> bool {
        self.series
            .write()
            .expect("series lock")
            .remove(&id)
            .is_some()
    }

    pub fn get(&self, id: u32) -> Option<Arc<Series>> {
        self.series.read().expect("series lock").get(&id).cloned()
    }

    pub fn list(&self) -> Vec<Arc<Series>> {
        self.series
            .read()
            .expect("series lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn update_meta(&self, id: u32, group: Option<String>, color: Option<String>) -> bool {
        let Some(series) = self.get(id) else {
            return false;
        };
        let mut meta = series.meta.write().expect("meta lock");
        if group.is_some() {
            meta.group = group;
        }
        if color.is_some() {
            meta.color = color;
        }
        true
    }

    pub fn push_event(&self, kind: EventKind, detail: serde_json::Value) {
        let event = Event {
            seq: self.next_event.fetch_add(1, Ordering::Relaxed),
            t: self.now_ns(),
            kind,
            detail,
        };
        {
            let mut events = self.events.lock().expect("event lock");
            if events.len() == MAX_EVENTS {
                events.pop_front();
            }
            events.push_back(event);
        }
        self.hub.bump();
    }

    /// Events with a sequence number above `after`.
    pub fn events_since(&self, after: u64) -> Vec<Event> {
        let events = self.events.lock().expect("event lock");
        let start = events.partition_point(|event| event.seq <= after);
        events.iter().skip(start).cloned().collect()
    }

    pub fn events_in(&self, t0: i64, t1: i64) -> Vec<Event> {
        self.events
            .lock()
            .expect("event lock")
            .iter()
            .filter(|event| event.t >= t0 && event.t < t1)
            .cloned()
            .collect()
    }

    /// Write `[t0, t1)` as CSV, one row per distinct timestamp. Series sampled
    /// together share rows; the others leave their columns blank.
    pub fn export_csv(&self, ids: &[u32], t0: i64, t1: i64, path: &Path) -> io::Result<u64> {
        self.export_csv_with(ids, t0, t1, CsvOptions::default(), path)
    }

    pub fn export_csv_with(
        &self,
        ids: &[u32],
        t0: i64,
        t1: i64,
        options: CsvOptions,
        path: &Path,
    ) -> io::Result<u64> {
        let out = BufWriter::new(File::create(path)?);
        self.write_export(ids, t0, t1, options, out)
    }

    pub fn export_csv_bytes(
        &self,
        ids: &[u32],
        t0: i64,
        t1: i64,
        options: CsvOptions,
    ) -> io::Result<(Vec<u8>, u64)> {
        let mut out = Vec::new();
        let rows = self.write_export(ids, t0, t1, options, &mut out)?;
        Ok((out, rows))
    }

    fn write_export(
        &self,
        ids: &[u32],
        t0: i64,
        t1: i64,
        options: CsvOptions,
        out: impl Write,
    ) -> io::Result<u64> {
        write_view_csv(self, ids, t0, t1, options, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haltd_contracts::ManualClock;
    use serde_json::json;
    use std::time::Instant;

    #[test]
    fn native_watermarks_cannot_split_a_probe_batch() {
        let db = Arc::new(Tsdb::with_capacity(8));
        let a = db.create_series("a".into(), None, None);
        let b = db.create_series("b".into(), None, None);
        db.create_series_with_origin("derived".into(), None, None, SeriesOrigin::Derived);
        a.push(0, 1.0); // Keep independent positions even for unequal histories.
        let weak = Arc::downgrade(&db);
        let revision = db.revision();
        db.on_change(Arc::new(move || {
            let db = weak.upgrade().unwrap();
            assert!(db.native_batch.try_lock().is_ok());
            let totals: Vec<_> = db.native_watermarks().into_iter().map(|(_, n)| n).collect();
            assert_eq!(totals, [2, 1]);
        }));
        db.push_native_batch([a.as_ref(), b.as_ref()].into_iter().map(|series| {
            if series.id() == b.id() {
                assert_eq!((a.total(), b.total()), (2, 0));
                assert!(db.native_batch.try_lock().is_err());
            }
            (series, [(1, 2.0)])
        }));
        assert_eq!(db.revision(), revision + 1);
        db.push_native_batch([(a.as_ref(), [])]);
        assert_eq!(db.revision(), revision + 1);
    }

    #[test]
    fn detached_projections_keep_their_recording_policy() {
        let db = Tsdb::default();
        for origin in [SeriesOrigin::ExternalSource, SeriesOrigin::Derived] {
            let series = db.create_series_with_origin("projection".into(), None, None, origin);
            let snapshot = db.list();
            assert!(db.remove_series(series.id()));
            assert_eq!(snapshot[0].origin(), origin);
        }
        assert_eq!(
            db.create_series("native".into(), None, None).origin(),
            SeriesOrigin::Native
        );
    }

    #[test]
    fn injected_clock_controls_events_but_not_explicit_sample_times() {
        let clock = Arc::new(ManualClock::new(100));
        let db = Tsdb::with_clock(32, clock.clone());
        let signal = db.create_series("iq".to_owned(), None, None);
        db.push_event(EventKind::Halted, json!({}));
        db.push_event(EventKind::Fault, json!({}));
        clock.advance_to(121).unwrap();
        signal.push(99, 42.0);
        db.push_event(EventKind::Resumed, json!({}));

        let events = db.events_in(100, 121);
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].t, events[1].t), (100, 100));
        assert!(events[0].seq < events[1].seq);
        assert_eq!(db.events_since(events[1].seq)[0].t, 121);
        assert_eq!(signal.latest(), Some((99, 42.0)));
    }

    #[test]
    fn events_are_ordered_and_bounded_by_cursor() {
        let db = Tsdb::default();
        db.push_event(EventKind::Halted, json!({"reason": "breakpoint"}));
        db.push_event(EventKind::Resumed, json!({}));
        let all = db.events_since(0);
        assert_eq!(all.len(), 2);
        assert!(all[0].t <= all[1].t);
        assert_eq!(db.events_since(all[0].seq).len(), 1);
        assert!(db.events_since(all[1].seq).is_empty());
    }

    #[test]
    fn series_can_be_listed_updated_and_removed() {
        let db = Tsdb::default();
        let a = db.create_series("a".to_owned(), None, None);
        db.create_series("b".to_owned(), Some("g".to_owned()), None);
        assert_eq!(db.list().len(), 2);
        assert!(db.update_meta(a.id(), Some("x".to_owned()), None));
        assert_eq!(a.meta().group.as_deref(), Some("x"));
        assert!(db.remove_series(a.id()));
        assert!(db.get(a.id()).is_none());
        assert!(!db.remove_series(a.id()));
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("haltd-tsdb-{}-{name}", std::process::id()))
    }

    #[test]
    fn csv_shares_rows_for_equal_timestamps() {
        let db = Tsdb::default();
        let a = db.create_series("a".to_owned(), None, None);
        let b = db.create_series("b,c".to_owned(), None, None);
        a.push(1_000_000_000, 1.5);
        b.push(1_000_000_000, 2.5);
        a.push(2_000_000_000, 3.5);
        let path = scratch("rows.csv");
        let rows = db
            .export_csv(&[a.id(), b.id()], 0, i64::MAX, &path)
            .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "t_s,a,b;c\n0.000000000,1.5,2.5\n1.000000000,3.5,\n"
        );
    }

    /// Acceptance load: `cargo test --release -p tsdb -- --ignored --nocapture`.
    #[test]
    #[ignore = "allocates about 200 MB"]
    fn full_rings_answer_queries_quickly() {
        let db = Tsdb::default();
        let series: Vec<_> = (0..16)
            .map(|i| db.create_series(format!("s{i}"), None, None))
            .collect();
        for item in &series {
            item.push_all((0..HOT_RING_CAPACITY as i64).map(|i| (i * 1_000_000, (i as f64).sin())));
        }
        let (mut min, mut max) = (vec![0.0; 1920], vec![0.0; 1920]);
        let span = HOT_RING_CAPACITY as i64 * 1_000_000;
        for (label, t0, t1) in [
            ("everything", 0, span),
            ("half", span / 4, span * 3 / 4),
            ("five seconds", span / 2, span / 2 + 5_000_000_000),
        ] {
            let started = Instant::now();
            for item in &series {
                item.columns(t0, t1, &mut min, &mut max);
            }
            let elapsed = started.elapsed();
            println!("{label}: {elapsed:.2?} for 16 series x 1920 columns");
            assert!(elapsed.as_millis() < 16, "{label} took {elapsed:?}");
        }
    }

    #[test]
    fn csv_honours_the_time_range() {
        let db = Tsdb::default();
        let a = db.create_series("a".to_owned(), None, None);
        for i in 0..10 {
            a.push(i, i as f64);
        }
        let path = scratch("range.csv");
        assert_eq!(db.export_csv(&[a.id()], 3, 6, &path).unwrap(), 3);
    }

    #[test]
    fn csv_zoh_fills_missing_columns_and_keeps_session_origin() {
        let db = Tsdb::default();
        let a = db.create_series("a".to_owned(), None, None);
        let b = db.create_series("b".to_owned(), None, None);
        a.push(500_000_000, 10.0);
        b.push(1_000_000_000, 1.0);
        a.push(2_000_000_000, 20.0);

        let (bytes, rows) = db
            .export_csv_bytes(
                &[a.id(), b.id()],
                1_000_000_000,
                3_000_000_000,
                CsvOptions {
                    zero_order_hold: true,
                    relative_time: false,
                    session_origin_ns: 0,
                },
            )
            .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "t_s,a,b\n1.000000000,10,1\n2.000000000,20,1\n"
        );
    }

    #[test]
    fn revision_increments_on_samples_and_events_and_exposes_raw_window() {
        let db = Tsdb::default();
        let r0 = db.revision();
        let s = db.create_series("x".to_owned(), None, None);
        s.push(100, 1.0);
        let r1 = db.revision();
        assert!(r1 > r0);
        s.push_all([(200, 2.0), (300, 3.0)]);
        let r2 = db.revision();
        assert!(r2 > r1);
        db.push_event(EventKind::Halted, json!({}));
        assert!(db.revision() > r2);

        let raw = s.raw_window(150, 250, 8).expect("raw window");
        assert_eq!(raw.t, [100, 200, 300]);
        assert_eq!(raw.v, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn change_listener_fires_on_push_push_all_and_events() {
        let db = Tsdb::default();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_cb = Arc::clone(&hits);
        db.on_change(Arc::new(move || {
            hits_cb.fetch_add(1, Ordering::Relaxed);
        }));
        let s = db.create_series("sig".to_owned(), None, None);
        s.push(100, 1.0);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        s.push_all(std::iter::empty());
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        s.push_all([(200, 2.0), (300, 3.0)]);
        assert_eq!(hits.load(Ordering::Relaxed), 2);

        db.push_event(EventKind::Halted, json!({}));
        assert_eq!(hits.load(Ordering::Relaxed), 3);
    }
}
