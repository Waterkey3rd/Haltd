//! `HLREC\x003\n` framed segment codec, incremental `blake3` hashing, and atomic manifest I/O.

mod batch;
mod batch_codec;
mod manifest;

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub(crate) use batch::StoredBatch;
use batch::{decode_batch, encode_batch};
use batch_codec::{decode_batch_compressed, encode_batch_compressed};
pub(crate) use manifest::{hash_file, read_manifest, write_manifest_atomic, RunManifest};
pub use manifest::{hash_file as hash_file_blake3, MANIFEST_FILE, MANIFEST_VERSION_V3};

use crate::evidence::{ClockSegment, FaultCard, RawRttChunk, RttChannelDesc};
use crate::plan::ResolvedPlan;
use crate::types::{
    Batch, BoundaryEvent, Revision, RunError, RunMetadata, RunResult, SegmentManifestEntry,
    SourceDesc,
};

pub const HLREC_MAGIC_V3: &[u8; 8] = b"HLREC\x003\n";
pub const HLREC_V3_VERSION: u32 = 3;

/// Frame flag indicating an unknown tag cannot be skipped safely.
pub const RECORD_FLAG_REQUIRED: u8 = 1 << 0;

pub const TAG_RUN_HEADER: u8 = 1;
pub const TAG_SOURCE_DESC: u8 = 2;
pub const TAG_BATCH: u8 = 3;
pub const TAG_BOUNDARY: u8 = 4;
pub const TAG_SEAL: u8 = 5;
// Tag 6 intentionally left unassigned as a reserved unknown-tag compatibility test vector.
pub const TAG_RAW_RTT: u8 = 7;
pub const TAG_CLOCK_SEGMENT: u8 = 8;
pub const TAG_FAULT_CARD: u8 = 9;
pub const TAG_RESOLVED_PLAN: u8 = 10;
pub const TAG_RTT_DESC: u8 = 11;
/// Lossless compressed sample batch (`batch_codec`); written with `RECORD_FLAG_REQUIRED`
/// so readers predating Tag 12 fail fast cleanly while v3 readers decode both Tag 3 and Tag 12.
pub const TAG_BATCH_COMPRESSED: u8 = 12;

pub const SUPPORTED_REQUIRED_FEATURES: u32 = 0;
const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

