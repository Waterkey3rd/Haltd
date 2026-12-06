//! `.hlrec` recordings: a tagged stream of series metadata, sample blocks and
//! events, appended by a background thread so samplers never touch the disk.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{write_csv_series, CsvColumn, CsvOptions, Event, SeriesMeta, Tsdb};

pub(crate) const MAGIC: &[u8; 8] = b"HLREC\x001\n";
/// Accepted when reading recordings written before the rename to Haltd.
const LEGACY_MAGIC: &[u8; 8] = b"JLREC\x001\n";
pub(crate) const TAG_SERIES: u8 = 1;
pub(crate) const TAG_SAMPLES: u8 = 2;
pub(crate) const TAG_EVENT: u8 = 3;
pub(crate) const TAG_SESSION_META: u8 = 4;
pub(crate) const TAG_CHECKPOINT: u8 = 5;
const FLUSH_INTERVAL: Duration = Duration::from_millis(200);
const DEFAULT_SYNC_INTERVAL: Duration = Duration::from_millis(1000);
pub(crate) const CHUNK_LIMIT: usize = 1 << 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionMeta {
    pub version: u32,
    pub workspace: Option<String>,
    pub device: Option<String>,
    pub elf: Option<String>,
    pub origin_unix_ns: i64,
    pub rate_hz: Option<u32>,
    pub segment_seq: u64,
    pub status: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Checkpoint {
    pub samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryInfo {
    pub recovered: bool,
    pub dropped_tail_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingStats {
    pub samples: u64,
    /// Samples lost because the ring overwrote them before they were written.
    pub dropped: u64,
}

struct Counters {
    samples: AtomicU64,
    dropped: AtomicU64,
}

pub struct Recorder {
    path: PathBuf,
    started_ns: i64,
    stop: Arc<AtomicBool>,
    counters: Arc<Counters>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

pub(crate) fn write_frame(out: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    out.write_all(&[tag])?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(payload)
}

pub(crate) fn encode_samples_payload(id: u32, times: &[i64], values: &[f64]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8 + times.len() * 16);
    payload.extend_from_slice(&id.to_le_bytes());
    payload.extend_from_slice(&(times.len() as u32).to_le_bytes());
    for t in times {
        payload.extend_from_slice(&t.to_le_bytes());
    }
    for v in values {
        payload.extend_from_slice(&v.to_le_bytes());
    }
    payload
}

struct Writer {
    tsdb: Arc<Tsdb>,
    out: BufWriter<File>,
    cursors: BTreeMap<u32, u64>,
    skip_until_t: BTreeMap<u32, i64>,
    last_event: u64,
    skip_event_until_t: Option<i64>,
    counters: Arc<Counters>,
    sync_interval: Duration,
    last_sync: Instant,
    dirty_since_sync: bool,
    t_min_ns: Option<i64>,
    t_max_ns: Option<i64>,
}

impl Writer {
    fn note_sample_bounds(&mut self, times: &[i64]) {
        if let (Some(&first), Some(&last)) = (times.first(), times.last()) {
            self.t_min_ns = Some(self.t_min_ns.map_or(first, |prev| prev.min(first)));
            self.t_max_ns = Some(self.t_max_ns.map_or(last, |prev| prev.max(last)));
        }
    }

    fn flush_once(&mut self) -> io::Result<()> {
        for series in self.tsdb.list() {
            let id = series.id();
            if !self.cursors.contains_key(&id) {
                let meta = serde_json::to_vec(&series.meta()).map_err(io::Error::other)?;
                write_frame(&mut self.out, TAG_SERIES, &meta)?;
                self.dirty_since_sync = true;
                // Only what arrives after the recording started belongs to it.
                self.cursors.insert(id, series.total());
                continue;
            }
            loop {
                let cursor = self.cursors[&id];
                let chunk = series.read_since(cursor, CHUNK_LIMIT);
                self.counters
                    .dropped
                    .fetch_add(chunk.dropped, Ordering::Relaxed);
                if chunk.t.is_empty() {
                    break;
                }
                let min_t = self.skip_until_t.get(&id).copied();
                let (times, values): (Vec<i64>, Vec<f64>) = match min_t {
                    Some(cutoff) => chunk
                        .t
                        .into_iter()
                        .zip(chunk.v)
                        .filter(|(t, _)| *t > cutoff)
                        .unzip(),
                    None => (chunk.t, chunk.v),
                };
                self.cursors.insert(id, chunk.next);
                if times.is_empty() {
                    continue;
                }
                self.skip_until_t.remove(&id);
                self.note_sample_bounds(&times);
                let payload = encode_samples_payload(id, &times, &values);
                write_frame(&mut self.out, TAG_SAMPLES, &payload)?;
                self.counters
                    .samples
                    .fetch_add(times.len() as u64, Ordering::Relaxed);
                self.dirty_since_sync = true;
            }
        }
        for event in self.tsdb.events_since(self.last_event) {
            self.last_event = event.seq;
            if self
                .skip_event_until_t
                .is_some_and(|cutoff| event.t <= cutoff)
            {
                continue;
            }
            let payload = serde_json::to_vec(&event).map_err(io::Error::other)?;
            write_frame(&mut self.out, TAG_EVENT, &payload)?;
            self.dirty_since_sync = true;
        }
        self.skip_event_until_t = None;
        self.out.flush()?;
        if self.dirty_since_sync && self.last_sync.elapsed() >= self.sync_interval {
            self.out.get_ref().sync_data()?;
            self.dirty_since_sync = false;
            self.last_sync = Instant::now();
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.flush_once()?;
        let cp = Checkpoint {
            samples: self.counters.samples.load(Ordering::Relaxed),
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
        };
        let cp_payload = serde_json::to_vec(&cp).map_err(io::Error::other)?;
        write_frame(&mut self.out, TAG_CHECKPOINT, &cp_payload)?;
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        Ok(())
    }
}

impl Recorder {
    pub fn start(tsdb: Arc<Tsdb>, path: &Path) -> io::Result<Self> {
        Self::start_with_options(tsdb, path, None, None)
    }

    /// Start streaming `.hlrec` to `path`, optionally embedding initial metadata
    /// and seamless pre-roll history captured prior to start.
    pub fn start_with_options(
        tsdb: Arc<Tsdb>,
        path: &Path,
        session_meta: Option<SessionMeta>,
        pre_roll: Option<Recording>,
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::create(path)?;
        let mut out = BufWriter::new(file);
        out.write_all(MAGIC)?;
        if let Some(meta) = session_meta.as_ref() {
            let payload = serde_json::to_vec(meta).map_err(io::Error::other)?;
            write_frame(&mut out, TAG_SESSION_META, &payload)?;
        }

        let stop = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters {
            samples: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        });
        let mut started_ns = tsdb.now_ns();
        let mut last_event = tsdb.events_since(0).last().map_or(0, |event| event.seq);

        let live_series = tsdb.list();
        let live_by_name: BTreeMap<String, u32> = live_series
            .iter()
            .map(|s| (s.meta().name, s.id()))
            .collect();
        let mut next_pre_id = live_series.iter().map(|s| s.id()).max().unwrap_or(0) + 1;

        let mut cursors = BTreeMap::new();
        let mut skip_until_t = BTreeMap::new();
        let mut skip_event_until_t: Option<i64> = None;
        let mut t_min_ns: Option<i64> = None;
        let mut t_max_ns: Option<i64> = None;
        let mut pre_samples = 0u64;

        if let Some(pre) = pre_roll {
            let mut id_remap = BTreeMap::new();
            for mut meta in pre.series {
                let target_id = if let Some(&live_id) = live_by_name.get(&meta.name) {
                    live_id
                } else {
                    let id = next_pre_id;
                    next_pre_id += 1;
                    id
                };
                id_remap.insert(meta.id, (target_id, live_by_name.contains_key(&meta.name)));
                meta.id = target_id;
                let encoded = serde_json::to_vec(&meta).map_err(io::Error::other)?;
                write_frame(&mut out, TAG_SERIES, &encoded)?;
                if live_by_name.contains_key(&meta.name) {
                    cursors.insert(target_id, 0);
                }
            }
            for (old_id, pts) in pre.samples {
                let Some((target_id, is_live)) = id_remap.get(&old_id).copied() else {
                    continue;
                };
                if pts.is_empty() {
                    continue;
                }
                if is_live {
                    if let Some(&(last_t, _)) = pts.last() {
                        skip_until_t.insert(target_id, last_t);
                    }
                }
                for chunk in pts.chunks(CHUNK_LIMIT) {
                    let times: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
                    let values: Vec<f64> = chunk.iter().map(|(_, v)| *v).collect();
                    if let (Some(&first), Some(&last)) = (times.first(), times.last()) {
                        t_min_ns = Some(t_min_ns.map_or(first, |p| p.min(first)));
                        t_max_ns = Some(t_max_ns.map_or(last, |p| p.max(last)));
                    }
                    let payload = encode_samples_payload(target_id, &times, &values);
                    write_frame(&mut out, TAG_SAMPLES, &payload)?;
                    pre_samples += times.len() as u64;
                }
            }
            for event in &pre.events {
                skip_event_until_t = Some(skip_event_until_t.map_or(event.t, |p| p.max(event.t)));
                let payload = serde_json::to_vec(event).map_err(io::Error::other)?;
                write_frame(&mut out, TAG_EVENT, &payload)?;
            }
            if skip_event_until_t.is_some() {
                last_event = 0;
            }
            if let Some(first_t) = t_min_ns {
                started_ns = started_ns.min(first_t);
            }
            counters.samples.store(pre_samples, Ordering::Relaxed);
        }

        let mut writer = Writer {
            tsdb,
            out,
            cursors,
            skip_until_t,
            last_event,
            skip_event_until_t,
            counters: counters.clone(),
            sync_interval: DEFAULT_SYNC_INTERVAL,
            last_sync: Instant::now(),
            dirty_since_sync: pre_samples > 0 || session_meta.is_some(),
            t_min_ns,
            t_max_ns,
        };
        // Establish every series' starting point before returning.
        writer.flush_once()?;
        let flag = stop.clone();
        let thread = thread::Builder::new()
            .name("recorder".to_owned())
            .spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    writer.flush_once()?;
                    thread::sleep(FLUSH_INTERVAL);
                }
                writer.finish()
            })?;
        Ok(Self {
            path: path.to_owned(),
            started_ns,
            stop,
            counters,
            thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn started_ns(&self) -> i64 {
        self.started_ns
    }

    pub fn stats(&self) -> RecordingStats {
        RecordingStats {
            samples: self.counters.samples.load(Ordering::Relaxed),
            dropped: self.counters.dropped.load(Ordering::Relaxed),
        }
    }

    /// Write what remains and close the file.
    pub fn stop(mut self) -> io::Result<RecordingStats> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| io::Error::other("the recorder thread panicked"))??;
        }
        Ok(self.stats())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, Default)]
