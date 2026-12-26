//! Single canonical `HLREC\x002\n` + live `.hlidx` segment writer shared by
//! both explicit [`crate::Recorder`] and [`crate::RollingRecorder`].

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::codec::{
    encode_samples_v2, HLREC_MAGIC_V2, TAG_CHECKPOINT, TAG_EVENT, TAG_SAMPLES, TAG_SERIES,
    TAG_SESSION_META,
};
use crate::index::{hlidx_path_for, IndexDirectory, LiveIndexWriter};
use crate::record::{Checkpoint, SessionMeta};
use crate::rolling::RollingSegment;
use crate::{Event, SeriesMeta};

pub(crate) fn unix_now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64)
}

/// Write `[u8 tag, u32 payload_len_le, payload...]` and return total bytes written.
pub(crate) fn write_frame(out: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<u64> {
    out.write_all(&[tag])?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(payload)?;
    Ok(5u64.saturating_add(payload.len() as u64))
}

/// Active `HLREC\x002\n` segment writing sample blocks and live `.hlidx` journal together.
pub struct SegmentFile {
    pub seq: u64,
    pub file_name: String,
    out: BufWriter<File>,
    index: LiveIndexWriter,
    bytes_written: u64,
    pub started: Instant,
    pub started_unix_ns: i64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub samples: u64,
    pub dirty_since_sync: bool,
    pub last_sync: Instant,
    pub manifest_dirty: bool,
}

impl SegmentFile {
    pub fn open_in_dir(
        dir: &Path,
        seq: u64,
        meta: &SessionMeta,
        series: &[SeriesMeta],
    ) -> io::Result<Self> {
        let now_ns = unix_now_ns();
        let unix_secs = (now_ns / 1_000_000_000).max(0);
        let file_name = format!("seg_{seq:06}_{unix_secs}.hlrec");
        Self::create(dir.join(&file_name), file_name, seq, now_ns, meta, series)
    }

    pub fn create_standalone(
        path: PathBuf,
        meta: &SessionMeta,
        series: &[SeriesMeta],
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("recording.hlrec")
            .to_owned();
        Self::create(path, file_name, 1, unix_now_ns(), meta, series)
    }

    fn create(
        path: PathBuf,
        file_name: String,
        seq: u64,
        now_ns: i64,
        meta: &SessionMeta,
        series: &[SeriesMeta],
    ) -> io::Result<Self> {
        let file = File::create(&path)?;
        let mut out = BufWriter::new(file);
        out.write_all(HLREC_MAGIC_V2)?;
        let mut bytes_written = HLREC_MAGIC_V2.len() as u64;

        let mut seg_meta = meta.clone();
        seg_meta.version = 2;
        seg_meta.segment_seq = seq;
        if seg_meta.origin_unix_ns == 0 {
            seg_meta.origin_unix_ns = now_ns;
        }
        if seg_meta.status.is_empty() {
            seg_meta.status = "active".to_owned();
        }
        let meta_payload = serde_json::to_vec(&seg_meta).map_err(io::Error::other)?;
        bytes_written += write_frame(&mut out, TAG_SESSION_META, &meta_payload)?;

        let mut index = LiveIndexWriter::create(hlidx_path_for(&path), Some(seg_meta))?;
        for s in series {
            let s_payload = serde_json::to_vec(s).map_err(io::Error::other)?;
            bytes_written += write_frame(&mut out, TAG_SERIES, &s_payload)?;
            index.register_series(s.clone());
        }
        out.flush()?;
        index.flush()?;

        Ok(Self {
            seq,
            file_name,
            out,
            index,
            bytes_written,
            started: Instant::now(),
            started_unix_ns: now_ns,
            t_min_ns: None,
            t_max_ns: None,
            samples: 0,
            dirty_since_sync: true,
            last_sync: Instant::now(),
            manifest_dirty: true,
        })
    }

    pub fn current_bytes(&self) -> u64 {
        self.bytes_written
    }

    pub fn write_series(&mut self, meta: &SeriesMeta) -> io::Result<()> {
        let payload = serde_json::to_vec(meta).map_err(io::Error::other)?;
        self.bytes_written += write_frame(&mut self.out, TAG_SERIES, &payload)?;
        self.index.register_series(meta.clone());
        self.dirty_since_sync = true;
        Ok(())
    }

    pub fn write_samples(
        &mut self,
        series_id: u32,
        times: &[i64],
        values: &[f64],
    ) -> io::Result<()> {
        if times.is_empty() {
            return Ok(());
        }
        if let (Some(&first), Some(&last)) = (times.first(), times.last()) {
            self.t_min_ns = Some(self.t_min_ns.map_or(first, |p| p.min(first)));
            self.t_max_ns = Some(self.t_max_ns.map_or(last, |p| p.max(last)));
        }
        let frame_offset = self.bytes_written;
        let payload = encode_samples_v2(series_id, times, values);
        let frame_bytes = write_frame(&mut self.out, TAG_SAMPLES, &payload)?;
        self.bytes_written += frame_bytes;
        self.index
            .push_frame(series_id, frame_offset, frame_bytes as u32, times, values)?;
        self.samples = self.samples.saturating_add(times.len() as u64);
        self.dirty_since_sync = true;
        self.manifest_dirty = true;
        Ok(())
    }

    pub fn write_event(&mut self, event: &Event) -> io::Result<()> {
        let payload = serde_json::to_vec(event).map_err(io::Error::other)?;
        self.bytes_written += write_frame(&mut self.out, TAG_EVENT, &payload)?;
        self.index.push_event(event.clone());
        self.dirty_since_sync = true;
        self.manifest_dirty = true;
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.index.flush()
    }

    pub fn sync_file(&mut self) -> io::Result<()> {
        self.flush()?;
        self.out.get_ref().sync_data()?;
        self.dirty_since_sync = false;
        self.last_sync = Instant::now();
        Ok(())
    }

    pub fn snapshot_meta(&self) -> RollingSegment {
        RollingSegment {
            seq: self.seq,
            file: self.file_name.clone(),
            started_unix_ns: self.started_unix_ns,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            samples: self.samples,
            bytes: self.bytes_written,
            status: "active".to_owned(),
        }
    }

    pub fn seal(mut self, status: &str) -> io::Result<(RollingSegment, IndexDirectory)> {
        let cp = Checkpoint {
            samples: self.samples,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
        };
        let payload = serde_json::to_vec(&cp).map_err(io::Error::other)?;
        self.bytes_written += write_frame(&mut self.out, TAG_CHECKPOINT, &payload)?;
        self.sync_file()?;
        let bytes = self.bytes_written;
        drop(self.out);
        let dir = self.index.seal(bytes, Some(cp))?;
        let seg = RollingSegment {
            seq: self.seq,
            file: self.file_name,
            started_unix_ns: self.started_unix_ns,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            samples: self.samples,
            bytes,
            status: status.to_owned(),
        };
        Ok((seg, dir))
    }
}