/// Raw 20-byte header metadata probed read-only without rejecting newer versions/features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SegmentHeaderInfo {
    pub version: u32,
    pub required_features: u32,
    pub optional_features: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SegmentSeal {
    pub seq: u64,
    pub samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub min_revision: Revision,
    pub max_revision: Revision,
    pub content_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredBoundary {
    revision: Revision,
    event: BoundaryEvent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredRttChunk {
    revision: Revision,
    chunk: RawRttChunk,
}

#[derive(Clone, Debug)]
pub(crate) struct DecodedSegment {
    pub metadata: Option<RunMetadata>,
    pub sources: Vec<SourceDesc>,
    pub rtt_channels: Vec<RttChannelDesc>,
    pub batches: Vec<StoredBatch>,
    pub boundaries: Vec<(Revision, BoundaryEvent)>,
    pub rtt_chunks: Vec<(Revision, RawRttChunk)>,
    pub clock_segments: Vec<ClockSegment>,
    pub fault_cards: Vec<FaultCard>,
    pub resolved_plan: Option<ResolvedPlan>,
    pub seal: Option<SegmentSeal>,
    pub file_blake3: String,
    pub dropped_tail_bytes: u64,
    pub optional_features: u32,
    pub skipped_optional_tags: Vec<u8>,
}

pub(crate) struct SegmentWriter {
    pub seq: u64,
    pub file_name: String,
    out: BufWriter<File>,
    hasher: blake3::Hasher,
    pub bytes_written: u64,
    pub samples: u64,
    pub t_min_ns: Option<i64>,
    pub t_max_ns: Option<i64>,
    pub min_revision: Option<Revision>,
    pub max_revision: Revision,
}

impl SegmentWriter {
    pub(crate) fn create(
        dir: &Path,
        seq: u64,
        meta: &RunMetadata,
        sources: &[SourceDesc],
    ) -> RunResult<Self> {
        fs::create_dir_all(dir)?;
        let file_name = format!("seg_{seq:06}.hlrec3");
        let file = File::create(dir.join(&file_name))?;
        let mut writer = Self {
            seq,
            file_name,
            out: BufWriter::new(file),
            hasher: blake3::Hasher::new(),
            bytes_written: 0,
            samples: 0,
            t_min_ns: None,
            t_max_ns: None,
            min_revision: None,
            max_revision: Revision(0),
        };
        let mut header = [0u8; 20];
        header[0..8].copy_from_slice(HLREC_MAGIC_V3);
        header[8..12].copy_from_slice(&HLREC_V3_VERSION.to_le_bytes());
        writer.write_raw(&header)?;
        let meta_bytes =
            serde_json::to_vec(meta).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        writer.write_frame(TAG_RUN_HEADER, RECORD_FLAG_REQUIRED, &meta_bytes)?;
        for src in sources {
            writer.write_source_desc(src)?;
        }
        writer.out.flush()?;
        Ok(writer)
    }

    pub(crate) fn write_source_desc(&mut self, src: &SourceDesc) -> RunResult<()> {
        let payload = serde_json::to_vec(src).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_SOURCE_DESC, RECORD_FLAG_REQUIRED, &payload)
    }

    pub(crate) fn write_rtt_desc(&mut self, desc: &RttChannelDesc) -> RunResult<()> {
        let payload =
            serde_json::to_vec(desc).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_RTT_DESC, RECORD_FLAG_REQUIRED, &payload)
    }

    pub(crate) fn write_raw_rtt(
        &mut self,
        revision: Revision,
        chunk: &RawRttChunk,
    ) -> RunResult<()> {
        let stored = StoredRttChunk {
            revision,
            chunk: chunk.clone(),
        };
        let payload =
            serde_json::to_vec(&stored).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_RAW_RTT, RECORD_FLAG_REQUIRED, &payload)?;
        self.t_min_ns = Some(
            self.t_min_ns
                .map_or(chunk.host_capture_ns, |p| p.min(chunk.host_capture_ns)),
        );
        self.t_max_ns = Some(
            self.t_max_ns
                .map_or(chunk.host_capture_ns, |p| p.max(chunk.host_capture_ns)),
        );
        self.note_revision(revision);
        Ok(())
    }

    pub(crate) fn write_clock_segment(&mut self, segment: &ClockSegment) -> RunResult<()> {
        let payload =
            serde_json::to_vec(segment).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_CLOCK_SEGMENT, RECORD_FLAG_REQUIRED, &payload)
    }

    pub(crate) fn write_fault_card(&mut self, card: &FaultCard) -> RunResult<()> {
        let payload =
            serde_json::to_vec(card).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_FAULT_CARD, RECORD_FLAG_REQUIRED, &payload)?;
        self.t_min_ns = Some(
            self.t_min_ns
                .map_or(card.observed_host_ns, |p| p.min(card.observed_host_ns)),
        );
        self.t_max_ns = Some(
            self.t_max_ns
                .map_or(card.observed_host_ns, |p| p.max(card.observed_host_ns)),
        );
        Ok(())
    }

    pub(crate) fn write_resolved_plan(&mut self, plan: &ResolvedPlan) -> RunResult<()> {
        let payload =
            serde_json::to_vec(plan).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_RESOLVED_PLAN, 0, &payload)
    }

    pub(crate) fn write_batch(&mut self, revision: Revision, batch: &Batch) -> RunResult<()> {
        let raw_len = 20usize.saturating_add(batch.samples.len().saturating_mul(34));
        if batch.samples.len() >= 2 {
            let compressed = encode_batch_compressed(revision, batch);
            if compressed.len() < raw_len {
                self.write_frame(TAG_BATCH_COMPRESSED, RECORD_FLAG_REQUIRED, &compressed)?;
            } else {
                let payload = encode_batch(revision, batch);
                self.write_frame(TAG_BATCH, RECORD_FLAG_REQUIRED, &payload)?;
            }
        } else {
            let payload = encode_batch(revision, batch);
            self.write_frame(TAG_BATCH, RECORD_FLAG_REQUIRED, &payload)?;
        }
        for sample in &batch.samples {
            self.t_min_ns = Some(
                self.t_min_ns
                    .map_or(sample.host_capture_ns, |p| p.min(sample.host_capture_ns)),
            );
            self.t_max_ns = Some(
                self.t_max_ns
                    .map_or(sample.host_capture_ns, |p| p.max(sample.host_capture_ns)),
            );
        }
        self.samples = self.samples.saturating_add(batch.samples.len() as u64);
        self.note_revision(revision);
        Ok(())
    }

    pub(crate) fn write_boundary(
        &mut self,
        revision: Revision,
        event: &BoundaryEvent,
    ) -> RunResult<()> {
        let stored = StoredBoundary {
            revision,
            event: event.clone(),
        };
        let payload =
            serde_json::to_vec(&stored).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_BOUNDARY, RECORD_FLAG_REQUIRED, &payload)?;
        self.t_min_ns = Some(
            self.t_min_ns
                .map_or(event.host_time_ns, |p| p.min(event.host_time_ns)),
        );
        self.t_max_ns = Some(
            self.t_max_ns
                .map_or(event.host_time_ns, |p| p.max(event.host_time_ns)),
        );
        self.note_revision(revision);
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> RunResult<()> {
        self.out.flush()?;
        Ok(())
    }

    pub(crate) fn snapshot_entry(&self) -> SegmentManifestEntry {
        SegmentManifestEntry {
            seq: self.seq,
            file: self.file_name.clone(),
            bytes: self.bytes_written,
            blake3_hex: self.hasher.finalize().to_hex().to_string(),
            samples: self.samples,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            min_revision: self.min_revision.unwrap_or(Revision(0)),
            max_revision: self.max_revision,
            sealed: false,
        }
    }

    pub(crate) fn seal(mut self) -> RunResult<SegmentManifestEntry> {
        let seal = SegmentSeal {
            seq: self.seq,
            samples: self.samples,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            min_revision: self.min_revision.unwrap_or(Revision(0)),
            max_revision: self.max_revision,
            content_blake3: self.hasher.finalize().to_hex().to_string(),
        };
        let payload =
            serde_json::to_vec(&seal).map_err(|e| RunError::CorruptFrame(e.to_string()))?;
        self.write_frame(TAG_SEAL, RECORD_FLAG_REQUIRED, &payload)?;
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        Ok(SegmentManifestEntry {
            seq: self.seq,
            file: self.file_name,
            bytes: self.bytes_written,
            blake3_hex: self.hasher.finalize().to_hex().to_string(),
            samples: self.samples,
            t_min_ns: self.t_min_ns,
            t_max_ns: self.t_max_ns,
            min_revision: seal.min_revision,
            max_revision: seal.max_revision,
            sealed: true,
        })
    }

    fn note_revision(&mut self, rev: Revision) {
        if self.min_revision.is_none() {
            self.min_revision = Some(rev);
        }
        if rev > self.max_revision {
            self.max_revision = rev;
        }
    }

    fn write_raw(&mut self, bytes: &[u8]) -> RunResult<()> {
        self.out.write_all(bytes)?;
        self.hasher.update(bytes);
        self.bytes_written = self.bytes_written.saturating_add(bytes.len() as u64);
        Ok(())
    }

    fn write_frame(&mut self, tag: u8, flags: u8, payload: &[u8]) -> RunResult<()> {
        let len = u32::try_from(payload.len())
            .map_err(|_| RunError::CorruptFrame("frame length exceeds u32".into()))?;
        let mut hdr = [0u8; 6];
        hdr[0] = tag;
        hdr[1] = flags;
        hdr[2..6].copy_from_slice(&len.to_le_bytes());
        self.write_raw(&hdr)?;
        self.write_raw(payload)
    }
}

