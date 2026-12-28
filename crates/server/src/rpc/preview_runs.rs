//! Preview explicit Run (`preview.run.*`), brokered live plan application
//! (`preview.plan.apply`), and isolated client View (`preview.view.*`) RPCs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use haltd_contracts::SessionStamp;
use haltd_run::{
    Batch, BoundaryEvent, PinId, ResolvedPlan, Revision, RttChannelDesc, RunSummary, SamplePoint,
    SampleValue, SignalOrigin, SourceDesc, SourceId, StorageBudget, TimeQuality, ViewId, ViewMode,
    ViewSnapshot, WindowCoverage,
};
use haltd_session::broker::BrokerPhase;
use sampler::{BatchSignal, Mode, Sampler};
use serde_json::{json, Value};

use crate::preview::{ExplicitRunStart, PreviewRuntime};

use super::preview_rpc::u64_param;
use super::{
    i64_param, invalid, ok, server_error, string_param, u32_param, App, RpcError, RpcResult,
};

type SignalMetaMap = BTreeMap<String, (Option<String>, Option<String>)>;

fn parse_signal_meta(params: &Value) -> SignalMetaMap {
    let mut out = SignalMetaMap::new();
    let Some(arr) = params["signalMeta"].as_array() else {
        return out;
    };
    for item in arr {
        let Some(expr) = item["expr"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let group = item["group"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let color = item["color"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        out.insert(expr.to_owned(), (group, color));
    }
    out
}

fn build_admitted_live_batch(
    preview: &PreviewRuntime,
    sampler: &Sampler,
    plan: &ResolvedPlan,
    meta: &SignalMetaMap,
) -> Result<(Option<u32>, Vec<BatchSignal>), RpcError> {
    if !matches!(preview.broker().phase(), BrokerPhase::Idle) {
        return Err(invalid(
            "cannot apply live sampling plan while controller is busy or recovery is required",
        ));
    }
    let target = sampler
        .capture_target()
        .ok_or_else(|| invalid("no live sampling target"))?;
    if plan.plan_digest != plan.compute_digest()
        || plan.probe_kind != target.kind.as_str()
        || plan.speed_khz != target.speed_khz
        || plan.firmware_digest.as_deref() != Some(target.symbols.hash())
        || (target.caps.max_blocks == 0
            && (plan.stream_rate_hz != 0
                || plan
                    .signals
                    .iter()
                    .any(|s| !matches!(s.origin, SignalOrigin::Polled { .. }))))
    {
        return Err(invalid(
            "sampling target or plan changed; admit the plan again",
        ));
    }
    // The digest checks integrity, not authority. In particular an offline
    // explicitAddr must not disguise a different live expression.
    let ram = preview.broker().ram_ranges();
    for signal in &plan.signals {
        let leaves = target
            .symbols
            .inspect_leaves(&signal.expr)
            .map_err(server_error)?;
        if !matches!(leaves.as_slice(), [leaf] if leaf.raw_address == signal.addr && leaf.size == signal.size)
            || !ram
                .iter()
                .any(|r| r.contains_span(signal.addr, signal.size as usize))
        {
            return Err(invalid(
                "live signal must resolve to one admitted RAM scalar",
            ));
        }
    }
    let batch_signals: Vec<BatchSignal> = plan
        .signals
        .iter()
        .map(|s| {
            let (group, color) = meta.get(&s.expr).cloned().unwrap_or((None, None));
            BatchSignal {
                expr: s.expr.clone(),
                mode: match s.origin {
                    SignalOrigin::HardwareStream { .. } => Mode::Hss,
                    SignalOrigin::Polled { .. } => Mode::Poll,
                },
                group,
                color,
                priority: 0,
            }
        })
        .collect();
    let rate_hz = if plan.stream_rate_hz > 0 {
        Some(plan.stream_rate_hz)
    } else {
        plan.signals.iter().map(|s| s.actual_rate_hz).max()
    };
    Ok((rate_hz, batch_signals))
}

impl App {
    fn install_live_batch(
        &self,
        preview: &PreviewRuntime,
        stamp: SessionStamp,
        rate_hz: Option<u32>,
        signals: &[BatchSignal],
    ) -> Result<(), RpcError> {
        if preview.broker().stamp() != stamp
            || !matches!(preview.broker().phase(), BrokerPhase::Idle)
        {
            return Err(invalid("target changed during live plan setup"));
        }
        let installed = self
            .sampler
            .timeline_apply_batch(true, rate_hz, signals)
            .map_err(server_error)?;
        if installed.len() != signals.len()
            || installed
                .iter()
                .any(|s| s.error.is_some() || s.actual_mode == "none")
        {
            let _ = self.sampler.timeline_apply_batch(true, None, &[]);
            return Err(invalid("live sampler could not install the admitted plan"));
        }
        Ok(())
    }

    /// Install an admitted [`ResolvedPlan`] on the live sampler for real-time
    /// waveform viewing without starting a disk Run or acquiring probe keepalive.
    pub(super) fn preview_plan_apply(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let _guard = preview.try_run_transition().map_err(server_error)?;
        if preview.has_explicit_run_keepalive() {
            return Err(server_error(
                "an explicit preview run is already active; stop it before changing the live plan",
            ));
        }
        if !matches!(preview.broker().phase(), BrokerPhase::Idle) {
            return Err(invalid(
                "cannot apply live sampling plan while controller is busy or recovery is required",
            ));
        }
        if params["clear"].as_bool() == Some(true) {
            self.sampler
                .timeline_apply_batch(true, None, &[])
                .map_err(server_error)?;
            return ok(json!({
                "series": self.live_series_json(),
                "rate": self.sampler.rate(),
            }));
        }
        let resolved_plan: Option<ResolvedPlan> = match params.get("resolvedPlan") {
            Some(v) if !v.is_null() => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| invalid(&format!("invalid resolvedPlan: {e}")))?,
            ),
            _ => None,
        };
        if resolved_plan.is_none() && params["rateHz"].as_u64() == Some(0) {
            let rate = self.sampler.set_rate(0).map_err(server_error)?;
            self.rtt.set_paused(true);
            return ok(json!({
                "series": self.live_series_json(),
                "rate": rate,
            }));
        }
        let Some(plan) = resolved_plan else {
            return Err(invalid(
                "preview.plan.apply requires resolvedPlan, clear=true, or rateHz=0",
            ));
        };
        if plan.signals.is_empty() {
            self.sampler
                .timeline_apply_batch(true, None, &[])
                .map_err(server_error)?;
            return ok(json!({
                "series": self.live_series_json(),
                "rate": self.sampler.rate(),
            }));
        }
        let meta = parse_signal_meta(params);
        let stamp = preview.broker().stamp();
        let (rate_hz, signals) = build_admitted_live_batch(preview, &self.sampler, &plan, &meta)?;
        self.install_live_batch(preview, stamp, rate_hz, &signals)?;
        ok(json!({
            "series": self.live_series_json(),
            "rate": self.sampler.rate(),
        }))
    }

    pub(super) fn preview_run_start(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let _guard = preview.try_run_transition().map_err(server_error)?;
        let ws = self.resolve_workspace(params);
        let base_dir = params["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| preview.preview_runs_root(ws.as_deref()));
        let sources = parse_sources(params)?;
        let rtt_channels = parse_rtt_channels(params)?;
        let resolved_plan: Option<ResolvedPlan> = match params.get("resolvedPlan") {
            Some(v) if !v.is_null() => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| invalid(&format!("invalid resolvedPlan: {e}")))?,
            ),
            _ => None,
        };
        let storage_budget: StorageBudget = match params.get("storageBudget") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| invalid(&format!("invalid storageBudget: {e}")))?,
            _ => resolved_plan
                .as_ref()
                .map(|p| p.storage_budget)
                .unwrap_or_default(),
        };
        let max_segment_samples = params["maxSegmentSamples"].as_u64().map(|n| n as usize);
        let max_retained_segments = params["maxRetainedSegments"].as_u64().map(|n| n as usize);
        let attach_live = params["attachLive"].as_bool().unwrap_or(false);
        let applied_plan = resolved_plan
            .as_ref()
            .filter(|p| attach_live && !p.signals.is_empty());
        let batch = if let Some(plan) = applied_plan {
            if preview.has_explicit_run_keepalive() {
                return Err(server_error(
                    "an explicit preview run is already active; stop it before starting another",
                ));
            }
            let meta = parse_signal_meta(params);
            Some(build_admitted_live_batch(
                preview,
                &self.sampler,
                plan,
                &meta,
            )?)
        } else {
            None
        };
        let stamp = preview.broker().stamp();
        let target = preview.broker().target();
        let started = preview
            .runs()
            .start_explicit_run(ExplicitRunStart {
                dir: base_dir,
                session_id: Some(stamp.session_id),
                firmware_digest: Some(target.firmware_digest.to_string()),
                sources,
                rtt_channels,
                resolved_plan,
                storage_budget,
                clock: None,
                max_segment_samples,
                max_retained_segments,
            })
            .map_err(server_error)?;
        if attach_live {
            // Create the store first: a bad path must not start sampling.
            let mut changed_sampler = false;
            let mut install = || -> Result<(), RpcError> {
                if let Some((rate, signals)) = &batch {
                    changed_sampler = true;
                    self.install_live_batch(preview, stamp, *rate, signals)?;
                }
                preview
                    .runs()
                    .attach_live_ingest(
                        Some(&started.run_id),
                        self.sampler.tsdb().clone(),
                        Some(std::sync::Arc::clone(&self.rtt)),
                        None,
                    )
                    .map_err(server_error)
            };
            if let Err(error) = install() {
                if changed_sampler {
                    let _ = self.sampler.timeline_apply_batch(true, None, &[]);
                }
                let _ = preview.runs().stop_explicit_run(Some(&started.run_id));
                return Err(error);
            }
        }
        let series = if attach_live {
            json!(self.live_series_json())
        } else {
            json!([])
        };
        ok(json!({
            "runId": started.run_id,
            "dir": started.dir.to_string_lossy(),
            "revision": started.revision.0,
            "keepalive": true,
            "liveIngest": attach_live,
            "series": series,
        }))
    }

    pub(super) fn preview_run_append(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let run_id = params["runId"].as_str();
        let source_id = SourceId(u32_param(params, "sourceId")?);
        let schema_rev = params["schemaRev"].as_u64().unwrap_or(1) as u32;
        let items = params["samples"]
            .as_array()
            .ok_or_else(|| invalid("samples must be an array"))?;
        let mut samples = Vec::with_capacity(items.len());
        for item in items {
            let source_seq = u64_param(item, "sourceSeq")?;
            let host_capture_ns = i64_param(item, "hostCaptureNs")?;
            let raw_tick = item["rawTick"].as_u64();
            let value = match item.get("value") {
                Some(Value::Number(n)) => {
                    n.as_f64().map_or(SampleValue::Invalid, SampleValue::finite)
                }
                Some(Value::String(s)) if s == "missing" => SampleValue::Missing,
                Some(Value::String(s)) if s == "invalid" => SampleValue::Invalid,
                Some(Value::Null) | None => SampleValue::Missing,
                _ => SampleValue::Invalid,
            };
            samples.push(SamplePoint {
                source_seq,
                host_capture_ns,
                raw_tick,
                value,
            });
        }
        let rev = preview
            .runs()
            .append_batch(
                run_id,
                Batch {
                    source_id,
                    schema_rev,
                    samples,
                },
            )
            .map_err(server_error)?;
        ok(json!({"revision": rev.0}))
    }

    pub(super) fn preview_run_pin(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let run_id = params["runId"].as_str();
        // Timeline cursors are relative to this daemon's TSDB origin. Convert
        // server-side to avoid rounding an absolute timestamp in JavaScript.
        let origin = if params["timelineRelative"].as_bool() == Some(true) {
            self.origin_ns()
        } else {
            0
        };
        let start_ns = i64_param(params, "plannedStartNs")?.saturating_add(origin);
        let end_ns = i64_param(params, "plannedEndNs")?.saturating_add(origin);
        let coverage = preview
            .runs()
            .pin_window(run_id, start_ns, end_ns)
            .map_err(server_error)?;
        ok(coverage_to_json(&coverage))
    }

    pub(super) fn preview_run_stop(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let run_id = params["runId"].as_str();
        let _guard = preview.try_run_transition().map_err(server_error)?;
        let had_live_ingest = preview.runs().active_has_live_ingest();
        let (summary, dir) = preview
            .runs()
            .stop_explicit_run(run_id)
            .map_err(server_error)?;
        // When DAP already disconnected and only the explicit Run held the
        // probe, clear the live sampler (and unbind/clear hardware when vacant)
        // so no stray watches/RTT remain attached and the probe can release.
        // While debugging is active, keep live waveforms streaming on Timeline.
        if had_live_ingest && !self.control.has_controller() {
            let _ = self.sampler.timeline_apply_batch(true, None, &[]);
            if preview.broker().owner().is_none() {
                self.sampler.unbind();
                preview.clear_hardware();
            }
        }
        ok(json!({
            "dir": dir.to_string_lossy(),
            "keepalive": false,
            "summary": summary_to_json(&summary),
        }))
    }

    pub(super) fn preview_run_status(&self) -> RpcResult {
        let preview = self.require_preview()?;
        let summary = preview.runs().active_summary();
        ok(json!({
            "active": preview.has_explicit_run_keepalive(),
            "runId": preview.runs().active_run_id(),
            "dir": preview.runs().active_run_dir().map(|p| p.to_string_lossy().into_owned()),
            "flushing": preview.runs().is_flushing(),
            "summary": summary.as_ref().map(summary_to_json),
        }))
    }

    /// List only preview Run directories. Never rebuild a missing index or
    /// read waveform segments just to populate a dropdown.
    pub(super) fn preview_run_list(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let root = preview.preview_runs_root(self.resolve_workspace(params).as_deref());
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ok(json!({"runs":[]})),
            Err(e) => return Err(server_error(e)),
        };
        let active = preview.runs().active_run_dir();
        let mut runs = Vec::new();
        for entry in entries {
            let entry = entry.map_err(server_error)?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.parse::<haltd_contracts::RunId>().is_err()
                || !entry.file_type().map_err(server_error)?.is_dir()
                || active.as_ref() == Some(&path)
            {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            runs.push(json!({"runId":name,"dir":path,"modifiedUnixMs":modified}));
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r["modifiedUnixMs"].as_u64()));
        ok(json!({"runs":runs}))
    }

    pub(super) fn preview_run_summary(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let dir = PathBuf::from(string_param(params, "dir")?);
        let summary = preview.runs().read_summary(&dir).map_err(server_error)?;
        ok(summary_to_json(&summary))
    }

    pub(super) fn preview_view_open(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let mode = match params["pinnedRevision"].as_u64() {
            Some(rev) => ViewMode::Pinned(Revision(rev)),
            None => ViewMode::LiveTail,
        };
        if let Some(dir) = params["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (view_id, summary) = preview
                .runs()
                .open_offline_view(&PathBuf::from(dir), mode)
                .map_err(server_error)?;
            return ok(json!({
                "viewId": view_id.0,
                "source": "offline",
                "runId": summary.run_id,
                "summary": summary_to_json(&summary),
            }));
        }
        let run_id = params["runId"].as_str();
        let view_id = preview
            .runs()
            .open_live_view(run_id, mode)
            .map_err(server_error)?;
        ok(json!({
            "viewId": view_id.0,
            "source": "live",
            "runId": preview.runs().active_run_id(),
        }))
    }

    pub(super) fn preview_view_snapshot(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let view_id = ViewId(u64_param(params, "viewId")?);
        let snap = preview
            .runs()
            .snapshot_view(view_id)
            .map_err(server_error)?;
        ok(snapshot_to_json(&snap))
    }

    pub(super) fn preview_view_close(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let view_id = ViewId(u64_param(params, "viewId")?);
        let closed = preview.runs().close_view(view_id);
        ok(json!({"closed": closed, "viewId": view_id.0}))
    }
}

