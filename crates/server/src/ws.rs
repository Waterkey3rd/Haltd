//! One WebSocket client: JSON-RPC requests in, replies and live data out.
//!
//! Binary frames are little-endian. All times on the wire, JSON or binary, are
//! nanoseconds since the backend started, which keep full precision in a
//! JavaScript number for months.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tsdb::Event;

use haltd_protocol::frames::{
    encode_bytes_frame, encode_samples_frame, BytesFrame, SampleBlock, BYTES_FLAG_READ_BOUNDARY,
    SAMPLE_FLAG_DERIVED,
};
use haltd_protocol::wire::{
    KIND_BYTES, KIND_EVENT, KIND_RTT, KIND_SAMPLES, WIRE_VERSION as VERSION,
};

use crate::rpc::{App, Reply, RpcError};
use crate::runtime::SourceRole;

const PUSH_INTERVAL: Duration = Duration::from_millis(8);
const MIN_PUSH_COALESCE: Duration = Duration::from_millis(8);
const OUTBOUND_QUEUE: usize = 256;
const MAX_SAMPLES_PER_FRAME: usize = 8192;

#[derive(Default)]
pub(crate) struct Subscribed {
    /// Series id to next sample index.
    pub series: BTreeMap<u32, u64>,
    /// Legacy RTT terminal channel to next byte.
    pub rtt: BTreeMap<u32, u64>,
    /// Aligned `KIND_BYTES` subscriptions (ch < 16 = hardware RTT, ch >= 16 = external bytes).
    pub bytes: BTreeMap<u32, u64>,
    /// Monotonic per-connection `KIND_SAMPLES` frame sequence number.
    pub sample_seq: u32,
    pub plugin_token: Option<String>,
    pub live_socket: bool,
    pub operator: std::sync::Weak<()>,
}

pub(crate) type Subscriptions = Arc<Mutex<Subscribed>>;

/// Encode an event as a kind=3 frame.
fn event_frame(event: &Event, origin: i64) -> Vec<u8> {
    let detail = serde_json::to_vec(&event.detail).unwrap_or_default();
    let mut frame = Vec::with_capacity(16 + detail.len());
    frame.extend_from_slice(&[KIND_EVENT, VERSION]);
    frame.extend_from_slice(&1u16.to_le_bytes());
    frame.extend_from_slice(&(event.t - origin).to_le_bytes());
    frame.extend_from_slice(&(event.kind as u16).to_le_bytes());
    frame.extend_from_slice(&(detail.len() as u16).to_le_bytes());
    frame.extend_from_slice(&detail);
    frame
}

/// Encode new samples as a wire v2 8-byte-aligned `KIND_SAMPLES` frame with `seq` & `dropped`.
fn samples_frame(app: &App, subscriptions: &Subscriptions) -> Option<Vec<u8>> {
    let mut subscribed = subscriptions.lock().expect("subscription lock");
    let origin = app.origin_ns();
    let ext = app.runtime().external_sources();
    let mut chunks: Vec<(u32, u32, u32, tsdb::Chunk)> = Vec::new();
    for (id, cursor) in subscribed.series.iter_mut() {
        let Some(series) = app.tsdb().get(*id) else {
            continue;
        };
        let chunk = series.read_since(*cursor, MAX_SAMPLES_PER_FRAME);
        *cursor = chunk.next;
        if chunk.t.is_empty() {
            continue;
        }
        let dropped = chunk.dropped.min(u32::MAX as u64) as u32;
        let flags = if ext.series_role(*id) == Some(SourceRole::Derived) {
            SAMPLE_FLAG_DERIVED
        } else {
            0
        };
        chunks.push((*id, dropped, flags, chunk));
    }
    if chunks.is_empty() {
        return None;
    }
    subscribed.sample_seq = subscribed.sample_seq.wrapping_add(1);
    let seq = subscribed.sample_seq;
    drop(subscribed);

    let blocks: Vec<SampleBlock<'_>> = chunks
        .iter()
        .map(|(id, dropped, flags, chunk)| SampleBlock {
            series_id: *id,
            dropped: *dropped,
            flags: *flags,
            t_ns: &chunk.t,
            values: &chunk.v,
        })
        .collect();
    Some(encode_samples_frame(seq, origin, &blocks))
}