pub struct Recording {
    pub meta: Option<SessionMeta>,
    pub checkpoint: Option<Checkpoint>,
    pub series: Vec<SeriesMeta>,
    pub samples: BTreeMap<u32, Vec<(i64, f64)>>,
    pub events: Vec<Event>,
}

fn parse_samples_payload(payload: &[u8]) -> io::Result<(u32, Vec<(i64, f64)>)> {
    if payload.len() < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "corrupt TAG_SAMPLES frame: payload shorter than 8 bytes",
        ));
    }
    let id = u32::from_le_bytes(payload[0..4].try_into().map_err(io::Error::other)?);
    let count = u32::from_le_bytes(payload[4..8].try_into().map_err(io::Error::other)?) as usize;
    let times_len = count
        .checked_mul(8)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "sample count overflow"))?;
    let expected = count
        .checked_mul(16)
        .and_then(|n| n.checked_add(8))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "sample byte length overflow"))?;
    if payload.len() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "corrupt TAG_SAMPLES frame: expected {expected} bytes for {count} samples, got {}",
                payload.len()
            ),
        ));
    }
    let times_end = 8 + times_len;
    let times = payload[8..times_end].as_chunks::<8>().0;
    let values = payload[times_end..expected].as_chunks::<8>().0;
    let mut out = Vec::with_capacity(count);
    for (t, v) in times.iter().zip(values) {
        out.push((i64::from_le_bytes(*t), f64::from_le_bytes(*v)));
    }
    Ok((id, out))
}

