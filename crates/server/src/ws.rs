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

use haltd_protocol::wire::{KIND_EVENT, KIND_RTT, KIND_SAMPLES, WIRE_VERSION as VERSION};

use crate::rpc::{App, Reply, RpcError};

const PUSH_INTERVAL: Duration = Duration::from_millis(8);
const MIN_PUSH_COALESCE: Duration = Duration::from_millis(8);
const OUTBOUND_QUEUE: usize = 256;
const MAX_SAMPLES_PER_FRAME: usize = 8192;

#[derive(Default)]
pub(crate) struct Subscribed {
    /// Series id to next sample index.
    pub series: BTreeMap<u32, u64>,
    /// RTT channel to next byte.
    pub rtt: BTreeMap<u32, u64>,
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

/// Encode new samples as a wire v2 8-byte-aligned kind=1 frame, advancing the cursors.
fn samples_frame(app: &App, subscriptions: &Subscriptions) -> Option<Vec<u8>> {
    let mut subscribed = subscriptions.lock().expect("subscription lock");
    let cursors = &mut subscribed.series;
    let origin = app.origin_ns();
    let mut blocks = 0u16;
    // 8-byte aligned frame header: [kind, ver=2, u16 blocks, u32 reserved=0]
    let mut frame = vec![KIND_SAMPLES, VERSION, 0, 0, 0, 0, 0, 0];
    for (id, cursor) in cursors.iter_mut() {
        let Some(series) = app.tsdb().get(*id) else {
            continue;
        };
        let chunk = series.read_since(*cursor, MAX_SAMPLES_PER_FRAME);
        *cursor = chunk.next;
        let Some(first) = chunk.t.first() else {
            continue;
        };
        // 24-byte aligned block header so both t_ns[] and values[] start on 8-byte boundaries.
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&(chunk.t.len() as u32).to_le_bytes());
        frame.extend_from_slice(&(first - origin).to_le_bytes());
        // Timestamps are irregular at the microsecond level: always explicit.
        frame.extend_from_slice(&0u32.to_le_bytes());
        frame.extend_from_slice(&0u32.to_le_bytes());
        debug_assert_eq!(frame.len() % 8, 0);
        for t in &chunk.t {
            frame.extend_from_slice(&(t - origin).to_le_bytes());
        }
        for v in &chunk.v {
            frame.extend_from_slice(&v.to_le_bytes());
        }
        blocks += 1;
    }
    if blocks == 0 {
        return None;
    }
    frame[2..4].copy_from_slice(&blocks.to_le_bytes());
    Some(frame)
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

fn is_fast_memory_rpc(method: &str, params: &Value, playback_active: bool) -> bool {
    match method {
        "timeline.query" => !playback_active,
        "events.query" | "rtt.signals" | "timeline.rate" | "session.status" => true,
        // `includeCalls: true` calls blocking probe IPC and must run on `spawn_blocking`.
        "session.stats" => !params["includeCalls"].as_bool().unwrap_or(false),
        _ => false,
    }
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
    let served = if is_fast_memory_rpc(&method, &params, app.is_playback_active()) {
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
            let mut watches = app.sampler().subscribe_watches();
            let mut record_events = app.subscribe_record_events();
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
                    update = watches.recv() => match update {
                        Ok(values) => {
                            let note = json!({
                                "jsonrpc": "2.0",
                                "method": "watch.update",
                                "params": {"values": values.as_ref()},
                            });
                            if outbound.send(Message::text(note.to_string())).await.is_err() {
                                return;
                            }
                        }
                        // Falling behind only costs some intermediate values.
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return,
                    },
                    rec = record_events.recv() => match rec {
                        Ok(state) => {
                            let note = json!({
                                "jsonrpc": "2.0",
                                "method": "record.stateChanged",
                                "params": state,
                            });
                            if outbound.send(Message::text(note.to_string())).await.is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return,
                    },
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
        let text = match message {
            Message::Text(text) => text.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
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
    pusher.abort();
    drop(outbound);
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tsdb::EventKind;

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
        let control = crate::control::ControlBus::new(Arc::new(Mutex::new(None)), sampler.clone());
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
        assert!(is_fast_memory_rpc("session.status", &json!({}), false));
        assert!(is_fast_memory_rpc("session.stats", &json!({}), false));
        assert!(!is_fast_memory_rpc(
            "session.stats",
            &json!({"includeCalls": true}),
            false
        ));
        assert!(is_fast_memory_rpc("timeline.query", &json!({}), false));
        assert!(!is_fast_memory_rpc("timeline.query", &json!({}), true));

        let tsdb = Arc::new(tsdb::Tsdb::default());
        let sampler = sampler::Sampler::new(tsdb);
        let rtt = rtt::Rtt::new(sampler.tsdb().clone());
        let session = Arc::new(Mutex::new(None));
        let control = crate::control::ControlBus::new(session, sampler.clone());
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
                    assert!(parsed.get("error").is_none(), "unexpected error: {text}");
                }
                other => panic!("unexpected binary reply: {other:?}"),
            }
        }
    }
}
