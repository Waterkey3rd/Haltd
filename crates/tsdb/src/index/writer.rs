//! Append-only live `.hlidx` journal writer and atomic sealed index builder.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use crate::record::{Checkpoint, SessionMeta};
use crate::summary::{L0Node, SummaryAcc, SummaryNode};
use crate::{Event, SeriesMeta};

use super::{
    FrameEntry, IndexDirectory, LevelRange, SeriesIndexDir, SummaryRootDto, DEFAULT_FANOUT,
    DEFAULT_L0_SPAN, DEFAULT_L1_SPAN, HLIDX_FOOTER_LEN, HLIDX_FOOTER_MAGIC, HLIDX_HEADER_LEN,
    HLIDX_MAGIC_V2, HLIDX_VERSION,
};

const JOURNAL_MAGIC: &[u8; 8] = b"HLIDJ\x002\n";
const JTAG_FRAME: u8 = 1;
const JTAG_L0: u8 = 2;
const JTAG_L1: u8 = 3;

struct LiveSeriesState {
    meta: SeriesMeta,
    total_samples: u64,
    t_min_ns: Option<i64>,
    t_max_ns: Option<i64>,
    prev_sample: Option<(i64, f64)>,
    l0_count: u32,
    l0_t_first: i64,
    l0_min: f64,
    l0_max: f64,
    l1_count: u32,
    l1_acc: SummaryAcc,
}

impl LiveSeriesState {
    fn new(meta: SeriesMeta) -> Self {
        Self {
            meta,
            total_samples: 0,
            t_min_ns: None,
            t_max_ns: None,
            prev_sample: None,
            l0_count: 0,
            l0_t_first: 0,
            l0_min: f64::INFINITY,
            l0_max: f64::NEG_INFINITY,
            l1_count: 0,
            l1_acc: SummaryAcc::new(),
        }
    }
}

/// Append-only live `.hlidx` writer: keeps O(channels) RAM during recording and writes a
/// contiguous sealed `.hlidx` without decompressing `.hlrec` on seal.
pub struct LiveIndexWriter {
    journal_path: PathBuf,
    final_path: PathBuf,
    journal: BufWriter<File>,
    l0_span: u32,
    l1_span: u32,
    fanout: u32,
    pub(super) session_meta: Option<SessionMeta>,
    events: Vec<Event>,
    series: BTreeMap<u32, LiveSeriesState>,
}

impl LiveIndexWriter {
    pub fn create(hlidx_path: PathBuf, session_meta: Option<SessionMeta>) -> io::Result<Self> {
        let journal_path = hlidx_path.with_extension("hlidx.journal");
        let file = File::create(&journal_path)?;
        let mut journal = BufWriter::new(file);
        journal.write_all(JOURNAL_MAGIC)?;
        Ok(Self {
            journal_path,
            final_path: hlidx_path,
            journal,
            l0_span: DEFAULT_L0_SPAN,
            l1_span: DEFAULT_L1_SPAN,
            fanout: DEFAULT_FANOUT,
            session_meta,
            events: Vec::new(),
            series: BTreeMap::new(),
        })
    }

    pub fn register_series(&mut self, meta: SeriesMeta) {
        self.series
            .entry(meta.id)
            .or_insert_with(|| LiveSeriesState::new(meta));
    }

    pub fn push_event(&mut self, event: Event) {
        self.events.push(event);
    }

