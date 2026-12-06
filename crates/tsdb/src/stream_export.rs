//! Real-time streaming `.csv` (watermark-ordered with optional ZOH) and `.jsonl` writers.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{CsvOptions, Series, Tsdb};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamingStats {
    pub rows: u64,
    pub samples: u64,
    pub dropped: u64,
}

const READ_CHUNK: usize = 4096;
const SYNC_INTERVAL: Duration = Duration::from_secs(1);

pub struct StreamingCsvWriter {
    tsdb: Arc<Tsdb>,
    series: Vec<(u32, String)>,
    out: BufWriter<File>,
    cursors: Vec<u64>,
    pending: Vec<VecDeque<(i64, f64)>>,
    held: Vec<Option<f64>>,
    options: CsvOptions,
    watermark_ns: i64,
    origin: Option<i64>,
    max_seen_t: Option<i64>,
    stats: StreamingStats,
    last_sync: Instant,
}

impl StreamingCsvWriter {
    pub fn new(
        tsdb: Arc<Tsdb>,
        path: &Path,
        series_ids: Vec<u32>,
        options: CsvOptions,
        watermark: Duration,
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut series = Vec::with_capacity(series_ids.len());
        let mut cursors = Vec::with_capacity(series_ids.len());
        for id in series_ids {
            if let Some(s) = tsdb.get(id) {
                cursors.push(s.total());
                series.push((id, s.meta().name));
            }
        }
        let mut out = BufWriter::new(File::create(path)?);
        write!(out, "t_s")?;
        for (_, name) in &series {
            write!(out, ",{}", name.replace(',', ";"))?;
        }
        writeln!(out)?;
        out.flush()?;

        let count = series.len();
        Ok(Self {
            tsdb,
            series,
            out,
            cursors,
            pending: vec![VecDeque::new(); count],
            held: vec![None; count],
            options,
            watermark_ns: watermark.as_nanos().min(i64::MAX as u128) as i64,
            origin: (!options.relative_time).then_some(options.session_origin_ns),
            max_seen_t: None,
            stats: StreamingStats::default(),
            last_sync: Instant::now(),
        })
    }

    pub fn stats(&self) -> StreamingStats {
        self.stats
    }

    pub fn drain_and_flush(&mut self, flush_all: bool) -> io::Result<u64> {
        for idx in 0..self.series.len() {
            let id = self.series[idx].0;
            let Some(s): Option<Arc<Series>> = self.tsdb.get(id) else {
                continue;
            };
            loop {
                let chunk = s.read_since(self.cursors[idx], READ_CHUNK);
                self.stats.dropped += chunk.dropped;
                if chunk.t.is_empty() {
                    break;
                }
                self.cursors[idx] = chunk.next;
                for (t, v) in chunk.t.into_iter().zip(chunk.v) {
                    self.max_seen_t = Some(self.max_seen_t.map_or(t, |prev| prev.max(t)));
                    self.pending[idx].push_back((t, v));
                }
            }
        }

        let cutoff = if flush_all {
            i64::MAX
        } else {
            let Some(max_t) = self.max_seen_t else {
                return Ok(0);
            };
            max_t.saturating_sub(self.watermark_ns)
        };

        let mut rows_now = 0u64;
        loop {
            let next_t = self
                .pending
                .iter()
                .filter_map(|q| q.front().map(|(t, _)| *t))
                .min();
            let Some(time) = next_t else { break };
            if time > cutoff {
                break;
            }
            let origin = *self.origin.get_or_insert(time);
            write!(self.out, "{:.9}", (time - origin) as f64 / 1e9)?;
            for (idx, q) in self.pending.iter_mut().enumerate() {
                match q.front() {
                    Some(&(t, v)) if t == time => {
                        q.pop_front();
                        write!(self.out, ",{v}")?;
                        self.held[idx] = Some(v);
                        self.stats.samples += 1;
                    }
                    _ => match self.held[idx].filter(|_| self.options.zero_order_hold) {
                        Some(v) => write!(self.out, ",{v}")?,
                        None => write!(self.out, ",")?,
                    },
                }
            }
            writeln!(self.out)?;
            self.stats.rows += 1;
            rows_now += 1;
        }

        self.out.flush()?;
        if flush_all || (rows_now > 0 && self.last_sync.elapsed() >= SYNC_INTERVAL) {
            self.out.get_ref().sync_data()?;
            self.last_sync = Instant::now();
        }
        Ok(rows_now)
    }

    pub fn finish(mut self) -> io::Result<StreamingStats> {
        self.drain_and_flush(true)?;
        Ok(self.stats)
    }
}

