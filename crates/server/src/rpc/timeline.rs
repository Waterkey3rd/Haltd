use sampler::{BatchSignal, Mode};
use serde_json::{json, Value};

use crate::presets::{self, TimelinePreset};
use crate::ws::Subscriptions;

use super::{
    i64_param, invalid, ok, series_ids, server_error, string_param, u32_param, App, RpcResult,
};

impl App {
    pub(super) fn timeline_add(&self, params: &Value) -> RpcResult {
        if params["rttSignal"].is_string() {
            let name = string_param(params, "rttSignal")?;
            let group = params["group"].as_str().map(str::to_owned);
            let id = self.rtt.plot_signal(name, group).map_err(server_error)?;
            return ok(json!({"series": [{
                "seriesId": id,
                "name": name,
                "actualMode": "rtt",
                "error": null,
            }]}));
        }

        let mode = Mode::parse(params["mode"].as_str()).map_err(|e| invalid(&e))?;
        let group = params["group"].as_str().map(str::to_owned);
        let color = params["color"].as_str().map(str::to_owned);
        let priority = params["priority"].as_i64().unwrap_or(0) as i32;
        let series = self
            .sampler
            .timeline_add(string_param(params, "expr")?, mode, group, color, priority)
            .map_err(server_error)?;
        ok(json!({"series": series}))
    }

    pub(super) fn timeline_remove(&self, params: &Value) -> RpcResult {
        let id = u32_param(params, "seriesId")?;
        if !self.rtt.remove_series(id) {
            self.sampler.timeline_remove(id).map_err(server_error)?;
        }
        ok(json!({}))
    }

    pub(super) fn timeline_clear(&self) -> RpcResult {
        self.rtt.clear_plotted();
        self.sampler.timeline_clear();
        ok(json!({}))
    }

    pub(super) fn timeline_apply_batch(&self, params: &Value) -> RpcResult {
        let replace = params["replace"].as_bool().unwrap_or(true);
        let rate_hz = params["rateHz"].as_u64().map(|rate| rate as u32);
        let signals = params["signals"]
            .as_array()
            .ok_or_else(|| invalid("signals must be an array"))?;
        if replace {
            self.rtt.clear_plotted();
        }
        let mut expr_items = Vec::new();
        let mut rtt_items = Vec::new();
        for item in signals {
            let kind = item["kind"].as_str().unwrap_or("expr");
            let expr = item["expr"]
                .as_str()
                .ok_or_else(|| invalid("signal expr must be a string"))?
                .to_owned();
            let group = item["group"].as_str().map(str::to_owned);
            let color = item["color"].as_str().map(str::to_owned);
            let mode_str = item["mode"].as_str();
            if kind == "rtt" || mode_str == Some("rtt") {
                rtt_items.push((expr, group, color));
            } else {
                let mode = Mode::parse(mode_str).map_err(|e| invalid(&e))?;
                let priority = item["priority"].as_i64().unwrap_or(0) as i32;
                expr_items.push(BatchSignal {
                    expr,
                    mode,
                    group,
                    color,
                    priority,
                });
            }
        }
        let mut added: Vec<Value> = self
            .sampler
            .timeline_apply_batch(replace, rate_hz, &expr_items)
            .map_err(server_error)?
            .into_iter()
            .map(|status| json!(status))
            .collect();
        for (name, group, color) in rtt_items {
            match self.rtt.plot_signal(&name, group.clone()) {
                Ok(id) => {
                    if color.is_some() || group.is_some() {
                        self.tsdb().update_meta(id, group.clone(), color.clone());
                    }
                    added.push(json!({
                        "seriesId": id,
                        "name": name,
                        "root": name,
                        "mode": "rtt",
                        "actualMode": "rtt",
                        "rateHz": 0,
                        "error": null,
                    }));
                }
                Err(err) => {
                    added.push(json!({
                        "seriesId": 0,
                        "name": name,
                        "root": name,
                        "mode": "rtt",
                        "actualMode": "none",
                        "rateHz": 0,
                        "error": err,
                    }));
                }
            }
        }
        self.rtt.set_paused(self.sampler.rate().rate_hz == 0);
        ok(json!({"series": added}))
    }

    fn preset_directory(&self, params: &Value) -> Option<std::path::PathBuf> {
        let ws = self.resolve_workspace(params);
        match &self.preview {
            Some(runtime) => Some(match ws {
                Some(root) => root.join(&runtime.profile().project_write_dir),
                None => runtime.profile().cache_dir.clone(),
            }),
            None => ws.map(|root| root.join(".haltd")),
        }
    }

