use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use haltd_run::{Batch, SamplePoint, SampleValue, SourceDesc, SourceId, TimeQuality};

pub const MS: i64 = 1_000_000;
static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let id = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("haltd-p004-{}-{label}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn desc(id: u32, name: &str, unit: Option<&str>, tq: TimeQuality) -> SourceDesc {
    SourceDesc {
        id: SourceId(id),
        name: name.to_owned(),
        unit: unit.map(str::to_owned),
        schema_rev: 1,
        time_quality: tq,
    }
}

pub fn pt(seq: u64, t_ns: i64, value: SampleValue) -> SamplePoint {
    SamplePoint {
        source_seq: seq,
        host_capture_ns: t_ns,
        raw_tick: None,
        value,
    }
}

pub fn batch(id: u32, samples: Vec<SamplePoint>) -> Batch {
    Batch {
        source_id: SourceId(id),
        schema_rev: 1,
        samples,
    }
}

#[allow(dead_code)] // Used by format_and_align; Cargo compiles each test crate separately.
pub fn hash_bytes(path: &Path) -> String {
    blake3::hash(&fs::read(path).unwrap()).to_hex().to_string()
}