pub struct StreamingJsonlWriter {
    tsdb: Arc<Tsdb>,
    series: Vec<(u32, String)>,
    out: BufWriter<File>,
    cursors: Vec<u64>,
    relative_time: bool,
    origin: Option<i64>,
    stats: StreamingStats,
    last_sync: Instant,
}

impl StreamingJsonlWriter {
    pub fn new(
        tsdb: Arc<Tsdb>,
        path: &Path,
        series_ids: Vec<u32>,
        relative_time: bool,
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut series = Vec::with_capacity(series_ids.len());
        let mut cursors = Vec::with_capacity(series_ids.len());
        for id in series_ids {
            if let Some(s) = tsdb.get(id) {
                cursors.push(s.total());
                series.push((id, s.meta().name));
            }
        }
        let out = BufWriter::new(File::create(path)?);
        Ok(Self {
            tsdb,
            series,
            out,
            cursors,
            relative_time,
            origin: (!relative_time).then_some(0),
            stats: StreamingStats::default(),
            last_sync: Instant::now(),
        })
    }

    pub fn stats(&self) -> StreamingStats {
        self.stats
    }

    pub fn drain_and_flush(&mut self, flush_all: bool) -> io::Result<u64> {
        let mut pending: Vec<(i64, usize, f64)> = Vec::new();
        for idx in 0..self.series.len() {
            let id = self.series[idx].0;
            let Some(s) = self.tsdb.get(id) else {
                continue;
            };
            loop {
                let chunk = s.read_since(self.cursors[idx], READ_CHUNK);
                self.stats.dropped += chunk.dropped;
                if chunk.t.is_empty() {
                    break;
                }
                self.cursors[idx] = chunk.next;
                for (t, v) in chunk.t.into_iter().zip(chunk.v) {
                    pending.push((t, idx, v));
                }
            }
        }
        pending.sort_by_key(|(t, idx, _)| (*t, *idx));

        let mut rows_now = 0u64;
        if let Some(&(first_t, _, _)) = pending.first() {
            let origin = if self.relative_time {
                *self.origin.get_or_insert(first_t)
            } else {
                0
            };
            for (t_ns, idx, value) in pending {
                let line = serde_json::to_string(&serde_json::json!({
                    "t_s": (t_ns - origin) as f64 / 1e9,
                    "series": &self.series[idx].1,
                    "value": value,
                }))
                .map_err(io::Error::other)?;
                writeln!(self.out, "{line}")?;
                self.stats.rows += 1;
                self.stats.samples += 1;
                rows_now += 1;
            }
        }
        self.out.flush()?;
        if flush_all || (rows_now > 0 && self.last_sync.elapsed() >= SYNC_INTERVAL) {
            self.out.get_ref().sync_data()?;
            self.last_sync = Instant::now();
        }
        Ok(rows_now)
    }

    pub fn finish(mut self) -> io::Result<StreamingStats> {
        self.drain_and_flush(true)?;
        Ok(self.stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("haltd-stream-{}-{name}", std::process::id()))
    }

    #[test]
    fn streaming_csv_watermark_orders_interleaved_series_and_matches_batch_export() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("sig_a".to_owned(), None, None);
        let b = tsdb.create_series("sig_b".to_owned(), None, None);

        let stream_path = scratch("stream.csv");
        let batch_path = scratch("batch.csv");
        let opts = CsvOptions {
            zero_order_hold: true,
            relative_time: true,
            session_origin_ns: 0,
        };
        let mut writer = StreamingCsvWriter::new(
            tsdb.clone(),
            &stream_path,
            vec![a.id(), b.id()],
            opts,
            Duration::from_millis(100),
        )
        .unwrap();

        a.push(1_000_000_000, 1.0);
        a.push(1_050_000_000, 2.0);
        // Push sample on `a` well beyond 100ms watermark before `b` pushes t=1.02s!
        a.push(1_300_000_000, 3.0);
        // At cutoff 1.2s, only t=1.0s and t=1.05s would flush; Wait — push `b` at 1.02s first!
        b.push(1_020_000_000, 10.0);
        let flushed = writer.drain_and_flush(false).unwrap();
        assert_eq!(flushed, 3); // 1.00, 1.02, 1.05 flushed to disk BEFORE finish!
        let mid_text = std::fs::read_to_string(&stream_path).unwrap();
        assert!(mid_text.contains("0.020000000,1,10"));

        b.push(1_350_000_000, 20.0);
        let stats = writer.finish().unwrap();
        assert_eq!(stats.rows, 5);

        tsdb.export_csv_with(&[a.id(), b.id()], 0, i64::MAX, opts, &batch_path)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&stream_path).unwrap(),
            std::fs::read_to_string(&batch_path).unwrap()
        );
    }
}