/// Read-only probe of the 20-byte segment header without enforcing version or feature gates.
pub(crate) fn probe_segment_header(path: &Path) -> RunResult<SegmentHeaderInfo> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 20];
    file.read_exact(&mut header)
        .map_err(|_| RunError::InvalidMagic)?;
    if &header[0..8] != HLREC_MAGIC_V3 {
        return Err(RunError::InvalidMagic);
    }
    Ok(SegmentHeaderInfo {
        version: u32::from_le_bytes([header[8], header[9], header[10], header[11]]),
        required_features: u32::from_le_bytes([header[12], header[13], header[14], header[15]]),
        optional_features: u32::from_le_bytes([header[16], header[17], header[18], header[19]]),
    })
}

pub(crate) fn read_segment(path: &Path) -> RunResult<DecodedSegment> {
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut header = [0u8; 20];
    reader
        .read_exact(&mut header)
        .map_err(|_| RunError::InvalidMagic)?;
    if &header[0..8] != HLREC_MAGIC_V3 {
        return Err(RunError::InvalidMagic);
    }
    let version = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    if version != HLREC_V3_VERSION {
        return Err(RunError::UnknownVersion(version));
    }
    let req_features = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    let unknown_req = req_features & !SUPPORTED_REQUIRED_FEATURES;
    if unknown_req != 0 {
        return Err(RunError::UnsupportedRequiredFeatures(unknown_req));
    }
    let optional_features = u32::from_le_bytes([header[16], header[17], header[18], header[19]]);

    let mut hasher = blake3::Hasher::new();
    hasher.update(&header);
    let mut offset = 20u64;
    let mut decoded = DecodedSegment {
        metadata: None,
        sources: Vec::new(),
        rtt_channels: Vec::new(),
        batches: Vec::new(),
        boundaries: Vec::new(),
        rtt_chunks: Vec::new(),
        clock_segments: Vec::new(),
        fault_cards: Vec::new(),
        resolved_plan: None,
        seal: None,
        file_blake3: String::new(),
        dropped_tail_bytes: 0,
        optional_features,
        skipped_optional_tags: Vec::new(),
    };

    loop {
        let mut hdr = [0u8; 6];
        match read_header_or_eof(&mut reader, &mut hdr)? {
            HeaderRead::Eof => break,
            HeaderRead::Truncated => {
                decoded.dropped_tail_bytes = file_len.saturating_sub(offset);
                break;
            }
            HeaderRead::Ok => {}
        }
        let tag = hdr[0];
        let flags = hdr[1];
        let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
        if len > MAX_FRAME_LEN || u64::from(len as u32) > file_len.saturating_sub(offset + 6) {
            decoded.dropped_tail_bytes = file_len.saturating_sub(offset);
            break;
        }
        let mut payload = vec![0u8; len];
        if reader.read_exact(&mut payload).is_err() {
            decoded.dropped_tail_bytes = file_len.saturating_sub(offset);
            break;
        }
        let pre_seal_hash = (tag == TAG_SEAL).then(|| hasher.finalize().to_hex().to_string());
        hasher.update(&hdr);
        hasher.update(&payload);
        offset += 6 + len as u64;
        decode_frame(tag, flags, &payload, pre_seal_hash, &mut decoded)?;
    }
    decoded.file_blake3 = hasher.finalize().to_hex().to_string();
    Ok(decoded)
}

