//! Probe-free live data injection RPCs (`source.*`, `timeline.push`) and binary frame ingest.
//!
//! Thin adapter over [`crate::runtime::ExternalSourceRegistry`] keeping `ProbeActor`
//! completely untouched while allowing simulators, CAN/UART sources, and live operators
//! to inject scalar waveforms and raw byte streams directly into `Tsdb` and active Runs.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use haltd_protocol::frames::{
    decode_bytes_frame, decode_samples_frame, BYTES_FLAG_ABSOLUTE_TIME, BYTES_FLAG_READ_BOUNDARY,
    SAMPLE_FLAG_ABSOLUTE_TIME,
};
use haltd_run::{SampleValue, TimeQuality};
use serde_json::{json, Value};

use crate::plugins::PluginTokenGrant;
use crate::runtime::{RegisterByteChannelSpec, RegisterSeriesSpec, SourceRole};
use crate::ws::Subscriptions;

use super::{invalid, ok, server_error, string_param, u32_param, App, RpcError, RpcResult};

fn parse_role(params: &Value) -> Result<SourceRole, RpcError> {
    match params["role"].as_str().unwrap_or("source") {
        "source" => Ok(SourceRole::Source),
        "derived" => Ok(SourceRole::Derived),
        other => Err(invalid(&format!(
            "invalid role {other:?} (expected \"source\" or \"derived\")"
        ))),
    }
}

fn parse_time_quality(params: &Value) -> Result<TimeQuality, RpcError> {
    match params.get("timeQuality") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|e| invalid(&format!("invalid timeQuality: {e}"))),
        _ => Ok(TimeQuality::HostCaptureOnly),
    }
}