fn read_frame_header(input: &mut impl Read) -> io::Result<Option<[u8; 5]>> {
    let mut header = [0u8; 5];
    let mut filled = 0;
    while filled < 5 {
        match input.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    if filled == 0 {
        return Ok(None);
    }
    if filled < 5 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated recording frame header",
        ));
    }
    Ok(Some(header))
}

fn read_recording_inner(path: &Path, tolerant: bool) -> io::Result<(Recording, RecoveryInfo)> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut input = BufReader::new(file);
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic)?;
    if &magic != MAGIC && &magic != LEGACY_MAGIC {
        return Err(io::Error::other("not a haltd recording"));
    }
    let mut good_offset = MAGIC.len() as u64;
    let mut recording = Recording::default();
    let recover = |rec: Recording, good: u64| {
        (
            rec,
            RecoveryInfo {
                recovered: true,
                dropped_tail_bytes: file_len.saturating_sub(good),
            },
        )
    };
    let recover_or_err = |err: io::Error| -> io::Result<()> {
        if tolerant {
            Ok(())
        } else {
            Err(err)
        }
    };

    loop {
        let header = match read_frame_header(&mut input) {
            Ok(Some(h)) => h,
            Ok(None) => return Ok((recording, RecoveryInfo::default())),
            Err(err) => {
                recover_or_err(err)?;
                return Ok(recover(recording, good_offset));
            }
        };
        let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if u64::from(length as u32) > file_len.saturating_sub(good_offset + 5) {
            recover_or_err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated recording frame payload",
            ))?;
            return Ok(recover(recording, good_offset));
        }
        let mut payload = vec![0u8; length];
        if let Err(err) = input.read_exact(&mut payload) {
            recover_or_err(err)?;
            return Ok(recover(recording, good_offset));
        }
        let parsed: io::Result<()> = match header[0] {
            TAG_SERIES => serde_json::from_slice(&payload)
                .map(|meta| recording.series.push(meta))
                .map_err(io::Error::other),
            TAG_EVENT => serde_json::from_slice(&payload)
                .map(|ev| recording.events.push(ev))
                .map_err(io::Error::other),
            TAG_SAMPLES => parse_samples_payload(&payload).map(|(id, pts)| {
                recording.samples.entry(id).or_default().extend(pts);
            }),
            TAG_SESSION_META => serde_json::from_slice(&payload)
                .map(|meta| recording.meta = Some(meta))
                .map_err(io::Error::other),
            TAG_CHECKPOINT => serde_json::from_slice(&payload)
                .map(|cp| recording.checkpoint = Some(cp))
                .map_err(io::Error::other),
            // A newer writer may add frames this reader can skip.
            _ => Ok(()),
        };
        if let Err(err) = parsed {
            recover_or_err(err)?;
            return Ok(recover(recording, good_offset));
        }
        good_offset += 5 + length as u64;
    }
}

