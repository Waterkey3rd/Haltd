//! Page-cached `.hlidx` reader and decoded `.hlrec` frame LRU used by [`crate::ReplayStore`].

use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::codec::{decode_samples_v2, TAG_SAMPLES};
use crate::index::{read_exact_at, FrameEntry, LevelRange, SeriesIndexDir};
use crate::lru::ByteLru;
use crate::summary::{L0Node, SummaryNode};

const IDX_PAGE_SIZE: u64 = 16 * 1024;

pub(super) struct DecodedFrame {
    pub t: Vec<i64>,
    pub v: Vec<f64>,
}

pub(super) struct SegmentFiles {
    pub hlrec_path: PathBuf,
    pub hlidx_path: PathBuf,
    pub hlidx_len: u64,
    pub l0_span: u64,
    pub l1_span: u64,
    pub fanout: u64,
    pub temp_hlidx: bool,
}

pub(super) struct SeriesSegmentSlice {
    pub seg_idx: usize,
    pub dir: SeriesIndexDir,
    pub base_global_index: u64,
    pub t_min_ns: i64,
    pub t_max_ns: i64,
}

pub(super) struct ReplayCaches {
    pub handles: ByteLru<(usize, bool), Arc<File>>,
    pub idx_pages: ByteLru<(usize, u64), Arc<[u8]>>,
    pub frames: ByteLru<(usize, u64), Arc<DecodedFrame>>,
}

pub(super) struct ReplayInner {
    pub segments: Vec<SegmentFiles>,
    pub caches: Mutex<ReplayCaches>,
}

impl Drop for ReplayInner {
    fn drop(&mut self) {
        for seg in &self.segments {
            if seg.temp_hlidx {
                let _ = fs::remove_file(&seg.hlidx_path);
            }
        }
    }
}

impl ReplayInner {
    fn open_file(&self, seg_idx: usize, is_idx: bool) -> io::Result<Arc<File>> {
        let key = (seg_idx, is_idx);
        {
            let mut caches = self.caches.lock().expect("replay cache lock");
            if let Some(file) = caches.handles.get(&key) {
                return Ok(Arc::clone(file));
            }
        }
        let path = if is_idx {
            &self.segments[seg_idx].hlidx_path
        } else {
            &self.segments[seg_idx].hlrec_path
        };
        let file = Arc::new(File::open(path)?);
        let mut caches = self.caches.lock().expect("replay cache lock");
        caches.handles.insert(key, Arc::clone(&file), 1);
        Ok(file)
    }