fn opt_trimmed_string(params: &Value, key: &str) -> Option<String> {
    params[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_sample_value(v: &Value) -> SampleValue {
    match v {
        Value::Number(n) => n.as_f64().map_or(SampleValue::Invalid, SampleValue::finite),
        Value::Null => SampleValue::Missing,
        Value::String(s) if s == "missing" => SampleValue::Missing,
        Value::String(s) if s == "invalid" => SampleValue::Invalid,
        _ => SampleValue::Invalid,
    }
}

fn parse_bytes_payload(params: &Value) -> Result<Vec<u8>, RpcError> {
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

impl App {
    pub(crate) fn scope_plugin_params(
        &self,
        method: &str,
        params: &Value,
        grant: &PluginTokenGrant,
    ) -> Result<Value, RpcError> {
        let mut scoped = if params.is_null() {
            json!({})
        } else {
            params.clone()
        };
        if method.starts_with("tool.") && !params.is_object() {
            return Err(invalid("tool operation requires parameters"));
        }
        // Bind broker requester identity on every authenticated plugin call so plugins
        // with Read or Control permissions cannot spoof `_clientId` / `_clientRole`.
        if scoped.is_object() {
            scoped["_clientId"] = json!(grant.requester_id);
            scoped["_clientRole"] = json!("cli");
        }
        if !matches!(
            method,
            "source.register" | "timeline.push" | "source.pushBytes" | "source.unregister"
        ) {
            return Ok(scoped);
        }
        if !params.is_object() {
            return Err(invalid("plugin data operation requires parameters"));
        }
        let role = grant.data_role();
        if opt_trimmed_string(params, "ownerId").is_some_and(|id| id != grant.plugin_id)
            || (params.get("role").is_some() && parse_role(params)? != role)
        {
            return Err(invalid("plugin owner or source role mismatch"));
        }
        if method != "source.unregister" {
            scoped["ownerId"] = json!(grant.plugin_id);
            scoped["role"] = json!(role);
        }
        if method == "timeline.push" {
            if let Some(id) = params["seriesId"].as_u64() {
                let sid = u32::try_from(id).map_err(|_| invalid("seriesId must be u32"))?;
                self.runtime()
                    .external_sources()
                    .check_series_owner(sid, grant)
                    .map_err(|e| invalid(&e))?;
            }
        }
        Ok(scoped)
    }

    /// Register an external probe-free scalar series or raw byte channel.
    pub(super) fn source_register(&self, params: &Value) -> RpcResult {
        let kind = params["kind"].as_str().unwrap_or("scalar");
        let name = string_param(params, "name")?;
        let role = parse_role(params)?;
        let source_group = opt_trimmed_string(params, "sourceGroup")
            .or_else(|| opt_trimmed_string(params, "nodeId"));
        let time_quality = parse_time_quality(params)?;
        let owner_id = opt_trimmed_string(params, "ownerId");
        let ext = self.runtime().external_sources();

        match kind {
            "scalar" => {
                let info = ext
                    .register_series(
                        self.tsdb(),
                        RegisterSeriesSpec {
                            name: name.to_owned(),
                            role,
                            source_group,
                            group: opt_trimmed_string(params, "group"),
                            color: opt_trimmed_string(params, "color"),
                            unit: opt_trimmed_string(params, "unit"),
                            time_quality,
                            owner_id,
                        },
                    )
                    .map_err(|e| invalid(&e))?;
                ok(serde_json::to_value(info).map_err(server_error)?)
            }
            "bytes" => {
                let channel = params
                    .get("channel")
                    .and_then(Value::as_u64)
                    .map(|n| u32::try_from(n).map_err(|_| invalid("channel exceeds u32")))
                    .transpose()?;
                let info = ext
                    .register_byte_channel(RegisterByteChannelSpec {
                        channel,
                        name: name.to_owned(),
                        role,
                        source_group,
                        time_quality,
                        owner_id,
                    })
                    .map_err(|e| invalid(&e))?;
                ok(serde_json::to_value(info).map_err(server_error)?)
            }
            other => Err(invalid(&format!(
                "invalid source kind {other:?} (expected \"scalar\" or \"bytes\")"
            ))),
        }
    }

    pub(super) fn source_unregister(
        &self,
        params: &Value,
        grant: Option<&PluginTokenGrant>,
    ) -> RpcResult {
        let ext = self.runtime().external_sources();
        if let Some(owner) = opt_trimmed_string(params, "ownerId") {
            let (series_removed, channels_removed) = ext.unregister_by_owner(self.tsdb(), &owner);
            return ok(json!({
                "ownerId": owner,
                "seriesRemoved": series_removed,
                "channelsRemoved": channels_removed,
            }));
        }
        if params.get("seriesId").is_some() {
            let id = u32_param(params, "seriesId")?;
            if let Some(grant) = grant {
                ext.check_series_owner(id, grant).map_err(|e| invalid(&e))?;
            }
            let removed = ext.unregister_series(self.tsdb(), id);
            return ok(json!({ "seriesId": id, "removed": removed }));
        }
        if params.get("channel").is_some() {
            let ch = u32_param(params, "channel")?;
            let removed = ext
                .unregister_owned_channel(ch, grant)
                .map_err(|e| invalid(&e))?;
            return ok(json!({ "channel": ch, "removed": removed }));
        }
        Err(invalid(
            "source.unregister requires seriesId, channel, or ownerId",
        ))
    }

    pub(super) fn source_list(&self) -> RpcResult {
        let ext = self.runtime().external_sources();
        ok(json!({
            "series": ext.list_series(),
            "byteChannels": ext.list_byte_channels(),
            "overlayRevision": ext.overlay_revision(),
        }))
    }

    /// Push scalar samples into an external series (auto-registers by `name` if no `seriesId`).
    pub(super) fn timeline_push(&self, params: &Value) -> RpcResult {
        let ext = self.runtime().external_sources();
        let series_id = if let Some(id) = params["seriesId"].as_u64() {
            u32::try_from(id).map_err(|_| invalid("seriesId must be u32"))?
        } else {
            let name = string_param(params, "name")?;
            let role = parse_role(params)?;
            let source_group = opt_trimmed_string(params, "sourceGroup")
                .or_else(|| opt_trimmed_string(params, "nodeId"));
            let info = ext
                .register_series(
                    self.tsdb(),
                    RegisterSeriesSpec {
                        name: name.to_owned(),
                        role,
                        source_group,
                        group: opt_trimmed_string(params, "group"),
                        color: opt_trimmed_string(params, "color"),
                        unit: opt_trimmed_string(params, "unit"),
                        time_quality: parse_time_quality(params)?,
                        owner_id: opt_trimmed_string(params, "ownerId"),
                    },
                )
                .map_err(|e| invalid(&e))?;
            info.series_id
        };

        let time_mode = params["timeMode"].as_str().unwrap_or("relative");
        let origin = self.origin_ns();
        let now_ns = self.tsdb().now_ns();
        if !matches!(time_mode, "relative" | "hostNs" | "serverNow") {
            return Err(invalid("invalid timeMode"));
        }
        let mut server_stamped = false;
        let mut resolve_time = |raw_t: Option<i64>| -> i64 {
            match (time_mode, raw_t) {
                ("hostNs", Some(t)) => t,
                ("relative", Some(t)) => origin.saturating_add(t),
                _ => {
                    server_stamped = true;
                    now_ns
                }
            }
        };

        let mut points: Vec<(i64, SampleValue)> = Vec::new();
        if let Some(pairs) = params["samples"].as_array() {
            points.reserve(pairs.len());
            for item in pairs {
                if let Some(arr) = item.as_array() {
                    if arr.len() < 2 {
                        return Err(invalid("each sample pair must be [tNs, value]"));
                    }
                    let t = arr[0]
                        .as_i64()
                        .or_else(|| arr[0].as_f64().map(|x| x as i64));
                    points.push((resolve_time(t), parse_sample_value(&arr[1])));
                } else if let Some(obj) = item.as_object() {
                    let t = obj
                        .get("tNs")
                        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)));
                    let v = obj.get("value").unwrap_or(&Value::Null);
                    points.push((resolve_time(t), parse_sample_value(v)));
                } else {
                    return Err(invalid(
                        "samples entries must be [tNs, value] or {tNs, value}",
                    ));
                }
            }
        } else if let Some(values) = params["values"].as_array() {
            let ts = params["tNs"].as_array();
            if let Some(ts_arr) = ts {
                if ts_arr.len() != values.len() {
                    return Err(invalid("tNs and values arrays must have identical length"));
                }
            }
            points.reserve(values.len());
            for (idx, val) in values.iter().enumerate() {
                let raw_t = ts.and_then(|arr| {
                    arr[idx]
                        .as_i64()
                        .or_else(|| arr[idx].as_f64().map(|x| x as i64))
                });
                points.push((resolve_time(raw_t), parse_sample_value(val)));
            }
        } else {
            return Err(invalid("timeline.push requires samples or values array"));
        }

        if server_stamped && !ext.uses_host_time(series_id) {
            return Err(invalid("server timestamps require hostCaptureOnly quality"));
        }
        let seq_start = params["sourceSeqStart"].as_u64();
        let res = ext
            .push_samples(
                self.tsdb(),
                self.runtime().runs(),
                series_id,
                &points,
                seq_start,
            )
            .map_err(|e| invalid(&e))?;
        ok(serde_json::to_value(res).map_err(server_error)?)
    }

    /// Push raw bytes into an external byte channel (auto-registers if `name` given).
    pub(super) fn source_push_bytes(
        &self,
        params: &Value,
        grant: Option<&PluginTokenGrant>,
    ) -> RpcResult {
        let ext = self.runtime().external_sources();
        let channel = if let Some(ch) = params["channel"].as_u64() {
            u32::try_from(ch).map_err(|_| invalid("channel must be u32"))?
        } else {
            let name = string_param(params, "name")?;
            let role = parse_role(params)?;
            let source_group = opt_trimmed_string(params, "sourceGroup")
                .or_else(|| opt_trimmed_string(params, "nodeId"));
            let info = ext
                .register_byte_channel(RegisterByteChannelSpec {
                    channel: None,
                    name: name.to_owned(),
                    role,
                    source_group,
                    time_quality: parse_time_quality(params)?,
                    owner_id: opt_trimmed_string(params, "ownerId"),
                })
                .map_err(|e| invalid(&e))?;
            info.channel
        };

        let bytes = parse_bytes_payload(params)?;
        let time_mode = params["timeMode"].as_str().unwrap_or("hostNs");
        let host_capture_ns = match time_mode {
            "relative" => params["hostCaptureNs"]
                .as_i64()
                .map(|t| self.origin_ns().saturating_add(t)),
            "hostNs" => params["hostCaptureNs"].as_i64(),
            "serverNow" => None,
            _ => return Err(invalid("invalid timeMode")),
        };
        let explicit_offset = params["byteOffset"].as_u64();
        let clock_epoch = params["clockEpoch"].as_u64().unwrap_or(0);
        let read_boundary = params["readBoundary"].as_bool().unwrap_or(true);
        let res = ext
            .push_bytes(
                self.runtime().runs(),
                channel,
                bytes,
                host_capture_ns,
                self.tsdb().now_ns(),
                explicit_offset,
                clock_epoch,
                read_boundary,
                grant,
            )
            .map_err(|e| invalid(&e))?;
        ok(serde_json::to_value(res).map_err(server_error)?)
    }

    pub(super) fn source_read_bytes(&self, params: &Value) -> RpcResult {
        let channel = u32_param(params, "channel")?;
        let since_offset = params["sinceOffset"].as_u64().unwrap_or(0);
        let limit = (params["limit"].as_u64().unwrap_or(128) as usize).clamp(1, 512);
        let (wire_chunks, next_offset): (Vec<Value>, u64) = if channel < 16 {
            let (chunks, next) = self
                .rtt
                .raw_read_since(channel, since_offset, limit)
                .map_err(|e| invalid(&e))?;
            let mapped = chunks
                .into_iter()
                .map(|c| {
                    json!({
                        "channel": c.channel,
                        "byteOffset": c.byte_offset,
                        "hostCaptureNs": c.host_capture_ns,
                        "clockEpoch": 0,
                        "timeQuality": TimeQuality::HostCaptureOnly,
                        "readBoundary": true,
                        "bytesBase64": BASE64.encode(&c.bytes),
                    })
                })
                .collect();
            (mapped, next)
        } else {
            let (chunks, next) = self
                .runtime()
                .external_sources()
                .read_bytes_since(channel, since_offset, limit)
                .map_err(|e| invalid(&e))?;
            let mapped = chunks
                .into_iter()
                .map(|c| {
                    json!({
                        "channel": c.channel,
                        "byteOffset": c.byte_offset,
                        "hostCaptureNs": c.host_capture_ns,
                        "clockEpoch": c.clock_epoch,
                        "timeQuality": c.time_quality,
                        "readBoundary": c.read_boundary,
                        "bytesBase64": BASE64.encode(&c.bytes),
                    })
                })
                .collect();
            (mapped, next)
        };
        ok(json!({
            "channel": channel,
            "nextOffset": next_offset,
            "chunks": wire_chunks,
        }))
    }

    pub(super) fn source_subscribe_bytes(
        &self,
        params: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        let arr = params["channels"]
            .as_array()
            .ok_or_else(|| invalid("channels must be an array of u32"))?;
        let from_start = params["fromStart"].as_bool().unwrap_or(false);
        let mut subs = subscriptions.lock().unwrap_or_else(|e| e.into_inner());
        let ext = self.runtime().external_sources();
        for item in arr {
            let ch = item
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("each channel must be u32"))?;
            let tail = if from_start {
                0
            } else if ch < 16 {
                self.rtt.raw_tail(ch)
            } else {
                ext.byte_channel_tail(ch).unwrap_or(0)
            };
            subs.bytes.insert(ch, tail);
        }
        ok(json!({ "subscribed": subs.bytes.keys().copied().collect::<Vec<u32>>() }))
    }

    pub(super) fn source_unsubscribe_bytes(
        &self,
        params: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        let arr = params["channels"]
            .as_array()
            .ok_or_else(|| invalid("channels must be an array of u32"))?;
        let mut subs = subscriptions.lock().unwrap_or_else(|e| e.into_inner());
        for item in arr {
            if let Some(ch) = item.as_u64().and_then(|n| u32::try_from(n).ok()) {
                subs.bytes.remove(&ch);
            }
        }
        ok(json!({}))
    }

    pub(super) fn source_derived_overlays(&self, params: &Value) -> RpcResult {
        let operator_id = opt_trimmed_string(params, "operatorId");
        let since_seq = params["sinceSeq"].as_u64();
        let ext = self.runtime().external_sources();
        let origin_ns = self.origin_ns();
        let mut overlays = serde_json::to_value(
            ext.snapshot_live_overlays_since(operator_id.as_deref(), since_seq),
        )
        .map_err(server_error)?;
        if let Some(items) = overlays.as_array_mut() {
            for ov in items {
                super::data_rpc::annotate_derived_relative_ns(ov, origin_ns);
            }
        }
        ok(json!({
            "revision": ext.overlay_revision(),
            "seriesRevision": ext.series_revision(),
            "originNs": origin_ns,
            "overlays": overlays,
        }))
    }

    /// Zero-copy client->server binary `KIND_SAMPLES` ingestion over WebSocket.
    pub(crate) fn ingest_binary_samples(
        &self,
        raw: &[u8],
        grant: &PluginTokenGrant,
    ) -> Result<usize, String> {
        let decoded = decode_samples_frame(raw)?;
        let ext = self.runtime().external_sources();
        let origin = self.origin_ns();
        let mut total = 0usize;
        for block in &decoded.blocks {
            ext.check_series_owner(block.series_id, grant)?;
        }
        for block in decoded.blocks {
            let absolute = block.flags & SAMPLE_FLAG_ABSOLUTE_TIME != 0;
            let points: Vec<(i64, SampleValue)> = block
                .t_ns
                .into_iter()
                .zip(block.values)
                .map(|(t, v)| {
                    let abs_t = if absolute {
                        t
                    } else {
                        origin.saturating_add(t)
                    };
                    (abs_t, SampleValue::finite(v))
                })
                .collect();
            let res = ext.push_samples(
                self.tsdb(),
                self.runtime().runs(),
                block.series_id,
                &points,
                None,
            )?;
            total = total.saturating_add(res.accepted);
        }
        Ok(total)
    }

    /// Zero-copy client->server binary `KIND_BYTES` ingestion over WebSocket.
    pub(crate) fn ingest_binary_bytes(
        &self,
        raw: &[u8],
        grant: &PluginTokenGrant,
    ) -> Result<usize, String> {
        let frame = decode_bytes_frame(raw)?;
        let abs_t = if frame.flags & BYTES_FLAG_ABSOLUTE_TIME != 0 {
            frame.t_ns
        } else {
            self.origin_ns().saturating_add(frame.t_ns)
        };
        let read_boundary = frame.flags & BYTES_FLAG_READ_BOUNDARY != 0;
        let explicit_offset = (frame.byte_offset > 0).then_some(frame.byte_offset);
        let res = self.runtime().external_sources().push_bytes(
            self.runtime().runs(),
            frame.channel,
            frame.payload.to_vec(),
            Some(abs_t),
            0,
            explicit_offset,
            u64::from(frame.clock_epoch),
            read_boundary,
            Some(grant),
        )?;
        Ok(res.bytes_accepted)
    }
}