pub fn read_recording(path: &Path) -> io::Result<Recording> {
    let (recording, _) = read_recording_inner(path, false)?;
    Ok(recording)
}

/// Tolerant `.hlrec` reader: recovers all valid complete frames before a truncated
/// or corrupt tail frame rather than discarding the entire recording.
pub fn read_recording_tolerant(path: &Path) -> io::Result<(Recording, RecoveryInfo)> {
    read_recording_inner(path, true)
}

/// Write a [`Recording`] snapshot to a standalone `.hlrec` file with `sync_data()`.
pub fn write_recording_hlrec(recording: &Recording, path: &Path) -> io::Result<u64> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut out = BufWriter::new(file);
    out.write_all(MAGIC)?;
    if let Some(meta) = &recording.meta {
        let payload = serde_json::to_vec(meta).map_err(io::Error::other)?;
        write_frame(&mut out, TAG_SESSION_META, &payload)?;
    }
    for meta in &recording.series {
        let payload = serde_json::to_vec(meta).map_err(io::Error::other)?;
        write_frame(&mut out, TAG_SERIES, &payload)?;
    }
    let mut samples = 0u64;
    let mut t_min_ns: Option<i64> = None;
    let mut t_max_ns: Option<i64> = None;
    for (id, pts) in &recording.samples {
        for chunk in pts.chunks(CHUNK_LIMIT) {
            let times: Vec<i64> = chunk.iter().map(|(t, _)| *t).collect();
            let values: Vec<f64> = chunk.iter().map(|(_, v)| *v).collect();
            if let (Some(&first), Some(&last)) = (times.first(), times.last()) {
                t_min_ns = Some(t_min_ns.map_or(first, |p| p.min(first)));
                t_max_ns = Some(t_max_ns.map_or(last, |p| p.max(last)));
            }
            let payload = encode_samples_payload(*id, &times, &values);
            write_frame(&mut out, TAG_SAMPLES, &payload)?;
            samples += times.len() as u64;
        }
    }
    for event in &recording.events {
        let payload = serde_json::to_vec(event).map_err(io::Error::other)?;
        write_frame(&mut out, TAG_EVENT, &payload)?;
    }
    let cp = Checkpoint {
        samples,
        t_min_ns,
        t_max_ns,
    };
    let cp_payload = serde_json::to_vec(&cp).map_err(io::Error::other)?;
    write_frame(&mut out, TAG_CHECKPOINT, &cp_payload)?;
    out.flush()?;
    out.get_ref().sync_data()?;
    Ok(samples)
}

