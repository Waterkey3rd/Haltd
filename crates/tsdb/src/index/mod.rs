//! Two-level `.hlidx` segment index format (`HLIDX\x002\n`), directory reader, and positional I/O.

mod rebuild;
mod writer;

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::record::{Checkpoint, SessionMeta};
use crate::summary::SummaryNode;
use crate::{Event, SeriesMeta};

pub use rebuild::rebuild_index_from_hlrec;
pub use writer::LiveIndexWriter;

pub const HLIDX_MAGIC_V2: &[u8; 8] = b"HLIDX\x002\n";
pub const HLIDX_FOOTER_MAGIC: &[u8; 8] = b"IDX2END\n";
pub const HLIDX_VERSION: u32 = 2;
pub const HLIDX_HEADER_LEN: usize = 32;
pub const HLIDX_FOOTER_LEN: usize = 24;

pub const DEFAULT_L0_SPAN: u32 = 64;
pub const DEFAULT_L1_SPAN: u32 = 1024;
pub const DEFAULT_FANOUT: u32 = 16;

/// Cross-platform positional read without `mmap` (keeps Windows deletion/rotation lock-free).
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut slice = buf;
        let mut pos = offset;
        while !slice.is_empty() {
            let n = file.seek_read(slice, pos)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in positional read",
                ));
            }
            pos += n as u64;
            slice = &mut slice[n..];
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        use std::io::{Read, Seek};
        let mut cloned = file.try_clone()?;
        cloned.seek(io::SeekFrom::Start(offset))?;
        cloned.read_exact(buf)
    }
}

/// 32-byte per-frame directory entry inside `.hlidx` allowing 1-syscall `.hlrec` frame loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameEntry {
    pub first_index: u64,
    pub t_first_ns: i64,
    pub file_offset: u64,
    pub sample_count: u32,
    pub frame_bytes: u32,
}

impl FrameEntry {
    pub const BYTE_LEN: usize = 32;

    pub fn to_le_bytes(self) -> [u8; Self::BYTE_LEN] {
        let mut out = [0u8; Self::BYTE_LEN];
        out[0..8].copy_from_slice(&self.first_index.to_le_bytes());
        out[8..16].copy_from_slice(&self.t_first_ns.to_le_bytes());
        out[16..24].copy_from_slice(&self.file_offset.to_le_bytes());
        out[24..28].copy_from_slice(&self.sample_count.to_le_bytes());
        out[28..32].copy_from_slice(&self.frame_bytes.to_le_bytes());
        out
    }

    pub fn from_le_bytes(b: [u8; Self::BYTE_LEN]) -> Self {
        let r8 = |o: usize| {
            [
                b[o],
                b[o + 1],
                b[o + 2],
                b[o + 3],
                b[o + 4],
                b[o + 5],
                b[o + 6],
                b[o + 7],
            ]
        };
        let r4 = |o: usize| [b[o], b[o + 1], b[o + 2], b[o + 3]];
        Self {
            first_index: u64::from_le_bytes(r8(0)),
            t_first_ns: i64::from_le_bytes(r8(8)),
            file_offset: u64::from_le_bytes(r8(16)),
            sample_count: u32::from_le_bytes(r4(24)),
            frame_bytes: u32::from_le_bytes(r4(28)),
        }
    }
}

/// Byte slice of one pyramid level (`L1`, `L2`, ...) inside a sealed `.hlidx`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelRange {
    pub offset: u64,
    pub count: u64,
    pub span: u64,
}

/// Serializable representation of a 64-byte root `SummaryNode` stored in directory metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryRootDto {
    pub t_first_ns: i64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub mean: Option<f64>,
    pub m2: f64,
    pub bit_or: u32,
    pub bit_and: u32,
    pub max_abs_dv: f32,
    pub max_dt_us: u32,
    pub count: u32,
    pub flags: u32,
}

