//! Thin preview JSON-RPC adapters for P0-04b data-line & M3/P1-01 offline analysis:
//! `preview.plan.admit`, `preview.run.appendRtt`, `preview.run.reanchorClock`,
//! `preview.run.recordFault`, `preview.bundle.export`, `preview.bundle.inspect`,
//! `preview.analyze.operator`, and `preview.analyze.diff`.

use std::path::PathBuf;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use haltd_operator::{
    compare_runs, run_operator, run_static_pipeline, DiffRequest, ExecutionLimits, ExtractOptions,
    OperatorManifest, PipelineAlignMode, RunOperatorRequest, SidecarCache, StaticPipelineConfig,
};
use haltd_run::{
    inspect_artifact_readonly, ArtifactKind, BundleRequest, CapturePlan, ClockSegment, FaultCard,
    OpenedRun, RawRttChunk, RedactionPolicy, TimeQuality,
};
use probe_api::{ProbeKind, SampleCaps, SampleSourceKind};
use sampler::capture_plan::{admit_capture_plan, poll_only_caps, PlanEnvironment};
use serde_json::{json, Value};

use super::broker_rpc::u64_param;
use super::{
    i64_param, invalid, ok, server_error, string_param, u32_param, App, RpcError, RpcResult,
};

fn offline_capture_caps(params: &Value) -> Result<(String, u32, SampleCaps), RpcError> {
    let kind = params["probeKind"]
        .as_str()
        .unwrap_or("jlink")
        .parse::<ProbeKind>()
        .map_err(|e| invalid(&e))?;
    let speed = params["speedKhz"].as_u64().unwrap_or(4000) as u32;
    let timed = params["sampleSourceKind"].as_str() == Some("probeTimed");
    let caps = match kind {
        ProbeKind::JLink | ProbeKind::XrDap if kind == ProbeKind::JLink || timed => SampleCaps {
            kind: if timed {
                SampleSourceKind::ProbeTimed
            } else {
                SampleSourceKind::JLinkHss
            },
            max_blocks: params["maxBlocks"].as_u64().unwrap_or(10) as u32,
            max_freq_hz: params["maxFreqHz"].as_u64().unwrap_or(1000) as u32,
            word_aligned: params["wordAligned"].as_bool().unwrap_or(!timed),
            merge_gap_bytes: params["mergeGapBytes"]
                .as_u64()
                .unwrap_or(if timed { 0 } else { 32 }) as u32,
            block_overhead_bytes: params["blockOverheadBytes"].as_u64().unwrap_or(if timed {
                0
            } else {
                8
            }) as u32,
            ..SampleCaps::default()
        },
        _ => poll_only_caps(100),
    };
    Ok((kind.to_string(), speed, caps))
}

