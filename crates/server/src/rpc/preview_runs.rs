//! Preview explicit Run (`preview.run.*`) and isolated client View (`preview.view.*`) RPCs.

use std::path::PathBuf;

use haltd_run::{
    Batch, BoundaryEvent, PinId, ResolvedPlan, Revision, RttChannelDesc, RunSummary, SamplePoint,
    SampleValue, SignalOrigin, SourceDesc, SourceId, StorageBudget, TimeQuality, ViewId, ViewMode,
    ViewSnapshot, WindowCoverage,
};
use haltd_session::broker::BrokerPhase;
use sampler::{BatchSignal, Mode};
use serde_json::{json, Value};

use crate::preview::ExplicitRunStart;

use super::preview_rpc::u64_param;
use super::{
    i64_param, invalid, ok, server_error, string_param, u32_param, App, RpcError, RpcResult,
};

impl App {
    pub(super) fn preview_run_start(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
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
            _ => StorageBudget::default(),
        };
        let max_segment_samples = params["maxSegmentSamples"].as_u64().map(|n| n as usize);
        let max_retained_segments = params["maxRetainedSegments"].as_u64().map(|n| n as usize);
        let attach_live = params["attachLive"].as_bool().unwrap_or(false);
        let applied_plan = if attach_live {
            resolved_plan
                .as_ref()
                .filter(|plan| !plan.signals.is_empty())
                .cloned()
        } else {
            None
        };
        if let Some(plan) = &applied_plan {
            if preview.has_explicit_run_keepalive() {
                return Err(server_error(
                    "an explicit preview run is already active; stop it before starting another",
                ));
            }
            if matches!(
                preview.broker().phase(),
                BrokerPhase::RecoveryRequired { .. } | BrokerPhase::Reloading { .. }
            ) {
                return Err(invalid(
                    "cannot apply live sampling plan while target is reloading or recovery is required",
                ));
            }
            let batch_signals: Vec<BatchSignal> = plan
                .signals
                .iter()
                .map(|s| BatchSignal {
                    expr: s.expr.clone(),
                    mode: match s.origin {
                        SignalOrigin::HardwareStream { .. } => Mode::Hss,
                        SignalOrigin::Polled { .. } => Mode::Poll,
                    },
                    group: None,
                    color: None,
                    priority: 0,
                })
                .collect();
            let rate_hz = (plan.stream_rate_hz > 0).then_some(plan.stream_rate_hz);
            self.sampler
                .timeline_apply_batch(true, rate_hz, &batch_signals)
                .map_err(server_error)?;
        }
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
            preview
                .runs()
                .attach_live_ingest(
                    Some(&started.run_id),
                    self.sampler.tsdb().clone(),
                    Some(std::sync::Arc::clone(&self.rtt)),
                    None,
                )
                .map_err(server_error)?;
        }
        let series = if attach_live {
            json!(self.sampler.timeline_list())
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
        let start_ns = i64_param(params, "plannedStartNs")?;
        let end_ns = i64_param(params, "plannedEndNs")?;
        let coverage = preview
            .runs()
            .pin_window(run_id, start_ns, end_ns)
            .map_err(server_error)?;
        ok(coverage_to_json(&coverage))
    }

    pub(super) fn preview_run_stop(&self, params: &Value) -> RpcResult {
        let preview = self.require_preview()?;
        let run_id = params["runId"].as_str();
        let had_live_ingest = preview.runs().active_has_live_ingest();
        let (summary, dir) = preview
            .runs()
            .stop_explicit_run(run_id)
            .map_err(server_error)?;
        if had_live_ingest {
            let _ = self.sampler.timeline_apply_batch(true, None, &[]);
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
