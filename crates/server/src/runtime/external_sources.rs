//! Probe-free external data sources (`source` vs `derived`), raw external byte channels,
//! and bounded live derived overlays (`Span`, `Table`, `DiagnosticCard`).
//!
//! Architectural invariant:
//! - `SourceRole::Source` (simulators, CAN boxes, UART, HIL injectors) projects to `Tsdb`
//!   for real-time oscilloscope/FFT AND fans out losslessly to an active live `RunEngine`
//!   (preserving `source_seq`, `TimeQuality`, and `Missing`/`Invalid`).
//! - `SourceRole::Derived` (live operators) projects ONLY to `Tsdb` and the bounded live
//!   overlay store. `LiveRunIngestor` skips every series owned by this registry so derived
//!   calculations NEVER pollute immutable `HLREC v3` raw evidence segments.

mod bytes;
mod rate;
use rate::{charge_pair, RateBudget};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use crate::plugins::PluginTokenGrant;
use haltd_operator::DerivedOutput;
use haltd_run::{SamplePoint, SampleValue, SourceDesc, SourceId, TimeQuality};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tsdb::Tsdb;

pub use super::derived_overlays::LiveDerivedOverlay;
use super::derived_overlays::LiveOverlayStore;
use super::runs::RunService;

pub const MAX_EXTERNAL_SERIES: usize = 256;
pub const MAX_EXTERNAL_BYTE_CHANNELS: usize = 32;
pub const MAX_SERIES_PER_OWNER: usize = 64;
pub const MAX_BYTE_CHANNELS_PER_OWNER: usize = 8;
pub const MAX_SAMPLES_PER_PUSH: usize = 8192;
pub const MAX_BYTES_PER_PUSH: usize = 65_536;
pub const EXTERNAL_BYTE_CHANNEL_BASE: u32 = 100;

const MAX_BYTE_CHUNKS_PER_CHANNEL: usize = 512;
const OWNER_MAX_SAMPLES_PER_SEC: usize = 2_000_000;
const OWNER_MAX_BYTES_PER_SEC: usize = 32 * 1024 * 1024;
const ANONYMOUS_OWNER_KEY: &str = "_anonymous";

/// Distinguishes raw external inputs from derived live-operator tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceRole {
    /// Raw external data source (simulator, CAN, UART); eligible for raw Run persistence.
    #[default]
    Source,
    /// Computed live operator output; display-only in hot ring, never persisted as raw Run evidence.
    Derived,
}

impl SourceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Derived => "derived",
        }
    }

    pub fn mode_label(self) -> &'static str {
        match self {
            Self::Source => "external",
            Self::Derived => "derived",
        }
    }
}

/// Registration parameters for a probe-free scalar series.
#[derive(Clone, Debug)]
pub struct RegisterSeriesSpec {
    pub name: String,
    pub role: SourceRole,
    /// Optional logical grouping prefix (e.g. `can0`, `sim`, `board2`).
    /// Grouping/namespace metadata only — never implies cross-device hardware clock sync.
    pub source_group: Option<String>,
    pub group: Option<String>,
    pub color: Option<String>,
    pub unit: Option<String>,
    pub time_quality: TimeQuality,
    pub owner_id: Option<String>,
}

/// Registered scalar series metadata.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSeriesInfo {
    pub series_id: u32,
    pub name: String,
    pub role: SourceRole,
    pub source_group: Option<String>,
    pub unit: Option<String>,
    pub time_quality: TimeQuality,
    pub owner_id: Option<String>,
    pub next_seq: u64,
    pub pushed_samples: u64,
}

/// Registration parameters for a probe-free raw byte channel (CAN/UART/custom stream).
#[derive(Clone, Debug)]
pub struct RegisterByteChannelSpec {
    pub channel: Option<u32>,
    pub name: String,
    pub role: SourceRole,
    pub source_group: Option<String>,
    pub time_quality: TimeQuality,
    pub owner_id: Option<String>,
}

/// Registered external byte channel summary.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalByteChannelInfo {
    pub channel: u32,
    pub name: String,
    pub role: SourceRole,
    pub source_group: Option<String>,
    pub time_quality: TimeQuality,
    pub owner_id: Option<String>,
    pub total_bytes: u64,
    pub chunks_received: u64,
    pub dropped_chunks: u64,
}

/// One timestamped raw byte chunk held in a bounded channel ring.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredByteChunk {
    pub channel: u32,
    pub byte_offset: u64,
    pub host_capture_ns: i64,
    pub clock_epoch: u64,
    pub time_quality: TimeQuality,
    pub read_boundary: bool,
    pub bytes: Vec<u8>,
}