fn write_recording_csv(
    hlrec_path: &Path,
    only_names: Option<&[String]>,
    options: CsvOptions,
    out: impl Write,
) -> io::Result<u64> {
    let (mut recording, _) = read_recording_tolerant(hlrec_path)?;
    let selected: Vec<SeriesMeta> = recording
        .series
        .into_iter()
        .filter(|meta| only_names.is_none_or(|wanted| wanted.iter().any(|name| name == &meta.name)))
        .collect();
    let names: Vec<String> = selected.iter().map(|meta| meta.name.clone()).collect();
    let columns: Vec<CsvColumn> = selected
        .iter()
        .map(|meta| CsvColumn {
            samples: recording.samples.remove(&meta.id).unwrap_or_default(),
            seed: None,
        })
        .collect();
    write_csv_series(&names, &columns, options.session_origin_ns, options, out)
}

/// Export an `.hlrec` recording file directly to CSV without relying on the
/// in-memory ring buffer.
pub fn export_recording_csv(
    hlrec_path: &Path,
    csv_path: &Path,
    only_names: Option<&[String]>,
    options: CsvOptions,
) -> io::Result<u64> {
    let out = BufWriter::new(File::create(csv_path)?);
    write_recording_csv(hlrec_path, only_names, options, out)
}

/// Export an `.hlrec` recording file into an in-memory CSV byte buffer.
pub fn export_recording_csv_bytes(
    hlrec_path: &Path,
    only_names: Option<&[String]>,
    options: CsvOptions,
) -> io::Result<(Vec<u8>, u64)> {
    let mut out = Vec::new();
    let rows = write_recording_csv(hlrec_path, only_names, options, &mut out)?;
    Ok((out, rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EventKind;
    use serde_json::json;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("haltd-rec-{}-{name}", std::process::id()))
    }

    #[test]
    fn a_recording_holds_only_what_arrived_during_it() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);
        a.push(1, 100.0);
        let path = scratch("during.hlrec");
        let recorder = Recorder::start(tsdb.clone(), &path).unwrap();
        a.push(2, 2.0);
        let b = tsdb.create_series("b".to_owned(), None, None);
        tsdb.push_event(EventKind::Halted, json!({"reason": "pause"}));
        thread::sleep(FLUSH_INTERVAL * 2);
        b.push(3, 3.0);
        let stats = recorder.stop().unwrap();
        assert_eq!(stats.samples, 2);
        assert_eq!(stats.dropped, 0);

        let recording = read_recording(&path).unwrap();
        assert_eq!(recording.series.len(), 2);
        assert_eq!(recording.samples[&a.id()], [(2, 2.0)]);
        assert_eq!(recording.samples[&b.id()], [(3, 3.0)]);
        assert_eq!(recording.events.len(), 1);
        assert_eq!(recording.events[0].kind, EventKind::Halted);
    }

    #[test]
    fn other_files_are_rejected() {
        let path = scratch("bad.hlrec");
        std::fs::write(&path, b"not this format").unwrap();
        assert!(read_recording(&path).is_err());
    }

    #[test]
    fn a_tail_cut_inside_a_frame_is_an_error() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);
        let path = scratch("cut.hlrec");
        let recorder = Recorder::start(tsdb.clone(), &path).unwrap();
        a.push(1, 1.0);
        recorder.stop().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 3]).unwrap();
        assert!(read_recording(&path).is_err());
    }

    #[test]
    fn legacy_jlrec_recordings_still_load() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("a".to_owned(), None, None);
        let path = scratch("legacy.jlrec");
        let recorder = Recorder::start(tsdb.clone(), &path).unwrap();
        a.push(1, 4.5);
        recorder.stop().unwrap();

        let mut bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..MAGIC.len()], MAGIC);
        bytes[..LEGACY_MAGIC.len()].copy_from_slice(LEGACY_MAGIC);
        std::fs::write(&path, &bytes).unwrap();

        let recording = read_recording(&path).unwrap();
        assert_eq!(recording.samples[&a.id()], [(1, 4.5)]);
    }

    #[test]
    fn recording_exports_directly_to_csv_with_zoh_and_filter() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("sig_a".to_owned(), None, None);
        let b = tsdb.create_series("sig_b".to_owned(), None, None);
        let hlrec = scratch("export.hlrec");
        let recorder = Recorder::start(tsdb.clone(), &hlrec).unwrap();
        a.push(1_000_000_000, 5.0);
        b.push(2_000_000_000, 9.0);
        thread::sleep(FLUSH_INTERVAL * 2);
        recorder.stop().unwrap();

        let csv_path = scratch("export.csv");
        let rows = export_recording_csv(
            &hlrec,
            &csv_path,
            Some(&["sig_a".to_owned(), "sig_b".to_owned()]),
            CsvOptions {
                zero_order_hold: true,
                relative_time: true,
                session_origin_ns: 0,
            },
        )
        .unwrap();
        assert_eq!(rows, 2);
        assert_eq!(
            std::fs::read_to_string(&csv_path).unwrap(),
            "t_s,sig_a,sig_b\n0.000000000,5,\n1.000000000,5,9\n"
        );
    }

    #[test]
    fn tolerant_reader_recovers_frames_before_truncated_or_corrupt_tail() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("sig_a".to_owned(), None, None);
        let path = scratch("tolerant.hlrec");
        let rec = Recorder::start_with_options(
            tsdb.clone(),
            &path,
            Some(SessionMeta {
                version: 1,
                device: Some("STM32F103C8".to_owned()),
                status: "active".to_owned(),
                ..SessionMeta::default()
            }),
            None,
        )
        .unwrap();
        a.push(10, 1.0);
        thread::sleep(FLUSH_INTERVAL * 2);
        a.push(20, 2.0);
        rec.stop().unwrap();

        let original = std::fs::read(&path).unwrap();
        // Cut inside final checkpoint / tail bytes -> strict rejects, tolerant recovers prior frames!
        let cut = original.len() - 3;
        std::fs::write(&path, &original[..cut]).unwrap();
        assert!(read_recording(&path).is_err());

        let (recovered, info) = read_recording_tolerant(&path).unwrap();
        assert!(info.recovered);
        assert!(info.dropped_tail_bytes > 0);
        assert_eq!(
            recovered.meta.as_ref().unwrap().device.as_deref(),
            Some("STM32F103C8")
        );
        assert_eq!(recovered.samples[&a.id()], [(10, 1.0), (20, 2.0)]);

        // Append corrupt TAG_SAMPLES claiming huge count with tiny payload: no panic!
        let corrupt_path = scratch("corrupt-tag-samples.hlrec");
        let mut corrupt = original.clone();
        corrupt.push(TAG_SAMPLES);
        corrupt.extend_from_slice(&12u32.to_le_bytes());
        corrupt.extend_from_slice(&a.id().to_le_bytes());
        corrupt.extend_from_slice(&999_999u32.to_le_bytes()); // maliciously huge count
        corrupt.extend_from_slice(&[0u8; 4]);
        std::fs::write(&corrupt_path, &corrupt).unwrap();
        assert!(read_recording(&corrupt_path).is_err());
        let (rec_corrupt, info_corrupt) = read_recording_tolerant(&corrupt_path).unwrap();
        assert!(info_corrupt.recovered);
        assert_eq!(rec_corrupt.samples[&a.id()], [(10, 1.0), (20, 2.0)]);
    }

    #[test]
    fn start_with_options_merges_pre_roll_without_duplicating_live_samples() {
        let tsdb = Arc::new(Tsdb::default());
        let a = tsdb.create_series("sig_a".to_owned(), None, None);
        a.push(100, 1.0);
        a.push(200, 2.0);
        let pre_roll = Recording {
            meta: None,
            checkpoint: None,
            series: vec![a.meta()],
            samples: BTreeMap::from([(a.id(), vec![(100, 1.0)])]),
            events: Vec::new(),
        };
        let path = scratch("preroll.hlrec");
        let rec = Recorder::start_with_options(tsdb.clone(), &path, None, Some(pre_roll)).unwrap();
        a.push(300, 3.0);
        rec.stop().unwrap();

        let loaded = read_recording(&path).unwrap();
        // (200, 2.0) bridged the 200ms gap cleanly, and (100, 1.0) was NOT duplicated.
        assert_eq!(
            loaded.samples[&a.id()],
            [(100, 1.0), (200, 2.0), (300, 3.0)]
        );
    }
}