impl App {
    pub(super) fn preview_plan_admit(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let plan: CapturePlan = serde_json::from_value(params["plan"].clone())
            .map_err(|e| invalid(&format!("invalid plan: {e}")))?;

        let elf_opt = params["elf"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let bound = self.sampler.capture_target();
        let workspace = self.resolve_workspace(params);
        let (loaded_db, offline_vis) = match elf_opt {
            Some(path) => {
                let (canon, db) = self.load_or_cached_db(&path)?;
                let vis = self.load_offline_visualizers(&canon, workspace.as_deref(), &[])?;
                (Some(db), vis)
            }
            None => (
                bound.as_ref().map(|target| target.symbols.clone()),
                bound.as_ref().and_then(|target| target.visualizers.clone()),
            ),
        };
        let visualizers = offline_vis
            .as_ref()
            .map(|v| v as &dyn symbols::VirtualMembers);

        let broker_target = preview.broker().target();
        let firmware_digest = loaded_db
            .as_ref()
            .map(|db| db.hash().to_owned())
            .or_else(|| {
                (!broker_target.firmware_digest.is_empty()
                    && broker_target.firmware_digest.as_ref() != "unknown")
                    .then(|| broker_target.firmware_digest.to_string())
            });
        let ram_bounds: Vec<(u32, u32)> = preview
            .broker()
            .ram_ranges()
            .into_iter()
            .map(|r| (r.start, r.len))
            .collect();

        // RPC hints are for offline planning only. A live probe is authoritative,
        // including the absence of a hardware sampler.
        let live = bound.is_some();
        let rtt_supported = bound.as_ref().map_or_else(
            || params["rttSupported"].as_bool().unwrap_or(true),
            |target| target.native_rtt,
        );
        let (probe_kind, speed_khz, caps) = match bound {
            Some(target) => (target.kind.to_string(), target.speed_khz, target.caps),
            None => offline_capture_caps(params)?,
        };
        let caps = if params["pollOnly"].as_bool() == Some(true) {
            poll_only_caps(caps.max_freq_hz)
        } else {
            caps
        };
        let rtt_time_quality: TimeQuality = match params.get("rttTimeQuality") {
            Some(v) if !live && !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| invalid(&format!("invalid rttTimeQuality: {e}")))?,
            _ => TimeQuality::HostCaptureOnly,
        };
        let env = PlanEnvironment {
            probe_kind,
            caps,
            speed_khz,
            symbols: loaded_db.as_deref(),
            visualizers,
            firmware_digest,
            ram_bounds: &ram_bounds,
            rtt_supported,
            rtt_time_quality,
            deferred_layout_verification: params["deferredLayoutVerification"]
                .as_bool()
                .unwrap_or(true),
        };
        let admission = admit_capture_plan(&plan, &env);
        ok(serde_json::to_value(&admission).map_err(server_error)?)
    }