impl From<SummaryNode> for SummaryRootDto {
    fn from(n: SummaryNode) -> Self {
        Self {
            t_first_ns: n.t_first_ns,
            min: n.min.is_finite().then_some(n.min),
            max: n.max.is_finite().then_some(n.max),
            mean: n.mean.is_finite().then_some(n.mean),
            m2: if n.m2.is_finite() { n.m2 } else { 0.0 },
            bit_or: n.bit_or,
            bit_and: n.bit_and,
            max_abs_dv: if n.max_abs_dv.is_finite() {
                n.max_abs_dv
            } else {
                0.0
            },
            max_dt_us: n.max_dt_us,
            count: n.count,
            flags: n.flags,
        }
    }
}

impl From<&SummaryRootDto> for SummaryNode {
    fn from(d: &SummaryRootDto) -> Self {
        Self {
            t_first_ns: d.t_first_ns,
            min: d.min.unwrap_or(f64::NAN),
            max: d.max.unwrap_or(f64::NAN),
            mean: d.mean.unwrap_or(f64::NAN),
            m2: d.m2,
            bit_or: d.bit_or,
            bit_and: d.bit_and,
            max_abs_dv: d.max_abs_dv,
            max_dt_us: d.max_dt_us,
            count: d.count,
            flags: d.flags,
        }
    }
}

/// Directory metadata for one series inside a sealed `.hlidx`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesIndexDir {
    pub meta: SeriesMeta,
    pub total_samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub root: Option<SummaryRootDto>,
    pub frames_offset: u64,
    pub frames_count: u64,
    pub l0_offset: u64,
    pub l0_count: u64,
    /// `L1` (index 0), `L2` (index 1), ..., root level.
    pub levels: Vec<LevelRange>,
}

/// Directory block stored just before the 24-byte footer in a sealed `.hlidx`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexDirectory {
    pub l0_span: u32,
    pub l1_span: u32,
    pub fanout: u32,
    pub hlrec_bytes: u64,
    pub total_samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub session_meta: Option<SessionMeta>,
    pub checkpoint: Option<Checkpoint>,
    pub series: Vec<SeriesIndexDir>,
    pub events: Vec<Event>,
}

/// Companion `.hlidx` path next to an `.hlrec` segment (`foo.hlrec` -> `foo.hlidx`).
pub fn hlidx_path_for(hlrec_path: &Path) -> PathBuf {
    hlrec_path.with_extension("hlidx")
}

/// Read only the footer + directory JSON of a sealed `.hlidx` in 2 positional reads.
pub fn read_index_directory(hlidx_path: &Path) -> io::Result<IndexDirectory> {
    let file = File::open(hlidx_path)?;
    read_index_directory_from_file(&file)
}

pub fn read_index_directory_from_file(file: &File) -> io::Result<IndexDirectory> {
    let len = file.metadata()?.len();
    if len < (HLIDX_HEADER_LEN + HLIDX_FOOTER_LEN) as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "hlidx file too short",
        ));
    }
    let mut header = [0u8; HLIDX_HEADER_LEN];
    read_exact_at(file, &mut header, 0)?;
    if &header[0..8] != HLIDX_MAGIC_V2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a sealed HLIDX v2 file",
        ));
    }
    let mut footer = [0u8; HLIDX_FOOTER_LEN];
    read_exact_at(file, &mut footer, len - HLIDX_FOOTER_LEN as u64)?;
    if &footer[16..24] != HLIDX_FOOTER_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "corrupt or unsealed HLIDX footer",
        ));
    }
    let dir_offset = u64::from_le_bytes([
        footer[0], footer[1], footer[2], footer[3], footer[4], footer[5], footer[6], footer[7],
    ]);
    let dir_len = u64::from_le_bytes([
        footer[8], footer[9], footer[10], footer[11], footer[12], footer[13], footer[14],
        footer[15],
    ]);
    if dir_offset
        .checked_add(dir_len)
        .is_none_or(|end| end != len - HLIDX_FOOTER_LEN as u64)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "hlidx directory bounds out of range",
        ));
    }
    let mut dir_bytes = vec![0u8; dir_len as usize];
    read_exact_at(file, &mut dir_bytes, dir_offset)?;
    serde_json::from_slice(&dir_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad hlidx dir: {e}")))
}
