use base64::Engine as _;
use serde_json::{json, Value};

use crate::ws::Subscriptions;

use super::{invalid, ok, server_error, string_param, u32_param, App, RpcResult};

impl App {
    // Plotting decoded RTT only touches the host TSDB. Never route an unknown
    // series ID to the RAM sampler, which would reconfigure target acquisition.
    pub(super) fn rtt_plot(&self, params: &Value) -> RpcResult {
        let name = string_param(params, "rttSignal")?;
        let group = params["group"].as_str().map(str::to_owned);
        let id = self
            .rtt
            .plot_signal(name, group.clone())
            .map_err(server_error)?;
        let color = params["color"].as_str().map(str::to_owned);
        if group.is_some() || color.is_some() {
            self.tsdb().update_meta(id, group, color);
        }
        ok(json!({"series": [{
            "seriesId": id, "name": name, "actualMode": "rtt", "error": null,
        }]}))
    }

    pub(super) fn rtt_unplot(&self, params: &Value) -> RpcResult {
        if !self.rtt.remove_series(u32_param(params, "seriesId")?) {
            return Err(invalid("not a plotted RTT signal"));
        }
        ok(json!({}))
    }

    pub(super) fn rtt_subscribe(&self, params: &Value, subscriptions: &Subscriptions) -> RpcResult {
        self.rtt.ensure_supported().map_err(server_error)?;
        let channel = u32_param(params, "ch")?;
        let cursor = self.rtt.terminal_cursor(channel);
        subscriptions
            .lock()
            .expect("subscription lock")
            .rtt
            .insert(channel, cursor);
        ok(json!({}))
    }

    pub(super) fn rtt_unsubscribe(
        &self,
        params: &Value,
        subscriptions: &Subscriptions,
    ) -> RpcResult {
        subscriptions
            .lock()
            .expect("subscription lock")
            .rtt
            .remove(&u32_param(params, "ch")?);
        ok(json!({}))
    }

    pub(super) fn rtt_read(&self, params: &Value) -> RpcResult {
        let ch = u32_param(params, "ch")?;
        let from_tail = params["fromTail"].as_bool().unwrap_or(false);
        if from_tail && params["cursor"].is_null() {
            self.rtt.ensure_supported().map_err(server_error)?;
            let tail = self.rtt.terminal_tail(ch);
            ok(json!({"data": "", "base64": "", "cursor": tail}))
        } else {
            let cursor = params["cursor"]
                .as_u64()
                .unwrap_or_else(|| self.rtt.terminal_cursor(ch));
            match self.rtt.terminal_read(ch, cursor).map_err(server_error)? {
                Some((bytes, next)) => ok(json!({
                    "data": String::from_utf8_lossy(&bytes),
                    "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                    "cursor": next,
                })),
                None => ok(json!({"data": "", "base64": "", "cursor": cursor})),
            }
        }
    }

    pub(super) fn rtt_write(&self, params: &Value) -> RpcResult {
        let written = self
            .rtt
            .write(
                u32_param(params, "ch")?,
                string_param(params, "data")?.as_bytes().to_vec(),
            )
            .map_err(server_error)?;
        ok(json!({"written": written}))
    }
}