fn parse_sources(params: &Value) -> Result<Vec<SourceDesc>, RpcError> {
    let Some(arr) = params["sources"].as_array() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = SourceId(u32_param(item, "id")?);
        let name = string_param(item, "name")?.to_owned();
        let unit = item["unit"].as_str().map(str::to_owned);
        let schema_rev = item["schemaRev"].as_u64().unwrap_or(1) as u32;
        out.push(SourceDesc {
            id,
            name,
            unit,
            schema_rev,
            time_quality: TimeQuality::HostCaptureOnly,
        });
    }
    Ok(out)
}

fn parse_rtt_channels(params: &Value) -> Result<Vec<RttChannelDesc>, RpcError> {
    let Some(arr) = params["rttChannels"].as_array() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let channel = u32_param(item, "channel")?;
        let name = string_param(item, "name")?.to_owned();
        let time_quality: TimeQuality = match item.get("timeQuality") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| invalid(&format!("invalid timeQuality: {e}")))?,
            _ => TimeQuality::HostCaptureOnly,
        };
        out.push(RttChannelDesc {
            channel,
            name,
            time_quality,
        });
    }
    Ok(out)
}

pub(crate) fn coverage_to_json(cov: &WindowCoverage) -> Value {
    let PinId(pin_id) = cov.pin_id;
    json!({
        "pinId": pin_id,
        "plannedStartNs": cov.planned_start_ns,
        "plannedEndNs": cov.planned_end_ns,
        "actualStartNs": cov.actual_start_ns,
        "actualEndNs": cov.actual_end_ns,
        "complete": cov.complete,
        "missingPreWindow": cov.missing_pre_window,
        "missingPostWindow": cov.missing_post_window,
        "segmentSeqs": cov.segment_seqs,
        "sealedDir": cov.sealed_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
    })
}