    pub(super) fn preview_run_append_rtt(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let run_id = params["runId"].as_str();
        let channel = u32_param(params, "channel")?;
        let byte_offset = u64_param(params, "byteOffset")?;
        let host_capture_ns = i64_param(params, "hostCaptureNs")?;
        let raw_tick = params["rawTick"].as_u64();
        let clock_epoch = params["clockEpoch"].as_u64().unwrap_or(0);
        let read_boundary = params["readBoundary"].as_bool().unwrap_or(true);
        let time_quality: TimeQuality = match params.get("timeQuality") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| invalid(&format!("invalid timeQuality: {e}")))?,
            _ => TimeQuality::HostCaptureOnly,
        };
        let bytes = parse_raw_bytes(params)?;
        let rev = preview
            .runs()
            .append_rtt_chunk(
                run_id,
                RawRttChunk {
                    channel,
                    byte_offset,
                    host_capture_ns,
                    raw_tick,
                    clock_epoch,
                    time_quality,
                    read_boundary,
                    bytes,
                },
            )
            .map_err(server_error)?;
        ok(json!({"revision": rev.0}))
    }

    pub(super) fn preview_run_reanchor_clock(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let run_id = params["runId"].as_str();
        let segment: ClockSegment = serde_json::from_value(params["segment"].clone())
            .map_err(|e| invalid(&format!("invalid clock segment: {e}")))?;
        let rev = preview
            .runs()
            .record_clock_segment(run_id, segment)
            .map_err(server_error)?;
        ok(json!({"revision": rev.0}))
    }

    pub(super) fn preview_run_record_fault(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let run_id = params["runId"].as_str();
        let card: FaultCard = serde_json::from_value(params["faultCard"].clone())
            .map_err(|e| invalid(&format!("invalid faultCard: {e}")))?;
        let card_id = preview
            .runs()
            .record_fault_card(run_id, card)
            .map_err(server_error)?;
        ok(json!({"cardId": card_id}))
    }

    pub(super) fn preview_bundle_export(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let source_run_dir = PathBuf::from(string_param(params, "sourceRunDir")?);
        let output_dir = PathBuf::from(params["outputDir"].as_str().unwrap_or(""));
        let elf_available = params["elfAvailable"].as_bool().unwrap_or(false);
        let redaction: RedactionPolicy = match params.get("redaction") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                .map_err(|e| invalid(&format!("invalid redaction policy: {e}")))?,
            _ => RedactionPolicy::default(),
        };
        let resolved_plan = match params.get("resolvedPlan") {
            Some(v) if !v.is_null() => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| invalid(&format!("invalid resolvedPlan: {e}")))?,
            ),
            _ => None,
        };
        let req = BundleRequest {
            source_run_dir,
            output_dir,
            resolved_plan,
            elf_available,
            redaction,
        };
        if params["previewOnly"].as_bool().unwrap_or(false) {
            let report = preview
                .runs()
                .preview_bundle_redaction(&req)
                .map_err(server_error)?;
            return ok(serde_json::to_value(&report).map_err(server_error)?);
        }
        if req.output_dir.as_os_str().is_empty() {
            return Err(invalid("outputDir is required when previewOnly is false"));
        }
        let manifest = preview.runs().export_bundle(&req).map_err(server_error)?;
        ok(serde_json::to_value(&manifest).map_err(server_error)?)
    }

    pub(super) fn preview_bundle_inspect(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let dir = PathBuf::from(string_param(params, "dir")?);
        let compat = inspect_artifact_readonly(&dir);
        let compat_json = serde_json::to_value(&compat).map_err(server_error)?;
        if compat.artifact_kind == ArtifactKind::Bundle {
            if let Ok(bundle) = preview.runs().inspect_bundle(&dir) {
                return ok(json!({
                    "manifest": serde_json::to_value(bundle.manifest()).map_err(server_error)?,
                    "batchesCount": bundle.batches().len(),
                    "boundariesCount": bundle.boundaries().len(),
                    "rttChunksCount": bundle.rtt_chunks().len(),
                    "compat": compat_json,
                }));
            }
        }
        ok(json!({
            "manifest": Value::Null,
            "batchesCount": Value::Null,
            "boundariesCount": Value::Null,
            "rttChunksCount": Value::Null,
            "compat": compat_json,
        }))
    }

    /// Generic read-only offline operator execution over an `HLREC v3` run directory.
    ///
    /// Never touches `ProbeActor` or modifies any file inside `runDir`.
    pub(super) fn preview_analyze_operator(&self, params: &Value) -> RpcResult {
        let preview = self.runtime();
        let run_dir = PathBuf::from(string_param(params, "runDir")?);
        let config = params
            .get("config")
            .cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| json!({}));
        let (mut manifest, manifest_dir) = if let Some(plugin_id) = params["pluginId"].as_str() {
            let ws = self.resolve_workspace(params);
            let plugins = preview.plugins();
            let discovered = plugins
                .discover(ws.as_deref())
                .into_iter()
                .find(|p| p.manifest.id == plugin_id)
                .ok_or_else(|| invalid(&format!("unknown plugin {plugin_id:?}")))?;
            self.confirm_plugin_digest(params, &discovered)?;
            plugins.refresh_ui_root(&discovered);
            if !plugins.is_trusted(&discovered) {
                return Err(invalid(&format!(
                    "workspace operator plugin {plugin_id:?} is untrusted (pass trust=true to pin digest {})",
                    discovered.trust_digest
                )));
            }
            let m = discovered
                .manifest
                .to_operator_manifest()
                .map_err(|e| invalid(&e.to_string()))?;
            (m, Some(discovered.dir))
        } else if let Some(name) = params["builtin"].as_str() {
            if let Some(channel) = config.get("channel") {
                if channel.as_u64().is_none_or(|n| n > u32::MAX as u64) {
                    return Err(invalid("channel must be a non-negative u32"));
                }
            }
            let op = haltd_operator::create_builtin(name, &config)
                .map_err(|e| invalid(&e.to_string()))?;
            (op.manifest(), None)
        } else if let Some(path_str) = params["pythonManifestPath"]
            .as_str()
            .or_else(|| params["manifestPath"].as_str())
        {
            let ws = self.resolve_workspace(params);
            let path = PathBuf::from(path_str);
            let manifest = self.load_rpc_operator(&path, ws.as_deref())?;
            (manifest, path.parent().map(PathBuf::from))
        } else {
            let m: OperatorManifest = serde_json::from_value(params["manifest"].clone())
                .map_err(|e| invalid(&format!("invalid operator manifest: {e}")))?;
            if !matches!(
                m.runtime,
                haltd_operator::OperatorRuntime::BuiltinRust { .. }
            ) {
                return Err(invalid(
                    "inline operator manifests over HTTP/WS RPC may only run built-in operators",
                ));
            }
            let dir = params["manifestDir"].as_str().map(PathBuf::from);
            (m, dir)
        };
        if let Some(ch) = params["channel"].as_u64().map(|c| c as u32) {
            manifest.inputs =
                vec![haltd_operator::OperatorInputDecl::ByteStream { channel: Some(ch) }];
        }
        let session_context = self.build_operator_session_context(params);
        let batch_size = params["batchSize"].as_u64().unwrap_or(4096).max(1) as usize;
        let timeout_ms = params["timeoutMs"].as_u64().unwrap_or(10_000);
        let cache_dir = params["cacheDir"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| preview.profile().cache_dir.join("derived"));
        let cache = SidecarCache::new(cache_dir).with_refresh(params["recompute"] == true);
        let run = OpenedRun::open(&run_dir).map_err(server_error)?;
        let origin_ns = run
            .summary()
            .actual_bounds_ns
            .map(|(start, _)| start)
            .unwrap_or(run.summary().created_host_ns);
        let extract = ExtractOptions {
            batch_size,
            time_range_ns: None,
        };
        let limits = ExecutionLimits {
            timeout: Duration::from_millis(timeout_ms),
            ..ExecutionLimits::default()
        };

        if let Some(ref_sig) = params["alignSignal"].as_str() {
            let wf_id = params["decodedWaveform"]
                .as_str()
                .unwrap_or("can.torque_nm")
                .to_owned();
            let tolerance_ns = params["toleranceNs"].as_i64().unwrap_or(2_000_000);
            let threshold = params["threshold"].as_f64().unwrap_or(10.0);
            let res = run_static_pipeline(
                &run,
                &StaticPipelineConfig {
                    decoder_manifest: &manifest,
                    decoder_manifest_dir: manifest_dir.as_deref(),
                    decoder_config: config,
                    decoded_waveform_id: wf_id,
                    reference_signal: ref_sig.to_owned(),
                    align_mode: PipelineAlignMode::BackwardAsOf,
                    tolerance_ns,
                    anomaly_ref_threshold: threshold,
                    extract,
                    limits,
                    cache: Some(&cache),
                },
            )
            .map_err(server_error)?;
            let mut derived = serde_json::to_value(&res.output).map_err(server_error)?;
            annotate_derived_relative_ns(&mut derived, origin_ns);
            return ok(json!({
                "cacheHit": res.decoder_exec.cache_hit,
                "originNs": origin_ns,
                "alignedCount": res.aligned_count,
                "missingCount": res.missing_count,
                "anomalySpans": res.anomaly_spans,
                "derived": derived,
            }));
        }

        let mut req = RunOperatorRequest::new(&manifest);
        req.manifest_dir = manifest_dir.as_deref();
        req.config = config;
        req.session_context = session_context;
        req.extract = extract;
        req.limits = limits;
        req.cache = Some(&cache);
        let exec = run_operator(&run, &req).map_err(server_error)?;
        let mut derived = serde_json::to_value(&exec.output).map_err(server_error)?;
        annotate_derived_relative_ns(&mut derived, origin_ns);
        ok(json!({
            "cacheHit": exec.cache_hit,
            "originNs": origin_ns,
            "eventsProcessed": exec.events_processed,
            "batchesDelivered": exec.batches_delivered,
            "derived": derived,
        }))
    }

    /// Read-only anchored multi-run diff comparison (zero hardware access).
    pub(super) fn preview_analyze_diff(&self, params: &Value) -> RpcResult {
        let left_dir = PathBuf::from(string_param(params, "leftRunDir")?);
        let right_dir = PathBuf::from(string_param(params, "rightRunDir")?);
        let mut input = params["request"].clone();
        // Preserve all nanoseconds from a JS text field, including epoch time >2^53.
        if input["anchor"]["kind"] == "explicitTimestamp" {
            for field in ["leftTNs", "rightTNs"] {
                if let Some(raw) = input["anchor"][field].as_str() {
                    let timestamp = raw
                        .parse::<i64>()
                        .map_err(|_| invalid("invalid i64 timestamp"))?;
                    input["anchor"][field] = json!(timestamp);
                }
            }
        }
        let req: DiffRequest = serde_json::from_value(input)
            .map_err(|e| invalid(&format!("invalid diff request: {e}")))?;
        let left = OpenedRun::open(&left_dir).map_err(server_error)?;
        let right = OpenedRun::open(&right_dir).map_err(server_error)?;
        let report = compare_runs(&left, &right, &req);
        ok(serde_json::to_value(&report).map_err(server_error)?)
    }
}