    pub fn push_frame(
        &mut self,
        series_id: u32,
        file_offset: u64,
        frame_bytes: u32,
        times: &[i64],
        values: &[f64],
    ) -> io::Result<()> {
        if times.is_empty() {
            return Ok(());
        }
        let state = self.series.entry(series_id).or_insert_with(|| {
            LiveSeriesState::new(SeriesMeta {
                id: series_id,
                name: format!("series_{series_id}"),
                group: None,
                color: None,
            })
        });
        let entry = FrameEntry {
            first_index: state.total_samples,
            t_first_ns: times[0],
            file_offset,
            sample_count: times.len() as u32,
            frame_bytes,
        };
        write_journal_record(
            &mut self.journal,
            JTAG_FRAME,
            series_id,
            &entry.to_le_bytes(),
        )?;

        for (&t, &v) in times.iter().zip(values) {
            state.t_min_ns = Some(state.t_min_ns.map_or(t, |p| p.min(t)));
            state.t_max_ns = Some(state.t_max_ns.map_or(t, |p| p.max(t)));

            if state.l0_count == 0 {
                state.l0_t_first = t;
                state.l0_min = f64::INFINITY;
                state.l0_max = f64::NEG_INFINITY;
            }
            if v.is_finite() {
                state.l0_min = state.l0_min.min(v);
                state.l0_max = state.l0_max.max(v);
            }
            state.l0_count += 1;
            if state.l0_count == self.l0_span {
                let node = L0Node::from_bounds(state.l0_t_first, state.l0_min, state.l0_max);
                write_journal_record(&mut self.journal, JTAG_L0, series_id, &node.to_le_bytes())?;
                state.l0_count = 0;
            }

            state.l1_acc.push(t, v, state.prev_sample);
            state.prev_sample = Some((t, v));
            state.l1_count += 1;
            if state.l1_count == self.l1_span {
                let acc = std::mem::take(&mut state.l1_acc);
                let node = acc.into_node(false);
                write_journal_record(&mut self.journal, JTAG_L1, series_id, &node.to_le_bytes())?;
                state.l1_count = 0;
            }
            state.total_samples += 1;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.journal.flush()
    }

    pub fn seal(
        mut self,
        hlrec_bytes: u64,
        checkpoint: Option<Checkpoint>,
    ) -> io::Result<IndexDirectory> {
        let ids: Vec<u32> = self.series.keys().copied().collect();
        for id in ids {
            if let Some(state) = self.series.get_mut(&id) {
                if state.l0_count > 0 {
                    let node = L0Node::from_bounds(state.l0_t_first, state.l0_min, state.l0_max);
                    write_journal_record(&mut self.journal, JTAG_L0, id, &node.to_le_bytes())?;
                    state.l0_count = 0;
                }
                if state.l1_count > 0 {
                    let acc = std::mem::take(&mut state.l1_acc);
                    let node = acc.into_node(true);
                    write_journal_record(&mut self.journal, JTAG_L1, id, &node.to_le_bytes())?;
                    state.l1_count = 0;
                }
            }
        }
        self.journal.flush()?;
        drop(self.journal);

        let (frames_map, l0_map, l1_map) = read_journal(&self.journal_path)?;
        let dir = write_sealed_index(
            &self.final_path,
            SealedIndexInput {
                l0_span: self.l0_span,
                l1_span: self.l1_span,
                fanout: self.fanout,
                hlrec_bytes,
                session_meta: self.session_meta,
                checkpoint,
                events: self.events,
                series: self
                    .series
                    .into_values()
                    .map(|s| {
                        let id = s.meta.id;
                        SeriesBuildData {
                            meta: s.meta,
                            total_samples: s.total_samples,
                            t_min_ns: s.t_min_ns,
                            t_max_ns: s.t_max_ns,
                            frames: frames_map.get(&id).cloned().unwrap_or_default(),
                            l0: l0_map.get(&id).cloned().unwrap_or_default(),
                            l1: l1_map.get(&id).cloned().unwrap_or_default(),
                        }
                    })
                    .collect(),
            },
        )?;
        let _ = fs::remove_file(&self.journal_path);
        Ok(dir)
    }
}

fn write_journal_record(
    out: &mut impl Write,
    tag: u8,
    series_id: u32,
    payload: &[u8],
) -> io::Result<()> {
    out.write_all(&[tag])?;
    out.write_all(&series_id.to_le_bytes())?;
    out.write_all(payload)
}

type JournalBuckets = (
    BTreeMap<u32, Vec<FrameEntry>>,
    BTreeMap<u32, Vec<L0Node>>,
    BTreeMap<u32, Vec<SummaryNode>>,
);

fn read_journal(path: &Path) -> io::Result<JournalBuckets> {
    let mut input = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 8];
    input.read_exact(&mut magic)?;
    if &magic != JOURNAL_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid hlidx journal magic",
        ));
    }
    let mut frames: BTreeMap<u32, Vec<FrameEntry>> = BTreeMap::new();
    let mut l0: BTreeMap<u32, Vec<L0Node>> = BTreeMap::new();
    let mut l1: BTreeMap<u32, Vec<SummaryNode>> = BTreeMap::new();
    let mut hdr = [0u8; 5];
    loop {
        match input.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e),
        }
        let tag = hdr[0];
        let id = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
        match tag {
            JTAG_FRAME => {
                let mut buf = [0u8; FrameEntry::BYTE_LEN];
                input.read_exact(&mut buf)?;
                frames
                    .entry(id)
                    .or_default()
                    .push(FrameEntry::from_le_bytes(buf));
            }
            JTAG_L0 => {
                let mut buf = [0u8; L0Node::BYTE_LEN];
                input.read_exact(&mut buf)?;
                l0.entry(id).or_default().push(L0Node::from_le_bytes(buf));
            }
            JTAG_L1 => {
                let mut buf = [0u8; SummaryNode::BYTE_LEN];
                input.read_exact(&mut buf)?;
                l1.entry(id)
                    .or_default()
                    .push(SummaryNode::from_le_bytes(buf));
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown hlidx journal tag {other}"),
                ));
            }
        }
    }
    Ok((frames, l0, l1))
}

struct SeriesBuildData {
    meta: SeriesMeta,
    total_samples: u64,
    t_min_ns: Option<i64>,
    t_max_ns: Option<i64>,
    frames: Vec<FrameEntry>,
    l0: Vec<L0Node>,
    l1: Vec<SummaryNode>,
}

struct SealedIndexInput {
    l0_span: u32,
    l1_span: u32,
    fanout: u32,
    hlrec_bytes: u64,
    session_meta: Option<SessionMeta>,
    checkpoint: Option<Checkpoint>,
    events: Vec<Event>,
    series: Vec<SeriesBuildData>,
}