struct ByteChannelState {
    generation: u64,
    budget: RateBudget,
    info: ExternalByteChannelInfo,
    chunks: VecDeque<StoredByteChunk>,
}

/// Outcome of one scalar push call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSamplesResult {
    pub series_id: u32,
    pub accepted: usize,
    pub run_persisted: bool,
}

/// Outcome of one raw byte push call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushBytesResult {
    pub channel: u32,
    pub byte_offset: u64,
    pub bytes_accepted: usize,
    pub run_persisted: bool,
}

struct ScalarState {
    budget: RateBudget,
    info: ExternalSeriesInfo,
    // Keep the unprojected tail for operators. The TSDB ring normalizes time and NaNs.
    tail: VecDeque<SamplePoint>,
}

const MAX_SOURCE_TAIL: usize = 8192;

/// Registry owning probe-free external series, raw byte streams, and live derived overlays.
pub struct ExternalSourceRegistry {
    series: RwLock<BTreeMap<u32, ScalarState>>,
    series_revision: AtomicU64,
    byte_channels: Mutex<BTreeMap<u32, ByteChannelState>>,
    next_byte_channel: AtomicU32,
    next_byte_generation: AtomicU64,
    owner_sample_budgets: Mutex<BTreeMap<String, RateBudget>>,
    owner_byte_budgets: Mutex<BTreeMap<String, RateBudget>>,
    overlays: LiveOverlayStore,
}

impl Default for ExternalSourceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalSourceRegistry {
    pub fn new() -> Self {
        Self {
            series: RwLock::new(BTreeMap::new()),
            series_revision: AtomicU64::new(0),
            byte_channels: Mutex::new(BTreeMap::new()),
            next_byte_channel: AtomicU32::new(EXTERNAL_BYTE_CHANNEL_BASE),
            next_byte_generation: AtomicU64::new(1),
            owner_sample_budgets: Mutex::new(BTreeMap::new()),
            owner_byte_budgets: Mutex::new(BTreeMap::new()),
            overlays: LiveOverlayStore::new(),
        }
    }

    pub(super) fn owner_key(owner_id: Option<&str>) -> &str {
        owner_id.unwrap_or(ANONYMOUS_OWNER_KEY)
    }

    pub fn series_revision(&self) -> u64 {
        self.series_revision.load(Ordering::Acquire)
    }

    pub(crate) fn check_series_owner(
        &self,
        id: u32,
        grant: &PluginTokenGrant,
    ) -> Result<(), String> {
        let series = self.series.read().unwrap_or_else(|e| e.into_inner());
        let info = &series.get(&id).ok_or("unknown external series")?.info;
        grant.check_owner(info.owner_id.as_deref(), info.role)
    }

    pub(crate) fn uses_host_time(&self, id: u32) -> bool {
        self.series
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .is_some_and(|s| s.info.time_quality == TimeQuality::HostCaptureOnly)
    }