/// Encode new aligned raw byte chunks (`KIND_BYTES`) for subscribed hardware RTT & external channels.
fn bytes_frames(app: &App, subscriptions: &Subscriptions) -> Vec<Vec<u8>> {
    let mut subscribed = subscriptions.lock().expect("subscription lock");
    let origin = app.origin_ns();
    let ext = app.runtime().external_sources();
    let mut frames = Vec::new();
    for (channel, cursor) in subscribed.bytes.iter_mut() {
        if *channel < 16 {
            if let Ok((chunks, next)) = app.rtt().raw_read_since(*channel, *cursor, 64) {
                *cursor = next;
                for c in chunks {
                    frames.push(encode_bytes_frame(BytesFrame {
                        flags: BYTES_FLAG_READ_BOUNDARY,
                        channel: c.channel,
                        byte_offset: c.byte_offset,
                        t_ns: c.host_capture_ns.saturating_sub(origin),
                        clock_epoch: 0,
                        payload: &c.bytes,
                    }));
                }
            }
        } else if let Ok((chunks, next)) = ext.read_bytes_since(*channel, *cursor, 64) {
            *cursor = next;
            for c in chunks {
                let flags = if c.read_boundary {
                    BYTES_FLAG_READ_BOUNDARY
                } else {
                    0
                };
                frames.push(encode_bytes_frame(BytesFrame {
                    flags,
                    channel: c.channel,
                    byte_offset: c.byte_offset,
                    t_ns: c.host_capture_ns.saturating_sub(origin),
                    clock_epoch: c.clock_epoch as u32,
                    payload: &c.bytes,
                }));
            }
        }
    }
    frames
}

/// Encode new terminal bytes as kind=2 frames, advancing the cursors.
fn rtt_frames(app: &App, subscriptions: &Subscriptions) -> Vec<Vec<u8>> {
    let mut subscribed = subscriptions.lock().expect("subscription lock");
    let mut frames = Vec::new();
    for (channel, cursor) in subscribed.rtt.iter_mut() {
        if let Ok(Some((data, next))) = app.rtt().terminal_read(*channel, *cursor) {
            *cursor = next;
            let mut frame = Vec::with_capacity(9 + data.len());
            frame.extend_from_slice(&[KIND_RTT, VERSION, 1, 0, *channel as u8]);
            frame.extend_from_slice(&(data.len() as u32).to_le_bytes());
            frame.extend_from_slice(&data);
            frames.push(frame);
        }
    }
    frames
}

pub(crate) fn rpc_error(id: &Value, error: RpcError) -> Value {
    let mut err_obj = json!({
        "code": error.code,
        "message": error.message,
    });
    if let Some(data) = error.data {
        err_obj["data"] = json!(data);
    }
    json!({"jsonrpc": "2.0", "id": id, "error": err_obj})
}

fn is_fast_memory_rpc(method: &str, params: &Value) -> bool {
    match method {
        "timeline.query" | "source.register" => true,
        "events.query" | "rtt.signals" | "timeline.rate" | "session.status" => true,
        // `includeCalls: true` calls blocking probe IPC and must run on `spawn_blocking`.
        "session.stats" => !params["includeCalls"].as_bool().unwrap_or(false),
        _ => false,
    }
}

/// Pure in-memory session-setup RPCs (like `source.register`) run inline on the
/// WS recv loop so a client pipelining `source.register` + binary upload frames
/// never races on token binding or channel creation.
fn runs_inline_before_binary(text: &str) -> bool {
    serde_json::from_str::<Value>(text).ok().is_some_and(|req| {
        matches!(
            req["method"].as_str(),
            Some("source.register" | "source.unregister" | "operator.pair" | "rtt.send")
        )
    })
}