fn build_upper_levels(l1: &[SummaryNode], fanout: usize) -> Vec<Vec<SummaryNode>> {
    let mut levels = Vec::new();
    let mut current = l1;
    while current.len() > 1 {
        let mut next = Vec::with_capacity(current.len().div_ceil(fanout));
        for chunk in current.chunks(fanout) {
            let mut acc = SummaryAcc::new();
            for node in chunk {
                acc.merge_node(node);
            }
            next.push(acc.into_node(chunk.len() < fanout));
        }
        levels.push(next);
        current = levels.last().expect("just pushed");
    }
    levels
}

fn write_sealed_index(path: &Path, input: SealedIndexInput) -> io::Result<IndexDirectory> {
    let tmp = path.with_extension("hlidx.tmp");
    let file = File::create(&tmp)?;
    let mut out = BufWriter::new(file);

    let mut header = [0u8; HLIDX_HEADER_LEN];
    header[0..8].copy_from_slice(HLIDX_MAGIC_V2);
    header[8..12].copy_from_slice(&HLIDX_VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&1u32.to_le_bytes());
    header[16..20].copy_from_slice(&input.l0_span.to_le_bytes());
    header[20..24].copy_from_slice(&input.l1_span.to_le_bytes());
    header[24..28].copy_from_slice(&input.fanout.to_le_bytes());
    out.write_all(&header)?;
    let mut cursor = HLIDX_HEADER_LEN as u64;

    let mut series_dirs = Vec::with_capacity(input.series.len());
    let mut total_samples = 0u64;
    let mut global_min: Option<i64> = None;
    let mut global_max: Option<i64> = None;

    for s in input.series {
        total_samples = total_samples.saturating_add(s.total_samples);
        if let Some(lo) = s.t_min_ns {
            global_min = Some(global_min.map_or(lo, |p| p.min(lo)));
        }
        if let Some(hi) = s.t_max_ns {
            global_max = Some(global_max.map_or(hi, |p| p.max(hi)));
        }

        let frames_offset = cursor;
        for f in &s.frames {
            out.write_all(&f.to_le_bytes())?;
        }
        cursor += s.frames.len() as u64 * FrameEntry::BYTE_LEN as u64;

        let l0_offset = cursor;
        for n in &s.l0 {
            out.write_all(&n.to_le_bytes())?;
        }
        cursor += s.l0.len() as u64 * L0Node::BYTE_LEN as u64;

        let mut level_ranges = Vec::new();
        let mut root: Option<SummaryRootDto> = None;
        if !s.l1.is_empty() {
            let l1_offset = cursor;
            for n in &s.l1 {
                out.write_all(&n.to_le_bytes())?;
            }
            cursor += s.l1.len() as u64 * SummaryNode::BYTE_LEN as u64;
            level_ranges.push(LevelRange {
                offset: l1_offset,
                count: s.l1.len() as u64,
                span: u64::from(input.l1_span),
            });

            let upper = build_upper_levels(&s.l1, input.fanout as usize);
            let mut span = u64::from(input.l1_span);
            for lvl in &upper {
                span = span.saturating_mul(u64::from(input.fanout));
                let offset = cursor;
                for n in lvl {
                    out.write_all(&n.to_le_bytes())?;
                }
                cursor += lvl.len() as u64 * SummaryNode::BYTE_LEN as u64;
                level_ranges.push(LevelRange {
                    offset,
                    count: lvl.len() as u64,
                    span,
                });
            }
            let root_node = upper
                .last()
                .and_then(|l| l.first())
                .or_else(|| s.l1.first())
                .copied();
            root = root_node.map(SummaryRootDto::from);
        }

        series_dirs.push(SeriesIndexDir {
            meta: s.meta,
            total_samples: s.total_samples,
            t_min_ns: s.t_min_ns,
            t_max_ns: s.t_max_ns,
            root,
            frames_offset,
            frames_count: s.frames.len() as u64,
            l0_offset,
            l0_count: s.l0.len() as u64,
            levels: level_ranges,
        });
    }

    let dir = IndexDirectory {
        l0_span: input.l0_span,
        l1_span: input.l1_span,
        fanout: input.fanout,
        hlrec_bytes: input.hlrec_bytes,
        total_samples,
        t_min_ns: global_min,
        t_max_ns: global_max,
        session_meta: input.session_meta,
        checkpoint: input.checkpoint,
        series: series_dirs,
        events: input.events,
    };

    let dir_bytes = serde_json::to_vec(&dir).map_err(io::Error::other)?;
    let dir_offset = cursor;
    out.write_all(&dir_bytes)?;

    let mut footer = [0u8; HLIDX_FOOTER_LEN];
    footer[0..8].copy_from_slice(&dir_offset.to_le_bytes());
    footer[8..16].copy_from_slice(&(dir_bytes.len() as u64).to_le_bytes());
    footer[16..24].copy_from_slice(HLIDX_FOOTER_MAGIC);
    out.write_all(&footer)?;
    out.flush()?;
    out.get_ref().sync_data()?;
    drop(out);

    fs::rename(&tmp, path)?;
    Ok(dir)
}
