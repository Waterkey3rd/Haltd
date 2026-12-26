//! Read-only timeline view abstraction shared by live `Tsdb` and disk-backed `ReplayStore`.

use std::io::{self, Write};
use std::sync::Arc;

use crate::ring::RawWindow;
use crate::summary::{SearchPage, SearchQuery, SeriesStats};
use crate::{CsvOptions, Event, Series, SeriesMeta, Tsdb};

const EXPORT_CHUNK_SAMPLES: usize = 8192;

/// Read-only query and iteration surface for a single time series.
pub trait SeriesSource: Send + Sync {
    fn id(&self) -> u32;
    fn meta(&self) -> SeriesMeta;
    fn time_bounds(&self) -> Option<(i64, i64)>;
    fn total(&self) -> u64;
    fn columns(&self, t0: i64, t1: i64, min: &mut [f64], max: &mut [f64]);
    fn raw_window(&self, t0: i64, t1: i64, max_points: usize) -> Option<RawWindow>;
    fn read_range(&self, t0: i64, t1: i64, max_points: usize) -> io::Result<RawWindow>;
    fn stats(&self, t0: i64, t1: i64) -> io::Result<SeriesStats>;
    fn search(&self, query: &SearchQuery) -> io::Result<SearchPage>;
    /// Last sample strictly before `t0`, used to seed zero-order hold export.
    fn sample_before(&self, t0: i64) -> io::Result<Option<f64>>;
    /// Read up to `limit` samples in `[t0, t1)` starting from logical sample `cursor`.
    /// Returns `(samples, next_cursor)`. Empty `samples` signals end of range.
    fn read_range_chunk(
        &self,
        t0: i64,
        t1: i64,
        cursor: u64,
        limit: usize,
    ) -> io::Result<(Vec<(i64, f64)>, u64)>;
}

/// Read-only view over a collection of series and events (either live `Tsdb` or `ReplayStore`).
pub trait TimelineView: Send + Sync {
    fn list_series(&self) -> Vec<Arc<dyn SeriesSource>>;
    fn get_series(&self, id: u32) -> Option<Arc<dyn SeriesSource>>;
    fn events_in(&self, t0: i64, t1: i64) -> Vec<Event>;
    fn time_bounds(&self) -> Option<(i64, i64)>;
    fn revision(&self) -> u64;
}

impl SeriesSource for Series {
    fn id(&self) -> u32 {
        Series::id(self)
    }

    fn meta(&self) -> SeriesMeta {
        Series::meta(self)
    }

    fn time_bounds(&self) -> Option<(i64, i64)> {
        let (lo, _) = self.oldest()?;
        let (hi, _) = self.latest()?;
        Some((lo, hi))
    }

    fn total(&self) -> u64 {
        Series::total(self)
    }

    fn columns(&self, t0: i64, t1: i64, min: &mut [f64], max: &mut [f64]) {
        Series::columns(self, t0, t1, min, max);
    }

    fn raw_window(&self, t0: i64, t1: i64, max_points: usize) -> Option<RawWindow> {
        Series::raw_window(self, t0, t1, max_points)
    }

    fn read_range(&self, t0: i64, t1: i64, max_points: usize) -> io::Result<RawWindow> {
        Ok(Series::read_range(self, t0, t1, max_points))
    }

    fn stats(&self, t0: i64, t1: i64) -> io::Result<SeriesStats> {
        Ok(Series::stats(self, t0, t1))
    }

    fn search(&self, query: &SearchQuery) -> io::Result<SearchPage> {
        Ok(Series::search(self, query))
    }

    fn sample_before(&self, t0: i64) -> io::Result<Option<f64>> {
        Ok(Series::sample_before(self, t0))
    }

    fn read_range_chunk(
        &self,
        t0: i64,
        t1: i64,
        cursor: u64,
        limit: usize,
    ) -> io::Result<(Vec<(i64, f64)>, u64)> {
        Ok(Series::read_range_chunk(self, t0, t1, cursor, limit))
    }
}

impl TimelineView for Tsdb {
    fn list_series(&self) -> Vec<Arc<dyn SeriesSource>> {
        self.list()
            .into_iter()
            .map(|s| s as Arc<dyn SeriesSource>)
            .collect()
    }