enum HeaderRead {
    Ok,
    Eof,
    Truncated,
}

fn read_header_or_eof(reader: &mut impl Read, hdr: &mut [u8; 6]) -> io::Result<HeaderRead> {
    let mut filled = 0;
    while filled < hdr.len() {
        match reader.read(&mut hdr[filled..]) {
            Ok(0) => {
                return Ok(if filled == 0 {
                    HeaderRead::Eof
                } else {
                    HeaderRead::Truncated
                });
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(HeaderRead::Ok)
}

fn decode_frame(
    tag: u8,
    flags: u8,
    payload: &[u8],
    pre_seal_hash: Option<String>,
    decoded: &mut DecodedSegment,
) -> RunResult<()> {
    match tag {
        TAG_RUN_HEADER => {
            decoded.metadata = Some(
                serde_json::from_slice(payload)
                    .map_err(|e| RunError::CorruptFrame(e.to_string()))?,
            );
        }
        TAG_SOURCE_DESC => {
            decoded.sources.push(
                serde_json::from_slice(payload)
                    .map_err(|e| RunError::CorruptFrame(e.to_string()))?,
            );
        }
        TAG_BATCH => decoded.batches.push(decode_batch(payload)?),
        TAG_BATCH_COMPRESSED => decoded.batches.push(decode_batch_compressed(payload)?),
        TAG_BOUNDARY => {
            let stored: StoredBoundary = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            decoded.boundaries.push((stored.revision, stored.event));
        }
        TAG_SEAL => {
            let seal: SegmentSeal = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            if let Some(actual) = pre_seal_hash {
                if actual != seal.content_blake3 {
                    return Err(RunError::DigestMismatch {
                        segment: seal.seq,
                        expected: seal.content_blake3,
                        actual,
                    });
                }
            }
            decoded.seal = Some(seal);
        }
        TAG_RAW_RTT => {
            let stored: StoredRttChunk = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            decoded.rtt_chunks.push((stored.revision, stored.chunk));
        }
        TAG_CLOCK_SEGMENT => {
            let segment: ClockSegment = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            decoded.clock_segments.push(segment);
        }
        TAG_FAULT_CARD => {
            let card: FaultCard = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            decoded.fault_cards.push(card);
        }
        TAG_RESOLVED_PLAN => {
            let plan: ResolvedPlan = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            decoded.resolved_plan = Some(plan);
        }
        TAG_RTT_DESC => {
            let desc: RttChannelDesc = serde_json::from_slice(payload)
                .map_err(|e| RunError::CorruptFrame(e.to_string()))?;
            decoded.rtt_channels.push(desc);
        }
        other => {
            if flags & RECORD_FLAG_REQUIRED != 0 {
                return Err(RunError::UnsupportedRequiredFeatures(u32::from(other)));
            }
            // Optional unknown frame: skip cleanly by length and record tag for auditability.
            if !decoded.skipped_optional_tags.contains(&other) {
                decoded.skipped_optional_tags.push(other);
            }
        }
    }
    Ok(())
}