    pub fn series_role(&self, series_id: u32) -> Option<SourceRole> {
        self.series
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&series_id)
            .map(|s| s.info.role)
    }

    pub fn series_id_by_name(&self, canonical_name: &str) -> Option<u32> {
        self.series
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .find(|s| s.info.name == canonical_name)
            .map(|s| s.info.series_id)
    }

    /// Format canonical display/lookup name with optional `sourceGroup` prefix.
    pub fn canonical_name(name: &str, source_group: Option<&str>) -> String {
        let clean = name.trim();
        match source_group.map(str::trim).filter(|g| !g.is_empty()) {
            Some(group) if !clean.starts_with(&format!("{group}.")) => format!("{group}.{clean}"),
            _ => clean.to_owned(),
        }
    }

    /// Register or reuse an external scalar series in `tsdb`.
    pub fn register_series(
        &self,
        tsdb: &Tsdb,
        spec: RegisterSeriesSpec,
    ) -> Result<ExternalSeriesInfo, String> {
        let canonical = Self::canonical_name(&spec.name, spec.source_group.as_deref());
        if canonical.is_empty() {
            return Err("series name must be non-empty".to_owned());
        }
        let mut series_map = self.series.write().unwrap_or_else(|e| e.into_inner());
        if let Some(info) = series_map
            .values()
            .map(|s| &s.info)
            .find(|s| s.name == canonical)
        {
            if info.owner_id != spec.owner_id || info.role != spec.role {
                return Err("series owner or role mismatch".into());
            }
            return Ok(info.clone());
        }
        if series_map.len() >= MAX_EXTERNAL_SERIES {
            return Err(format!(
                "external series limit ({MAX_EXTERNAL_SERIES}) exceeded"
            ));
        }
        let owner_count = series_map
            .values()
            .filter(|s| s.info.owner_id == spec.owner_id)
            .count();
        if owner_count >= MAX_SERIES_PER_OWNER {
            return Err(format!(
                "per-owner external series limit ({MAX_SERIES_PER_OWNER}) exceeded"
            ));
        }
        let ui_group = spec.group.or_else(|| {
            spec.source_group
                .as_deref()
                .map(|g| format!("{}:{g}", spec.role.mode_label()))
        });
        let origin = match spec.role {
            SourceRole::Source => tsdb::SeriesOrigin::ExternalSource,
            SourceRole::Derived => tsdb::SeriesOrigin::Derived,
        };
        let created =
            tsdb.create_series_with_origin(canonical.clone(), ui_group, spec.color, origin);
        let id = created.id();
        let info = ExternalSeriesInfo {
            series_id: id,
            name: canonical,
            role: spec.role,
            source_group: spec.source_group,
            unit: spec.unit,
            time_quality: spec.time_quality,
            owner_id: spec.owner_id,
            next_seq: 1,
            pushed_samples: 0,
        };
        series_map.insert(
            id,
            ScalarState {
                budget: RateBudget::new(1_000_000),
                info: info.clone(),
                tail: VecDeque::new(),
            },
        );
        self.series_revision.fetch_add(1, Ordering::Release);
        Ok(info)
    }

    /// Cursor counts accepted samples, independently of source sequence jumps.
    pub(crate) fn read_scalar_tail(
        &self,
        id: u32,
        cursor: &mut u64,
        limit: usize,
    ) -> Option<(ExternalSeriesInfo, Vec<SamplePoint>, u64)> {
        let guard = self.series.read().unwrap_or_else(|e| e.into_inner());
        let state = guard.get(&id)?;
        let first = state.info.pushed_samples - state.tail.len() as u64;
        let dropped = first.saturating_sub(*cursor);
        let skip = cursor.saturating_sub(first) as usize;
        let points: Vec<_> = state.tail.iter().skip(skip).take(limit).copied().collect();
        *cursor = (*cursor).max(first).saturating_add(points.len() as u64);
        Some((state.info.clone(), points, dropped))
    }

    /// Push scalar samples `(t_ns, SampleValue)` into an existing external series.
    ///
    /// Projects finite values to `Tsdb` for real-time plotting/FFT. When `role == Source`
    /// and `runs` has an active live-ingest Run, fans out the raw batch losslessly to
    /// `RunEngine`; `Derived` tracks NEVER enter raw `HLREC v3` segments.
    pub fn push_samples(
        &self,
        tsdb: &Tsdb,
        runs: &RunService,
        series_id: u32,
        points: &[(i64, SampleValue)],
        explicit_seq_start: Option<u64>,
    ) -> Result<PushSamplesResult, String> {
        if points.len() > MAX_SAMPLES_PER_PUSH {
            return Err(format!(
                "push batch of {} samples exceeds limit ({MAX_SAMPLES_PER_PUSH})",
                points.len()
            ));
        }
        let (role, name, unit, time_quality, run_points) = {
            let mut guard = self.series.write().unwrap_or_else(|e| e.into_inner());
            let ScalarState { info, tail, budget } = guard
                .get_mut(&series_id)
                .ok_or_else(|| format!("unknown external series {series_id}"))?;
            let start = match explicit_seq_start {
                Some(seq) if seq >= info.next_seq => seq,
                Some(seq) => {
                    return Err(format!(
                        "non-monotonic sourceSeq {seq} for series {series_id} (expected >= {})",
                        info.next_seq
                    ));
                }
                None => info.next_seq,
            };
            let next_seq = start
                .checked_add(points.len() as u64)
                .ok_or("source sequence overflow")?;
            let mut owner_budgets = self
                .owner_sample_budgets
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let owner_budget = owner_budgets
                .entry(Self::owner_key(info.owner_id.as_deref()).to_owned())
                .or_insert_with(|| RateBudget::new(OWNER_MAX_SAMPLES_PER_SEC));
            charge_pair(budget, owner_budget, points.len())?;
            info.next_seq = next_seq;
            let run_points: Vec<SamplePoint> = points
                .iter()
                .enumerate()
                .map(|(i, &(t_ns, value))| SamplePoint {
                    source_seq: start.saturating_add(i as u64),
                    host_capture_ns: t_ns,
                    raw_tick: None,
                    value,
                })
                .collect();
            let evict = (tail.len() + run_points.len()).saturating_sub(MAX_SOURCE_TAIL);
            tail.drain(..evict);
            tail.extend(run_points.iter().copied());
            info.pushed_samples = info.pushed_samples.saturating_add(points.len() as u64);
            (
                info.role,
                info.name.clone(),
                info.unit.clone(),
                info.time_quality,
                run_points,
            )
        };

        let Some(series) = tsdb.get(series_id) else {
            return Err(format!("external series {series_id} missing from tsdb"));
        };
        if !points.is_empty() {
            series.push_all(points.iter().map(|&(t, val)| {
                let v = match val {
                    SampleValue::Value(x) => x,
                    SampleValue::Missing | SampleValue::Invalid => f64::NAN,
                };
                (t, v)
            }));
        }

        let run_persisted =
            if role == SourceRole::Source && !points.is_empty() && runs.active_has_live_ingest() {
                let desc = SourceDesc {
                    id: SourceId(series_id),
                    name,
                    unit,
                    schema_rev: 1,
                    time_quality,
                };
                runs.append_live_external_batch(&desc, run_points)
            } else {
                false
            };

        Ok(PushSamplesResult {
            series_id,
            accepted: points.len(),
            run_persisted,
        })
    }

    pub fn unregister_series(&self, tsdb: &Tsdb, series_id: u32) -> bool {
        let removed = self
            .series
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&series_id);
        if removed.is_some() {
            tsdb.remove_series(series_id);
            self.series_revision.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Clean up all series, byte channels, and live overlays owned by a stopped/crashed plugin.
    pub fn unregister_by_owner(&self, tsdb: &Tsdb, owner_id: &str) -> (usize, usize) {
        let series_ids: Vec<u32> = self
            .series
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|s| s.info.owner_id.as_deref() == Some(owner_id))
            .map(|s| s.info.series_id)
            .collect();
        let mut removed_series = 0;
        for id in series_ids {
            if self.unregister_series(tsdb, id) {
                removed_series += 1;
            }
        }
        let removed_ch = {
            let mut channels = self.byte_channels.lock().unwrap_or_else(|e| e.into_inner());
            let before = channels.len();
            channels.retain(|_, state| state.info.owner_id.as_deref() != Some(owner_id));
            before - channels.len()
        };
        self.clear_live_overlay(owner_id);
        (removed_series, removed_ch)
    }

    pub fn list_series(&self) -> Vec<ExternalSeriesInfo> {
        self.series
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| s.info.clone())
            .collect()
    }

    /// Format registered external scalar series for `timeline.list` (`SeriesInfo`-compatible).
    pub fn live_series_json(&self, tsdb: &Tsdb) -> Vec<Value> {
        self.list_series()
            .into_iter()
            .map(|info| {
                let meta = tsdb.get(info.series_id).map(|s| s.meta());
                let mode = info.role.mode_label();
                json!({
                    "seriesId": info.series_id,
                    "name": info.name,
                    "root": info.name,
                    "mode": mode,
                    "actualMode": mode,
                    "rateHz": 0,
                    "error": null,
                    "group": meta.as_ref().and_then(|m| m.group.clone()),
                    "color": meta.as_ref().and_then(|m| m.color.clone()),
                    "sourceGroup": info.source_group,
                    "unit": info.unit,
                    "timeQuality": info.time_quality,
                    "ownerId": info.owner_id,
                    "derived": info.role == SourceRole::Derived,
                })
            })
            .collect()
    }

    /// Append live operator derived `Span`/`Table`/`DiagnosticCard` outputs into bounded memory.
    pub fn ingest_live_derived(
        &self,
        operator_id: &str,
        output: &DerivedOutput,
        tentative: bool,
        late_arrivals: u64,
        subscriber_skipped: u64,
    ) -> u64 {
        self.overlays.ingest(
            operator_id,
            output,
            tentative,
            late_arrivals,
            subscriber_skipped,
        )
    }

    pub fn clear_live_overlay(&self, operator_id: &str) {
        self.overlays.clear(operator_id);
    }

    pub fn overlay_revision(&self) -> u64 {
        self.overlays.revision()
    }

    /// Snapshot live derived overlays for WebUI main Timeline & cursor drawer.
    pub fn snapshot_live_overlays(&self, operator_id: Option<&str>) -> Vec<LiveDerivedOverlay> {
        self.overlays.snapshot(operator_id)
    }

    /// Snapshot live derived overlays incrementally (`seq > since_seq`) for streaming log consoles.
    pub fn snapshot_live_overlays_since(
        &self,
        operator_id: Option<&str>,
        since_seq: Option<u64>,
    ) -> Vec<LiveDerivedOverlay> {
        self.overlays.snapshot_since(operator_id, since_seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_owner_quotas_and_rate_budgets_isolate_plugins_across_restarts() {
        let db = Tsdb::default();
        let ext = ExternalSourceRegistry::new();
        let runs = RunService::new();

        // 1. Per-owner series cap rejects the 65th series for owner A while owner B succeeds.
        for i in 0..MAX_SERIES_PER_OWNER {
            ext.register_series(
                &db,
                RegisterSeriesSpec {
                    name: format!("s{i}"),
                    role: SourceRole::Source,
                    source_group: Some("a".into()),
                    group: None,
                    color: None,
                    unit: None,
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("owner.a".into()),
                },
            )
            .unwrap();
        }
        assert!(ext
            .register_series(
                &db,
                RegisterSeriesSpec {
                    name: "overflow".into(),
                    role: SourceRole::Source,
                    source_group: Some("a".into()),
                    group: None,
                    color: None,
                    unit: None,
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("owner.a".into()),
                },
            )
            .is_err());
        let b_info = ext
            .register_series(
                &db,
                RegisterSeriesSpec {
                    name: "ok".into(),
                    role: SourceRole::Source,
                    source_group: Some("b".into()),
                    group: None,
                    color: None,
                    unit: None,
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("owner.b".into()),
                },
            )
            .unwrap();
        ext.unregister_by_owner(&db, "owner.a");

        // 2. Per-owner byte channel cap isolates owner A from owner B.
        for i in 0..MAX_BYTE_CHANNELS_PER_OWNER {
            ext.register_byte_channel(RegisterByteChannelSpec {
                channel: None,
                name: format!("ch{i}"),
                role: SourceRole::Source,
                source_group: Some("a".into()),
                time_quality: TimeQuality::HostCaptureOnly,
                owner_id: Some("owner.a".into()),
            })
            .unwrap();
        }
        assert!(ext
            .register_byte_channel(RegisterByteChannelSpec {
                channel: None,
                name: "ch_overflow".into(),
                role: SourceRole::Source,
                source_group: Some("a".into()),
                time_quality: TimeQuality::HostCaptureOnly,
                owner_id: Some("owner.a".into()),
            })
            .is_err());
        let b_ch = ext
            .register_byte_channel(RegisterByteChannelSpec {
                channel: None,
                name: "b_ch".into(),
                role: SourceRole::Source,
                source_group: Some("b".into()),
                time_quality: TimeQuality::HostCaptureOnly,
                owner_id: Some("owner.b".into()),
            })
            .unwrap();
        assert!(b_ch.channel >= EXTERNAL_BYTE_CHANNEL_BASE);

        // 3. Per-owner byte rate budget persists across channel unregister/re-register
        //    and cannot be bypassed by creating fresh channels, while owner B is unaffected.
        ext.unregister_by_owner(&db, "owner.a");
        let chunk = vec![0x5Au8; MAX_BYTES_PER_PUSH];
        let mut hit_owner_limit = false;
        for round in 0..3 {
            let ch = ext
                .register_byte_channel(RegisterByteChannelSpec {
                    channel: None,
                    name: format!("burst_ch_{round}"),
                    role: SourceRole::Source,
                    source_group: Some("a".into()),
                    time_quality: TimeQuality::HostCaptureOnly,
                    owner_id: Some("owner.a".into()),
                })
                .unwrap();
            // Stream limit is 16 MiB/s (256 * 64 KiB); owner limit is 32 MiB/s across channels.
            for _ in 0..250 {
                if ext
                    .push_bytes(
                        &runs,
                        ch.channel,
                        chunk.clone(),
                        Some(100),
                        0,
                        None,
                        0,
                        true,
                        None,
                    )
                    .is_err()
                {
                    hit_owner_limit = true;
                    break;
                }
            }
            ext.unregister_byte_channel(ch.channel);
            if hit_owner_limit {
                break;
            }
        }
        assert!(
            hit_owner_limit,
            "owner A must hit persistent per-owner rate budget across channel resets"
        );
        // Owner B remains completely unaffected on both scalars and bytes.
        let small = vec![(1_000i64, SampleValue::Value(1.0)); 16];
        assert!(ext
            .push_samples(&db, &runs, b_info.series_id, &small, None)
            .is_ok());
        assert!(ext
            .push_bytes(
                &runs,
                b_ch.channel,
                vec![1, 2, 3, 4],
                Some(100),
                0,
                None,
                0,
                true,
                None,
            )
            .is_ok());
    }
}