pub(crate) fn summary_to_json(summary: &RunSummary) -> Value {
    serde_json::to_value(summary).unwrap_or_else(|_| json!({"runId": summary.run_id}))
}

fn snapshot_to_json(snap: &ViewSnapshot) -> Value {
    let batches: Vec<Value> = snap
        .batches
        .iter()
        .map(|b| {
            let samples: Vec<Value> = b
                .samples
                .iter()
                .map(|s| {
                    let value = match s.value {
                        SampleValue::Value(v) => json!(v),
                        SampleValue::Missing => json!("missing"),
                        SampleValue::Invalid => json!("invalid"),
                    };
                    json!({
                        "sourceSeq": s.source_seq,
                        "hostCaptureNs": s.host_capture_ns,
                        "rawTick": s.raw_tick,
                        "value": value,
                    })
                })
                .collect();
            json!({
                "sourceId": b.source_id.0,
                "schemaRev": b.schema_rev,
                "samples": samples,
            })
        })
        .collect();
    let boundaries: Vec<Value> = snap
        .boundaries
        .iter()
        .map(|ev: &BoundaryEvent| serde_json::to_value(ev).unwrap_or_else(|_| json!({})))
        .collect();
    json!({
        "viewId": snap.view_id.0,
        "runId": snap.run_id,
        "revision": snap.revision.0,
        "quality": serde_json::to_value(&snap.quality).unwrap_or_else(|_| json!({})),
        "batches": batches,
        "boundaries": boundaries,
    })
}