    pub(super) fn timeline_presets_list(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data = presets::load(dir.as_deref()).map_err(server_error)?;
        let source_path = presets::presets_path(dir.as_deref())
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let mut val = json!(data);
        if let Some(obj) = val.as_object_mut() {
            obj.insert("sourcePath".to_owned(), json!(source_path));
        }
        ok(val)
    }

    pub(super) fn timeline_presets_save(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let preset: TimelinePreset = serde_json::from_value(params["preset"].clone())
            .map_err(|e| invalid(&format!("invalid preset: {e}")))?;
        let overwrite = params["overwriteName"].as_str();
        let data = presets::save_preset(dir.as_deref(), preset, overwrite).map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_delete(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data = presets::delete_preset(dir.as_deref(), string_param(params, "name")?)
            .map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_rename(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data = presets::rename_preset(
            dir.as_deref(),
            string_param(params, "from")?,
            string_param(params, "to")?,
        )
        .map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_set_active(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data =
            presets::set_active(dir.as_deref(), params["name"].as_str()).map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_append_signals(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let arr = params["exprs"]
            .as_array()
            .ok_or_else(|| invalid("exprs must be an array of strings"))?;
        let mut exprs = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item
                .as_str()
                .ok_or_else(|| invalid("each expr must be a string"))?;
            exprs.push(s.to_owned());
        }
        let (file, preset_name, added, skipped) = presets::append_signals(
            dir.as_deref(),
            &exprs,
            if self.preview.is_some() {
                "auto"
            } else {
                "hss"
            },
        )
        .map_err(server_error)?;
        ok(json!({
            "file": file,
            "presetName": preset_name,
            "added": added,
            "skipped": skipped,
        }))
    }

    pub(super) fn timeline_presets_remove_signal(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let expr = string_param(params, "expr")?;
        let (file, removed, preset_name) =
            presets::remove_signal(dir.as_deref(), expr).map_err(server_error)?;
        ok(json!({
            "file": file,
            "removed": removed,
            "presetName": preset_name,
        }))
    }

    pub(super) fn live_series_json(&self) -> Vec<Value> {
        let decorate = |mut item: Value, id: u32| {
            let meta = self.tsdb().get(id).map(|series| series.meta());
            item["group"] = json!(meta.as_ref().and_then(|m| m.group.clone()));
            item["color"] = json!(meta.as_ref().and_then(|m| m.color.clone()));
            item
        };
        let mut series: Vec<Value> = self
            .sampler
            .timeline_list()
            .iter()
            .map(|status| decorate(json!(status), status.series_id))
            .collect();
        for (id, name) in self.rtt.plotted() {
            let item = json!({
                "seriesId": id,
                "name": name,
                "root": name,
                "mode": "rtt",
                "actualMode": "rtt",
                "rateHz": 0,
                "error": null,
            });
            series.push(decorate(item, id));
        }
        series
    }

    pub(super) fn timeline_list(&self) -> RpcResult {
        let (view, _, playback) = self.active_view();
        if let Some(pb) = playback {
            let series: Vec<Value> = view
                .list_series()
                .into_iter()
                .map(|s| {
                    let meta = s.meta();
                    json!({
                        "seriesId": meta.id,
                        "name": meta.name,
                        "root": meta.name,
                        "mode": "playback",
                        "actualMode": "playback",
                        "rateHz": 0,
                        "error": null,
                        "group": meta.group,
                        "color": meta.color,
                    })
                })
                .collect();
            return ok(json!({
                "series": series,
                "source": "playback",
                "playback": pb,
            }));
        }
        ok(json!({"series": self.live_series_json(), "source": "live"}))
    }

    pub(super) fn timeline_update(&self, params: &Value) -> RpcResult {
        let group = params["group"].as_str().map(str::to_owned);
        let color = params["color"].as_str().map(str::to_owned);
        if !self
            .tsdb()
            .update_meta(u32_param(params, "seriesId")?, group, color)
        {
            return Err(server_error("no such series"));
        }
        ok(json!({}))
    }

    pub(super) fn timeline_set_rate(&self, params: &Value) -> RpcResult {
        let rate = self
            .sampler
            .set_rate(u32_param(params, "rateHz")?)
            .map_err(server_error)?;
        self.rtt.set_paused(rate.rate_hz == 0);
        ok(json!(rate))
    }

    pub(super) fn timeline_subscribe(
        &self,
        params: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        let ids = series_ids(params)?;
        let replace = params["replace"].as_bool().unwrap_or(false);
        let mut subscribed = subscriptions.lock().unwrap_or_else(|err| err.into_inner());
        if replace {
            subscribed.series.retain(|id, _| ids.contains(id));
            for series in ids {
                if let Some(item) = self.tsdb().get(series) {
                    subscribed
                        .series
                        .entry(series)
                        .or_insert_with(|| item.total());
                }
            }
        } else {
            for series in ids {
                if let Some(item) = self.tsdb().get(series) {
                    subscribed.series.insert(series, item.total());
                }
            }
        }
        ok(json!({}))
    }

    pub(super) fn timeline_unsubscribe(
        &self,
        params: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        let mut subscribed = subscriptions.lock().expect("subscription lock");
        for series in series_ids(params)? {
            subscribed.series.remove(&series);
        }
        ok(json!({}))
    }

    pub(super) fn timeline_stats(&self, params: &Value) -> RpcResult {
        let ids = series_ids(params)?;
        let t0 = i64_param(params, "t0")?;
        let t1 = i64_param(params, "t1")?;
        if t1 <= t0 {
            return Err(invalid("timeline.stats needs t1 > t0"));
        }
        let (view, origin_ns, _) = self.active_view();
        let abs_t0 = t0.saturating_add(origin_ns);
        let abs_t1 = t1.saturating_add(origin_ns);
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let stats = match view.get_series(id) {
                Some(series) => series.stats(abs_t0, abs_t1).map_err(server_error)?,
                None => tsdb::SeriesStats::default(),
            };
            let mut val = json!(stats);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("seriesId".to_owned(), json!(id));
            }
            out.push(val);
        }
        ok(json!({ "t0": t0, "t1": t1, "stats": out }))
    }

    pub(super) fn timeline_search(&self, params: &Value) -> RpcResult {
        let id = u32_param(params, "seriesId")?;
        let t0 = i64_param(params, "t0")?;
        let t1 = i64_param(params, "t1")?;
        if t1 <= t0 {
            return Err(invalid("timeline.search needs t1 > t0"));
        }
        let predicate: tsdb::SearchPredicate = serde_json::from_value(params["predicate"].clone())
            .map_err(|e| invalid(&format!("invalid search predicate: {e}")))?;
        let direction = match params["direction"].as_str().unwrap_or("forward") {
            "forward" => tsdb::SearchDirection::Forward,
            "backward" => tsdb::SearchDirection::Backward,
            other => return Err(invalid(&format!("invalid direction {other:?}"))),
        };
        let limit = (params["limit"].as_u64().unwrap_or(100) as usize).clamp(1, 10_000);
        let (view, origin_ns, _) = self.active_view();
        let series = view
            .get_series(id)
            .ok_or_else(|| server_error("no such series"))?;
        let cursor_ns = params["cursorNs"]
            .as_i64()
            .map(|c| c.saturating_add(origin_ns));
        let query = tsdb::SearchQuery {
            t0: t0.saturating_add(origin_ns),
            t1: t1.saturating_add(origin_ns),
            predicate,
            direction,
            limit,
            cursor_ns,
        };
        let page = series.search(&query).map_err(server_error)?;
        let hits: Vec<Value> = page
            .hits
            .into_iter()
            .map(|h| {
                json!({
                    "tNs": h.t_ns.saturating_sub(origin_ns),
                    "value": h.value,
                    "index": h.index,
                })
            })
            .collect();
        let next_cursor_ns = page.next_cursor_ns.map(|c| c.saturating_sub(origin_ns));
        ok(json!({
            "seriesId": id,
            "hits": hits,
            "nextCursorNs": next_cursor_ns,
            "scannedRatio": page.scanned_ratio,
            "prunedBlocks": page.pruned_blocks,
            "scannedBlocks": page.scanned_blocks,
        }))
    }

    pub(super) fn events(&self, params: &Value) -> RpcResult {
        let (tsdb, origin_ns, _) = self.active_view();
        let t0 = params["t0"].as_i64().unwrap_or(0).saturating_add(origin_ns);
        let t1 = params["t1"]
            .as_i64()
            .map_or(i64::MAX, |t| t.saturating_add(origin_ns));
        let events: Vec<Value> = tsdb
            .events_in(t0, t1)
            .into_iter()
            .map(|event| {
                json!({
                    "t": event.t.saturating_sub(origin_ns).max(0),
                    "kind": event.kind as u16,
                    "detail": event.detail,
                })
            })
            .collect();
        ok(json!({"events": events}))
    }
}