    pub(super) fn read_idx_exact(
        &self,
        seg_idx: usize,
        offset: u64,
        out: &mut [u8],
    ) -> io::Result<()> {
        let file_len = self.segments[seg_idx].hlidx_len;
        let mut written = 0usize;
        let mut pos = offset;
        while written < out.len() {
            let page_idx = pos / IDX_PAGE_SIZE;
            let page_start = page_idx * IDX_PAGE_SIZE;
            let page = self.load_idx_page(seg_idx, page_idx, page_start, file_len)?;
            let in_page = (pos - page_start) as usize;
            if in_page >= page.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "hlidx read past EOF",
                ));
            }
            let take = (out.len() - written).min(page.len() - in_page);
            out[written..written + take].copy_from_slice(&page[in_page..in_page + take]);
            written += take;
            pos += take as u64;
        }
        Ok(())
    }

    /// Visit contiguous fixed-size records `[count]` starting at `offset` with ONE cache lookup per 16 KiB page.
    pub(super) fn visit_idx_records<const N: usize>(
        &self,
        seg_idx: usize,
        offset: u64,
        count: u64,
        mut f: impl FnMut([u8; N]),
    ) -> io::Result<()> {
        if count == 0 {
            return Ok(());
        }
        let total_bytes = count.saturating_mul(N as u64);
        let file_len = self.segments[seg_idx].hlidx_len;
        let mut pos = offset;
        let end = offset.saturating_add(total_bytes);
        let mut carry = [0u8; N];
        let mut carry_len = 0usize;

        while pos < end {
            let page_idx = pos / IDX_PAGE_SIZE;
            let page_start = page_idx * IDX_PAGE_SIZE;
            let page = self.load_idx_page(seg_idx, page_idx, page_start, file_len)?;
            let in_page = (pos - page_start) as usize;
            if in_page >= page.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "hlidx batch read past EOF",
                ));
            }
            let avail = (end - pos).min((page.len() - in_page) as u64) as usize;
            let mut slice = &page[in_page..in_page + avail];
            pos += avail as u64;

            if carry_len > 0 {
                let need = N - carry_len;
                if slice.len() < need {
                    carry[carry_len..carry_len + slice.len()].copy_from_slice(slice);
                    carry_len += slice.len();
                    continue;
                }
                carry[carry_len..N].copy_from_slice(&slice[..need]);
                f(carry);
                carry_len = 0;
                slice = &slice[need..];
            }

            let (chunks, rem) = slice.as_chunks::<N>();
            for &chunk in chunks {
                f(chunk);
            }
            if !rem.is_empty() {
                carry[..rem.len()].copy_from_slice(rem);
                carry_len = rem.len();
            }
        }
        Ok(())
    }

    fn load_idx_page(
        &self,
        seg_idx: usize,
        page_idx: u64,
        page_start: u64,
        file_len: u64,
    ) -> io::Result<Arc<[u8]>> {
        let key = (seg_idx, page_idx);
        {
            let mut caches = self.caches.lock().expect("replay cache lock");
            if let Some(page) = caches.idx_pages.get(&key) {
                return Ok(Arc::clone(page));
            }
        }
        let len = file_len.saturating_sub(page_start).min(IDX_PAGE_SIZE) as usize;
        let mut buf = vec![0u8; len];
        let file = self.open_file(seg_idx, true)?;
        read_exact_at(&file, &mut buf, page_start)?;
        let arc: Arc<[u8]> = Arc::from(buf);
        let mut caches = self.caches.lock().expect("replay cache lock");
        caches.idx_pages.insert(key, Arc::clone(&arc), len.max(1));
        Ok(arc)
    }

    pub(super) fn read_frame_entry(
        &self,
        seg_idx: usize,
        dir: &SeriesIndexDir,
        idx: u64,
    ) -> io::Result<FrameEntry> {
        let mut buf = [0u8; FrameEntry::BYTE_LEN];
        let off = dir.frames_offset + idx * FrameEntry::BYTE_LEN as u64;
        self.read_idx_exact(seg_idx, off, &mut buf)?;
        Ok(FrameEntry::from_le_bytes(buf))
    }

    pub(super) fn read_summary_node(
        &self,
        seg_idx: usize,
        level: &LevelRange,
        idx: u64,
    ) -> io::Result<SummaryNode> {
        let mut buf = [0u8; SummaryNode::BYTE_LEN];
        let off = level.offset + idx * SummaryNode::BYTE_LEN as u64;
        self.read_idx_exact(seg_idx, off, &mut buf)?;
        Ok(SummaryNode::from_le_bytes(buf))
    }

    pub(super) fn visit_l0_range(
        &self,
        seg_idx: usize,
        dir: &SeriesIndexDir,
        lo: u64,
        hi: u64,
        mut f: impl FnMut(L0Node),
    ) -> io::Result<()> {
        let off = dir.l0_offset + lo * L0Node::BYTE_LEN as u64;
        self.visit_idx_records::<{ L0Node::BYTE_LEN }>(seg_idx, off, hi.saturating_sub(lo), |b| {
            f(L0Node::from_le_bytes(b));
        })
    }

    pub(super) fn visit_summary_range(
        &self,
        seg_idx: usize,
        level: &LevelRange,
        lo: u64,
        hi: u64,
        mut f: impl FnMut(SummaryNode),
    ) -> io::Result<()> {
        let off = level.offset + lo * SummaryNode::BYTE_LEN as u64;
        self.visit_idx_records::<{ SummaryNode::BYTE_LEN }>(
            seg_idx,
            off,
            hi.saturating_sub(lo),
            |b| f(SummaryNode::from_le_bytes(b)),
        )
    }

    pub(super) fn read_decoded_frame(
        &self,
        seg_idx: usize,
        entry: FrameEntry,
    ) -> io::Result<Arc<DecodedFrame>> {
        let key = (seg_idx, entry.file_offset);
        {
            let mut caches = self.caches.lock().expect("replay cache lock");
            if let Some(frame) = caches.frames.get(&key) {
                return Ok(Arc::clone(frame));
            }
        }
        let mut raw = vec![0u8; entry.frame_bytes as usize];
        let file = self.open_file(seg_idx, false)?;
        read_exact_at(&file, &mut raw, entry.file_offset)?;
        if raw.len() < 5 || raw[0] != TAG_SAMPLES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "indexed frame is not TAG_SAMPLES",
            ));
        }
        let (_, t, v) = decode_samples_v2(&raw[5..])?;
        let weight = t.len().saturating_mul(16).saturating_add(64);
        let decoded = Arc::new(DecodedFrame { t, v });
        let mut caches = self.caches.lock().expect("replay cache lock");
        caches.frames.insert(key, Arc::clone(&decoded), weight);
        Ok(decoded)
    }

    fn find_frame_for_index(
        &self,
        seg_idx: usize,
        dir: &SeriesIndexDir,
        local_idx: u64,
    ) -> io::Result<u64> {
        let mut lo = 0u64;
        let mut hi = dir.frames_count;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = self.read_frame_entry(seg_idx, dir, mid)?;
            if entry.first_index <= local_idx {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    pub(super) fn lower_bound_in_slice(
        &self,
        slice: &SeriesSegmentSlice,
        t: i64,
    ) -> io::Result<u64> {
        let total = slice.dir.total_samples;
        if total == 0 || t <= slice.t_min_ns {
            return Ok(0);
        }
        if t > slice.t_max_ns {
            return Ok(total);
        }
        let mut lo = 0u64;
        let mut hi = slice.dir.frames_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = self.read_frame_entry(slice.seg_idx, &slice.dir, mid)?;
            if entry.t_first_ns < t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            let prev_entry = self.read_frame_entry(slice.seg_idx, &slice.dir, lo - 1)?;
            let frame = self.read_decoded_frame(slice.seg_idx, prev_entry)?;
            let pos = frame.t.partition_point(|&ts| ts < t);
            if pos < frame.t.len() {
                return Ok(prev_entry.first_index + pos as u64);
            }
        }
        if lo < slice.dir.frames_count {
            let entry = self.read_frame_entry(slice.seg_idx, &slice.dir, lo)?;
            Ok(entry.first_index)
        } else {
            Ok(total)
        }
    }

    pub(super) fn sample_at(
        &self,
        slice: &SeriesSegmentSlice,
        local_idx: u64,
    ) -> io::Result<(i64, f64)> {
        let f_idx = self.find_frame_for_index(slice.seg_idx, &slice.dir, local_idx)?;
        let entry = self.read_frame_entry(slice.seg_idx, &slice.dir, f_idx)?;
        let frame = self.read_decoded_frame(slice.seg_idx, entry)?;
        let off = (local_idx - entry.first_index) as usize;
        Ok((frame.t[off], frame.v[off]))
    }

    pub(super) fn visit_local_range(
        &self,
        slice: &SeriesSegmentSlice,
        lo: u64,
        hi: u64,
        mut f: impl FnMut(u64, i64, f64) -> bool,
    ) -> io::Result<()> {
        if lo >= hi || slice.dir.frames_count == 0 {
            return Ok(());
        }
        let mut frame_idx = self.find_frame_for_index(slice.seg_idx, &slice.dir, lo)?;
        while frame_idx < slice.dir.frames_count {
            let entry = self.read_frame_entry(slice.seg_idx, &slice.dir, frame_idx)?;
            if entry.first_index >= hi {
                break;
            }
            let frame = self.read_decoded_frame(slice.seg_idx, entry)?;
            let start = lo.saturating_sub(entry.first_index) as usize;
            let end = (hi - entry.first_index).min(frame.t.len() as u64) as usize;
            for i in start..end {
                if !f(entry.first_index + i as u64, frame.t[i], frame.v[i]) {
                    return Ok(());
                }
            }
            frame_idx += 1;
        }
        Ok(())
    }

    pub(super) fn cache_bytes(&self) -> usize {
        let caches = self.caches.lock().expect("replay cache lock");
        caches.frames.bytes() + caches.idx_pages.bytes()
    }
}
