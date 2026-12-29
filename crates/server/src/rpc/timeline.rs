use serde_json::{json, Value};

use crate::presets::{self, TimelinePreset};
use crate::ws::Subscriptions;

use super::{
    i64_param, invalid, ok, series_ids, server_error, string_param, u32_param, App, RpcResult,
};

impl App {
    fn preset_directory(&self, params: &Value) -> std::path::PathBuf {
        let profile = self.preview.profile();
        self.resolve_workspace(params).map_or_else(
            || profile.cache_dir.clone(),
            |root| root.join(&profile.project_write_dir),
        )
    }

    pub(super) fn timeline_presets_list(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data = presets::load(Some(&dir)).map_err(server_error)?;
        let source_path = presets::presets_path(Some(&dir))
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
        let data = presets::save_preset(Some(&dir), preset, overwrite).map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_delete(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data = presets::delete_preset(Some(&dir), string_param(params, "name")?)
            .map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_rename(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data = presets::rename_preset(
            Some(&dir),
            string_param(params, "from")?,
            string_param(params, "to")?,
        )
        .map_err(server_error)?;
        ok(json!(data))
    }

    pub(super) fn timeline_presets_set_active(&self, params: &Value) -> RpcResult {
        let dir = self.preset_directory(params);
        let data =
            presets::set_active(Some(&dir), params["name"].as_str()).map_err(server_error)?;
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
        let (file, preset_name, added, skipped) =
            presets::append_signals(Some(&dir), &exprs, "auto").map_err(server_error)?;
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
            presets::remove_signal(Some(&dir), expr).map_err(server_error)?;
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
        series.extend(
            self.runtime()
                .external_sources()
                .live_series_json(self.tsdb()),
        );
        series
    }

    pub(super) fn timeline_list(&self) -> RpcResult {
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
        let (view, origin_ns) = self.resolve_timeline_view(params)?;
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
        let (view, origin_ns) = self.resolve_timeline_view(params)?;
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
        let (tsdb, origin_ns) = self.resolve_timeline_view(params)?;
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