/// Parse and serve one request. Pure in-memory read RPCs execute inline to
/// avoid thread-pool scheduling jitter; methods that may block on the probe or
/// disk run on the blocking pool. Returns None for a notification.
async fn serve_request(
    app: Arc<App>,
    subscriptions: Subscriptions,
    text: String,
) -> Option<Message> {
    let request: Value = match serde_json::from_str(&text) {
        Ok(request) => request,
        Err(error) => {
            return Some(Message::text(
                rpc_error(&Value::Null, RpcError::new(-32700, error.to_string(), None)).to_string(),
            ))
        }
    };
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or("").to_owned();
    let params = request["params"].clone();
    let served = if is_fast_memory_rpc(&method, &params) {
        Ok(app.dispatch(&method, &params, &id, &subscriptions))
    } else {
        tokio::task::spawn_blocking({
            let id = id.clone();
            move || app.dispatch(&method, &params, &id, &subscriptions)
        })
        .await
    };
    Some(match served {
        Ok(Ok(Reply::Json(result))) => {
            Message::text(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
        }
        Ok(Ok(Reply::Binary(frame))) => Message::binary(frame),
        Ok(Err(error)) => Message::text(rpc_error(&id, error).to_string()),
        Err(error) => Message::text(
            rpc_error(&id, RpcError::new(-32603, error.to_string(), None)).to_string(),
        ),
    })
}

async fn flush_events_and_samples(
    app: &App,
    subscriptions: &Subscriptions,
    outbound: &mpsc::Sender<Message>,
    last_event: &mut u64,
) -> bool {
    let origin = app.origin_ns();
    for event in app.tsdb().events_since(*last_event) {
        *last_event = event.seq;
        let frame = event_frame(&event, origin);
        if outbound.send(Message::binary(frame)).await.is_err() {
            return false;
        }
    }
    if let Some(frame) = samples_frame(app, subscriptions) {
        if outbound.send(Message::binary(frame)).await.is_err() {
            return false;
        }
    }
    true
}

async fn wait_coalesce(last_sample_push: Option<tokio::time::Instant>) {
    match last_sample_push {
        Some(last) if last.elapsed() < MIN_PUSH_COALESCE => {
            tokio::time::sleep_until(last + MIN_PUSH_COALESCE).await;
        }
        _ => {
            // Brief coalesce so all series from one HssReader/RTT tick share one frame.
            tokio::time::sleep(Duration::from_micros(250)).await;
        }
    }
}

pub(crate) async fn run(socket: WebSocket, app: Arc<App>) {
    let _client = app.client_connected();
    let (mut sink, mut stream) = socket.split();
    let (outbound, mut queue) = mpsc::channel::<Message>(OUTBOUND_QUEUE);
    let subscriptions: Subscriptions = Arc::default();
    subscriptions.lock().expect("subscription lock").live_socket = true;

    let writer = tokio::spawn(async move {
        while let Some(message) = queue.recv().await {
            if sink.send(message).await.is_err() {
                break;
            }
        }
    });

    let pusher = tokio::spawn({
        let app = app.clone();
        let subscriptions = subscriptions.clone();
        let outbound = outbound.clone();
        async move {
            let mut disconnect_events = app.subscribe_disconnect_events();
            let mut ticker = tokio::time::interval(PUSH_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let notify = Arc::clone(app.change_notify());
            let mut last_rev = app.tsdb().revision();
            let mut last_sample_push: Option<tokio::time::Instant> = None;
            // New clients get events from now on; history comes from a query.
            let mut last_event = app.tsdb().events_since(0).last().map_or(0, |e| e.seq);
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let cur_rev = app.tsdb().revision();
                if cur_rev != last_rev {
                    wait_coalesce(last_sample_push).await;
                    last_rev = app.tsdb().revision();
                    last_sample_push = Some(tokio::time::Instant::now());
                    if !flush_events_and_samples(&app, &subscriptions, &outbound, &mut last_event)
                        .await
                    {
                        return;
                    }
                    continue;
                }
                tokio::select! {
                    disc = disconnect_events.recv() => match disc {
                        Ok(info) => {
                            let note = json!({
                                "jsonrpc": "2.0",
                                "method": "session.disconnected",
                                "params": info,
                            });
                            if outbound.send(Message::text(note.to_string())).await.is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return,
                    },
                    _ = &mut notified => {
                        wait_coalesce(last_sample_push).await;
                        last_rev = app.tsdb().revision();
                        last_sample_push = Some(tokio::time::Instant::now());
                        if !flush_events_and_samples(&app, &subscriptions, &outbound, &mut last_event)
                            .await
                        {
                            return;
                        }
                    }
                    _ = ticker.tick() => {
                        for frame in rtt_frames(&app, &subscriptions) {
                            if outbound.send(Message::binary(frame)).await.is_err() {
                                return;
                            }
                        }
                        for frame in bytes_frames(&app, &subscriptions) {
                            if outbound.send(Message::binary(frame)).await.is_err() {
                                return;
                            }
                        }
                        let rev = app.tsdb().revision();
                        if rev != last_rev {
                            last_rev = rev;
                            last_sample_push = Some(tokio::time::Instant::now());
                            if !flush_events_and_samples(&app, &subscriptions, &outbound, &mut last_event)
                                .await
                            {
                                return;
                            }
                        }
                    }
                }
            }
        }
    });

    while let Some(Ok(message)) = stream.next().await {
        match message {
            Message::Text(text) => {
                let text = text.to_string();
                if runs_inline_before_binary(&text) {
                    if let Some(reply) =
                        serve_request(app.clone(), subscriptions.clone(), text).await
                    {
                        if outbound.send(reply).await.is_err() {
                            break;
                        }
                    }
                    continue;
                }
                let app = app.clone();
                let subscriptions = subscriptions.clone();
                let outbound = outbound.clone();
                // Concurrent, so a slow request cannot delay a query.
                tokio::spawn(async move {
                    if let Some(reply) = serve_request(app, subscriptions, text).await {
                        let _ = outbound.send(reply).await;
                    }
                });
            }
            Message::Binary(data) => {
                // One in-flight upload per connection keeps byte offsets and sample
                // sequences ordered, including when recording uses spawn_blocking.
                let token = subscriptions
                    .lock()
                    .expect("subscription lock")
                    .plugin_token
                    .clone();
                if let Some(err_msg) =
                    handle_inbound_binary(app.clone(), data.to_vec(), token).await
                {
                    if outbound.send(Message::text(err_msg)).await.is_err() {
                        break;
                    }
                }
            }
            Message::Close(_) => break,
            _ => continue,
        }
    }
    subscriptions.lock().expect("subscription lock").live_socket = false;
    pusher.abort();
    drop(outbound);
    let _ = writer.await;
}

/// Handle client->server zero-copy binary frames (`KIND_SAMPLES` / `KIND_BYTES`).
async fn handle_inbound_binary(
    app: Arc<App>,
    data: Vec<u8>,
    token: Option<String>,
) -> Option<String> {
    let &kind = data.first()?;
    let result = if app.runtime().runs().active_has_live_ingest() {
        tokio::task::spawn_blocking(move || {
            dispatch_inbound_binary(&app, kind, &data, token.as_deref())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
    } else {
        dispatch_inbound_binary(&app, kind, &data, token.as_deref())
    };
    result.err().map(|msg| {
        json!({
            "jsonrpc": "2.0",
            "method": "source.binaryError",
            "params": { "kind": kind, "message": msg },
        })
        .to_string()
    })
}

fn dispatch_inbound_binary(
    app: &App,
    kind: u8,
    data: &[u8],
    token: Option<&str>,
) -> Result<usize, String> {
    let token = token.ok_or("authenticate with a plugin RPC before binary upload")?;
    let grant = app.runtime().plugins().authorize_rpc(
        token,
        if kind == KIND_BYTES {
            "source.pushBytes"
        } else {
            "timeline.push"
        },
    )?;
    match kind {
        KIND_SAMPLES => app.ingest_binary_samples(data, &grant),
        KIND_BYTES => app.ingest_binary_bytes(data, &grant),
        other => Err(format!("unsupported inbound binary frame kind {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tsdb::EventKind;

    #[test]
    fn binary_upload_requires_a_bound_live_grant() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let app = App::new(
            sampler::Sampler::new(tsdb.clone()),
            rtt::Rtt::new(tsdb),
            crate::control::ControlBus::new(),
        );
        let subs = Subscriptions::default();
        let manifest: haltd_operator::PluginManifest = serde_json::from_value(json!({
            "id": "test.upload", "name":"test", "role":"source", "version":"1", "entry":"source.py", "permissions":["push"]
        })).unwrap();
        let token = app.runtime().plugins().issue_token(&manifest);
        app.dispatch(
            "source.register",
            &json!({"_pluginToken":token,"kind":"bytes","channel":23,"name":"serial"}),
            &json!(1),
            &subs,
        )
        .unwrap();
        assert!(app
            .dispatch("control.request", &json!({}), &json!(2), &subs)
            .is_err());
        let bound = subs.lock().unwrap().plugin_token.clone();
        let frame = encode_bytes_frame(BytesFrame {
            channel: 23,
            flags: 0,
            byte_offset: 0,
            t_ns: 0,
            clock_epoch: 0,
            payload: &[5],
        });
        assert!(dispatch_inbound_binary(&app, KIND_BYTES, &frame, None).is_err());
        assert_eq!(
            dispatch_inbound_binary(&app, KIND_BYTES, &frame, bound.as_deref()),
            Ok(1)
        );
        app.runtime().plugins().revoke_token(&token);
        assert!(dispatch_inbound_binary(&app, KIND_BYTES, &frame, bound.as_deref()).is_err());
    }

    #[test]
    fn cross_plugin_binary_uploads_and_client_id_spoofing_are_rejected() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let app = App::new(
            sampler::Sampler::new(tsdb.clone()),
            rtt::Rtt::new(tsdb),
            crate::control::ControlBus::new(),
        );
        let m_a: haltd_operator::PluginManifest = serde_json::from_value(json!({
            "id": "test.owner.a", "name": "A", "role": "source", "version": "1",
            "entry": "a.py", "permissions": ["read", "push"]
        }))
        .unwrap();
        let m_b: haltd_operator::PluginManifest = serde_json::from_value(json!({
            "id": "test.owner.b", "name": "B", "role": "source", "version": "1",
            "entry": "b.py", "permissions": ["read", "push"]
        }))
        .unwrap();
        let tok_a = app.runtime().plugins().issue_token(&m_a);
        let tok_b = app.runtime().plugins().issue_token(&m_b);

        let subs_a = Subscriptions::default();
        let reg_s = app
            .dispatch(
                "source.register",
                &json!({"_pluginToken": tok_a, "name": "iq"}),
                &json!(1),
                &subs_a,
            )
            .unwrap();
        let series_id = match reg_s {
            Reply::Json(v) => v["seriesId"].as_u64().unwrap() as u32,
            Reply::Binary(_) => panic!("expected json"),
        };
        app.dispatch(
            "source.register",
            &json!({"_pluginToken": tok_a, "kind": "bytes", "channel": 24, "name": "can"}),
            &json!(2),
            &subs_a,
        )
        .unwrap();

        let samples_frame = encode_samples_frame(
            1,
            0,
            &[SampleBlock {
                series_id,
                dropped: 0,
                flags: 0,
                t_ns: &[100],
                values: &[1.0],
            }],
        );
        let bytes_frame = encode_bytes_frame(BytesFrame {
            channel: 24,
            flags: 0,
            byte_offset: 0,
            t_ns: 100,
            clock_epoch: 0,
            payload: &[0x42],
        });
        // Owner A succeeds; Plugin B is rejected for both KIND_SAMPLES and KIND_BYTES.
        assert_eq!(
            dispatch_inbound_binary(&app, KIND_SAMPLES, &samples_frame, Some(&tok_a)),
            Ok(1)
        );
        assert_eq!(
            dispatch_inbound_binary(&app, KIND_BYTES, &bytes_frame, Some(&tok_a)),
            Ok(1)
        );
        assert!(dispatch_inbound_binary(&app, KIND_SAMPLES, &samples_frame, Some(&tok_b)).is_err());
        assert!(dispatch_inbound_binary(&app, KIND_BYTES, &bytes_frame, Some(&tok_b)).is_err());

        // Non-tool RPCs still have `_clientId` / `_clientRole` pinned to the plugin grant.
        let grant_a = app
            .runtime()
            .plugins()
            .authorize_rpc(&tok_a, "read.published")
            .unwrap();
        let scoped = app
            .scope_plugin_params(
                "read.published",
                &json!({"_clientId": "spoofed-dap", "_clientRole": "dap"}),
                &grant_a,
            )
            .unwrap();
        assert_eq!(scoped["_clientId"], json!(grant_a.requester_id));
        assert_eq!(scoped["_clientRole"], json!("cli"));
    }

    #[test]
    fn event_frames_carry_relative_time_and_detail() {
        let event = Event {
            seq: 1,
            t: 1_000_500,
            kind: EventKind::Halted,
            detail: json!({"a": 1}),
        };
        let frame = event_frame(&event, 1_000_000);
        assert_eq!(&frame[..4], &[KIND_EVENT, VERSION, 1, 0]);
        assert_eq!(i64::from_le_bytes(frame[4..12].try_into().unwrap()), 500);
        assert_eq!(u16::from_le_bytes(frame[12..14].try_into().unwrap()), 1);
        let length = u16::from_le_bytes(frame[14..16].try_into().unwrap()) as usize;
        assert_eq!(&frame[16..16 + length], br#"{"a":1}"#);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tsdb_push_wakes_app_change_notify_and_emits_samples_frame() {
        let tsdb = Arc::new(tsdb::Tsdb::default());
        let s1 = tsdb.create_series("a".to_owned(), None, None);
        let sampler = sampler::Sampler::new(tsdb.clone());
        let rtt = rtt::Rtt::new(tsdb.clone());
        let control = crate::control::ControlBus::new();
        let app = App::new(sampler, rtt, control);
        let subs = Subscriptions::default();
        subs.lock().unwrap().series.insert(s1.id(), 0);

        let notified = app.change_notify().notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        s1.push(app.origin_ns() + 1_000_000, 42.5);
        tokio::time::timeout(Duration::from_millis(50), notified)
            .await
            .expect("notify woken on push");

        let frame = samples_frame(&app, &subs).expect("samples frame emitted");
        assert_eq!(frame[0], KIND_SAMPLES);
        assert_eq!(frame[1], VERSION);
        assert_eq!(u16::from_le_bytes(frame[2..4].try_into().unwrap()), 1);
        // Wire v2: 8 B frame hdr + 24 B block hdr + 16 B (1 sample) = 48 B (8-byte aligned).
        assert_eq!(frame.len(), 48);
        assert_eq!(
            i64::from_le_bytes(frame[32..40].try_into().unwrap()),
            1_000_000
        );
        assert_eq!(f64::from_le_bytes(frame[40..48].try_into().unwrap()), 42.5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fast_memory_rpcs_do_not_panic_and_include_calls_uses_blocking_pool() {
        assert!(is_fast_memory_rpc("session.status", &json!({})));
        assert!(is_fast_memory_rpc("session.stats", &json!({})));
        assert!(!is_fast_memory_rpc(
            "session.stats",
            &json!({"includeCalls": true})
        ));
        assert!(is_fast_memory_rpc("timeline.query", &json!({})));

        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let control = crate::control::ControlBus::new();
        let app = App::new(sampler, rtt, control);
        let subs = Subscriptions::default();

        for req in [
            r#"{"jsonrpc":"2.0","id":1,"method":"session.status","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"session.stats","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"session.stats","params":{"includeCalls":true}}"#,
        ] {
            let reply = serve_request(app.clone(), subs.clone(), req.to_owned())
                .await
                .expect("rpc reply");
            match reply {
                Message::Text(text) => {
                    let parsed: Value = serde_json::from_str(&text).expect("valid json");
                    assert_eq!(parsed.get("error").is_some(), parsed["id"] == 3, "{text}");
                }
                other => panic!("unexpected binary reply: {other:?}"),
            }
        }
    }
}