    fn get_series(&self, id: u32) -> Option<Arc<dyn SeriesSource>> {
        self.get(id).map(|s| s as Arc<dyn SeriesSource>)
    }

    fn events_in(&self, t0: i64, t1: i64) -> Vec<Event> {
        Tsdb::events_in(self, t0, t1)
    }

    fn time_bounds(&self) -> Option<(i64, i64)> {
        Tsdb::time_bounds(self)
    }

    fn revision(&self) -> u64 {
        Tsdb::revision(self)
    }
}

struct SeriesCursor {
    source: Arc<dyn SeriesSource>,
    t0: i64,
    t1: i64,
    next_cursor: u64,
    buf: Vec<(i64, f64)>,
    pos: usize,
    eof: bool,
    held: Option<f64>,
}

impl SeriesCursor {
    fn open(source: Arc<dyn SeriesSource>, t0: i64, t1: i64) -> io::Result<Self> {
        let held = if t0 > i64::MIN {
            source.sample_before(t0)?
        } else {
            None
        };
        let mut cursor = Self {
            source,
            t0,
            t1,
            next_cursor: 0,
            buf: Vec::new(),
            pos: 0,
            eof: false,
            held,
        };
        cursor.refill()?;
        Ok(cursor)
    }

    fn refill(&mut self) -> io::Result<()> {
        if self.eof || self.pos < self.buf.len() {
            return Ok(());
        }
        let (chunk, next) = self.source.read_range_chunk(
            self.t0,
            self.t1,
            self.next_cursor,
            EXPORT_CHUNK_SAMPLES,
        )?;
        self.pos = 0;
        self.next_cursor = next;
        if chunk.is_empty() {
            self.eof = true;
            self.buf.clear();
        } else {
            self.buf = chunk;
        }
        Ok(())
    }

    fn peek(&self) -> Option<(i64, f64)> {
        self.buf.get(self.pos).copied()
    }

    fn advance(&mut self) -> io::Result<()> {
        if let Some((_, v)) = self.buf.get(self.pos).copied() {
            self.held = Some(v);
            self.pos += 1;
            if self.pos >= self.buf.len() {
                self.refill()?;
            }
        }
        Ok(())
    }
}

/// Stream a k-way timestamp-merged CSV export directly from any [`TimelineView`] with bounded memory.
pub fn write_view_csv(
    view: &dyn TimelineView,
    ids: &[u32],
    t0: i64,
    t1: i64,
    options: CsvOptions,
    mut out: impl Write,
) -> io::Result<u64> {
    let sources: Vec<Arc<dyn SeriesSource>> = if ids.is_empty() {
        view.list_series()
    } else {
        ids.iter().filter_map(|id| view.get_series(*id)).collect()
    };

    write!(out, "t_s")?;
    for src in &sources {
        write!(out, ",{}", src.meta().name.replace(',', ";"))?;
    }
    writeln!(out)?;

    let mut cursors = Vec::with_capacity(sources.len());
    for src in sources {
        cursors.push(SeriesCursor::open(src, t0, t1)?);
    }

    let origin = if options.relative_time {
        cursors
            .iter()
            .filter_map(|c| c.peek().map(|(t, _)| t))
            .min()
            .unwrap_or(t0)
    } else {
        options.session_origin_ns
    };

    let mut rows = 0u64;
    while let Some(time) = cursors
        .iter()
        .filter_map(|c| c.peek().map(|(t, _)| t))
        .min()
    {
        write!(out, "{:.9}", (time - origin) as f64 / 1e9)?;
        for cursor in &mut cursors {
            match cursor.peek() {
                Some((t, v)) if t == time => {
                    write!(out, ",{v}")?;
                    cursor.advance()?;
                }
                _ => match cursor.held.filter(|_| options.zero_order_hold) {
                    Some(v) => write!(out, ",{v}")?,
                    None => write!(out, ",")?,
                },
            }
        }
        writeln!(out)?;
        rows += 1;
    }
    out.flush()?;
    Ok(rows)
}