/// Compute exact `i64` relative nanoseconds (`t - origin_ns`) before JSON serialization
/// so JavaScript `f64` callers never suffer ~256 ns ULP quantization on Unix-epoch timestamps.
pub(super) fn annotate_derived_relative_ns(derived: &mut Value, origin_ns: i64) {
    if let Some(waveforms) = derived.get_mut("waveforms").and_then(Value::as_array_mut) {
        for wf in waveforms {
            if let Some(points) = wf.get_mut("points").and_then(Value::as_array_mut) {
                for pt in points {
                    if let Some(t_ns) = pt.get("tNs").and_then(Value::as_i64) {
                        pt["tRelNs"] = json!(t_ns.saturating_sub(origin_ns));
                    }
                }
            }
        }
    }
    if let Some(spans) = derived.get_mut("spans").and_then(Value::as_array_mut) {
        for sp in spans {
            if let Some(s) = sp.get("startNs").and_then(Value::as_i64) {
                sp["startRelNs"] = json!(s.saturating_sub(origin_ns));
            }
            if let Some(e) = sp.get("endNs").and_then(Value::as_i64) {
                sp["endRelNs"] = json!(e.saturating_sub(origin_ns));
            }
        }
    }
    if let Some(tables) = derived.get_mut("tables").and_then(Value::as_array_mut) {
        for tbl in tables {
            if let Some(rows) = tbl.get_mut("rows").and_then(Value::as_array_mut) {
                for row in rows {
                    if let Some(t_ns) = row.get("tNs").and_then(Value::as_i64) {
                        row["tRelNs"] = json!(t_ns.saturating_sub(origin_ns));
                    }
                }
            }
        }
    }
    if let Some(cards) = derived.get_mut("diagnostics").and_then(Value::as_array_mut) {
        for card in cards {
            if let Some(t_ns) = card.get("tNs").and_then(Value::as_i64) {
                card["tRelNs"] = json!(t_ns.saturating_sub(origin_ns));
            }
        }
    }
}

fn parse_raw_bytes(params: &Value) -> Result<Vec<u8>, RpcError> {
    if let Some(b64) = params["bytesBase64"].as_str() {
        return BASE64
            .decode(b64)
            .map_err(|e| invalid(&format!("invalid bytesBase64: {e}")));
    }
    if let Some(arr) = params["bytes"].as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            let b = v
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| invalid("bytes elements must be integers in 0..=255"))?;
            out.push(b);
        }
        return Ok(out);
    }
    Err(invalid("missing bytesBase64 or bytes array"))
}
