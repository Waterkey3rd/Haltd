//! Atomic `run_manifest.json` persistence and file-level `blake3` hashing.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::evidence::{ClockSegment, FaultCard, MissingResource, RttChannelSummary};
use crate::types::{
    RunCompleteness, RunError, RunMetadata, RunResult, SegmentManifestEntry, SourceSummary,
    WindowCoverage,
};

pub const MANIFEST_VERSION_V3: u32 = 3;
pub const MANIFEST_FILE: &str = "run_manifest.json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunManifest {
    pub format_version: u32,
    pub sealed_marker: bool,
    pub metadata: RunMetadata,
    pub completeness: RunCompleteness,
    pub planned_window_ns: Option<(i64, i64)>,
    pub sources: Vec<SourceSummary>,
    pub segments: Vec<SegmentManifestEntry>,
    pub pinned_windows: Vec<WindowCoverage>,
    #[serde(default)]
    pub rtt_channels: Vec<RttChannelSummary>,
    #[serde(default)]
    pub clock_segments: Vec<ClockSegment>,
    #[serde(default)]
    pub fault_cards: Vec<FaultCard>,
    #[serde(default)]
    pub missing_resources: Vec<MissingResource>,
}

pub(crate) fn write_manifest_atomic(dir: &Path, manifest: &RunManifest) -> RunResult<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(MANIFEST_FILE);
    let tmp = dir.join("run_manifest.json.tmp");
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| RunError::CorruptManifest(e.to_string()))?;
    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_data()?;
    fs::rename(tmp, target)?;
    Ok(())
}

pub(crate) fn read_manifest(dir: &Path) -> RunResult<RunManifest> {
    let text = fs::read_to_string(dir.join(MANIFEST_FILE))?;
    let manifest: RunManifest =
        serde_json::from_str(&text).map_err(|e| RunError::CorruptManifest(e.to_string()))?;
    if manifest.format_version != MANIFEST_VERSION_V3 {
        return Err(RunError::UnknownVersion(manifest.format_version));
    }
    Ok(manifest)
}

pub(crate) fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}
